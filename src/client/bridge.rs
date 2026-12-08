//! Pipe-only presentation transport. Never owns a terminal or a runtime.
use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, Instant};

use crate::protocol::{self, ClientLaunchMode, ClientMessage, RenderEncoding, ServerMessage};
use crate::remote::attachment_protocol::{self as wire, InputMessage, OutputMessage, OutputRecord};
use base64::{engine::general_purpose::STANDARD, Engine};

const ADMISSION_LIMIT: Duration = Duration::from_secs(5);
const OUTPUT_RECORD_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug)]
enum BridgeFailure {
    RenderLimit,
    Release,
}

impl std::fmt::Display for BridgeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::RenderLimit => "embedded frame exceeds transport limit",
            Self::Release => "checked input release failed",
        })
    }
}

impl std::error::Error for BridgeFailure {}

fn failure_output(error: &io::Error) -> OutputMessage {
    match error
        .get_ref()
        .and_then(|source| source.downcast_ref::<BridgeFailure>())
    {
        Some(BridgeFailure::RenderLimit) => OutputMessage::Error {
            code: protocol::EMBEDDED_RENDER_LIMIT_REASON.into(),
            message: "embedded frame exceeds transport limit".into(),
        },
        Some(BridgeFailure::Release) => OutputMessage::Error {
            code: "attachment_release_failed".into(),
            message: "checked input release failed; reconnect before sending input".into(),
        },
        None => OutputMessage::Error {
            code: "bridge_closed".into(),
            message: "attachment stream closed".into(),
        },
    }
}

#[derive(Debug)]
pub(crate) struct BridgeOptions {
    expected_incarnation: String,
    nonce: String,
    cols: u16,
    rows: u16,
}

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "client-bridge requires --expected-incarnation=TOKEN --nonce=NONCE --cols=N --rows=N",
    )
}

pub(crate) fn parse_options(args: &[String]) -> io::Result<BridgeOptions> {
    let mut values: [Option<&str>; 4] = [None; 4];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (key, value) = if let Some(pair) = arg.split_once('=') {
            pair
        } else {
            let value = args.next().ok_or_else(usage)?;
            if value.starts_with('-') {
                return Err(usage());
            }
            (arg.as_str(), value.as_str())
        };
        let index = match key {
            "--expected-incarnation" => 0,
            "--nonce" => 1,
            "--cols" => 2,
            "--rows" => 3,
            _ => return Err(usage()),
        };
        if value.len() > 256 || values[index].replace(value).is_some() {
            return Err(usage());
        }
    }
    let expected_incarnation = values[0]
        .filter(|s| wire::valid_token(s))
        .ok_or_else(usage)?
        .to_owned();
    let nonce = values[1]
        .filter(|s| wire::valid_token(s))
        .ok_or_else(usage)?
        .to_owned();
    let cols = values[2].ok_or_else(usage)?.parse().map_err(|_| usage())?;
    let rows = values[3].ok_or_else(usage)?.parse().map_err(|_| usage())?;
    if !wire::valid_geometry(cols, rows) {
        return Err(usage());
    }
    Ok(BridgeOptions {
        expected_incarnation,
        nonce,
        cols,
        rows,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    offset: usize,
    started: Option<Instant>,
}
impl Pending {
    fn empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
    fn replace(&mut self, bytes: Vec<u8>) {
        self.bytes = bytes;
        self.offset = 0;
        self.started = Some(Instant::now());
    }
    fn advance(&mut self, result: io::Result<usize>) -> io::Result<()> {
        match result {
            Ok(0) => Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                self.offset += n;
                if self.empty() {
                    self.bytes.clear();
                    self.offset = 0;
                    self.started = None;
                }
                Ok(())
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

fn server_bytes(message: &ClientMessage) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    protocol::write_message(&mut bytes, message)
        .map_err(|_| invalid("could not encode bridge input"))?;
    Ok(bytes)
}

fn output_bytes(message: OutputMessage) -> io::Result<Vec<u8>> {
    wire::encode_output(&OutputRecord {
        version: wire::VERSION,
        message,
    })
}

// Read exactly one private frame incrementally; no read_exact on nonblocking sockets.
fn read_server(stream: &mut impl Read, bytes: &mut Vec<u8>) -> io::Result<Option<ServerMessage>> {
    let target = if bytes.len() < 4 {
        4
    } else {
        let length = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if length > protocol::MAX_FRAME_SIZE {
            return Err(invalid("oversized server frame"));
        }
        length + 4
    };
    if bytes.len() < target {
        let mut chunk = [0; 8192];
        let limit = chunk.len().min(target - bytes.len());
        match stream.read(&mut chunk[..limit]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e),
        }
    }
    if bytes.len() < 4 {
        return Ok(None);
    }
    let length = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if length > protocol::MAX_FRAME_SIZE {
        return Err(invalid("oversized server frame"));
    }
    if bytes.len() != length + 4 {
        return Ok(None);
    }
    let result = protocol::read_message(&mut bytes.as_slice(), protocol::MAX_FRAME_SIZE)
        .map_err(|_| invalid("invalid server frame"));
    bytes.clear();
    result.map(Some)
}

pub(crate) fn run(options: BridgeOptions) -> io::Result<()> {
    // Reject before fcntl: never change flags on an inherited physical terminal.
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "client-bridge requires piped stdin and stdout",
        ));
    }
    if !crate::platform::capabilities().attachment_stream {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "attachment streams are unsupported",
        ));
    }
    let session = crate::session::active_name()
        .unwrap_or_else(|| crate::session::DEFAULT_SESSION_NAME.into());
    let stdio = crate::platform::nonblocking_bridge_stdio()?;
    let deadline = Instant::now() + ADMISSION_LIMIT;
    let mut stream = crate::platform::connect_bridge_stream(
        &crate::server::socket_paths::client_socket_path(),
        deadline,
        &stdio,
    )?;
    // Reuse guarded admission construction, but use incremental I/O instead of
    // do_handshake's blocking reads so a trickling peer cannot extend the deadline.
    let hello = super::HandshakeRequest {
        cols: options.cols,
        rows: options.rows,
        cell_width_px: 0,
        cell_height_px: 0,
        requested_encoding: RenderEncoding::TerminalAnsi,
        launch: super::ClientLaunchOptions {
            mode: ClientLaunchMode::EmbeddedApp,
            expected_incarnation: Some(options.expected_incarnation.clone()),
        },
    }
    .hello()?;
    let mut to_server = Pending::default();
    to_server.replace(server_bytes(&hello)?);
    let mut server_buffer = Vec::new();
    let admission = loop {
        if stdio.input_closed()? {
            break Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "bridge parent closed input",
            ));
        }
        if Instant::now() >= deadline {
            break Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "bridge admission timed out",
            ));
        }
        if !to_server.empty() {
            let result = stream.write(&to_server.bytes[to_server.offset..]);
            to_server.advance(result)?;
        } else if let Some(message) = read_server(&mut stream, &mut server_buffer)? {
            break match message {
                ServerMessage::Welcome {
                    version: protocol::PROTOCOL_VERSION,
                    encoding: RenderEncoding::TerminalAnsi,
                    error: None,
                } => Ok(()),
                _ => Err(invalid("bridge admission rejected or unsupported")),
            };
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    admission?;
    let mut to_stdout = Pending::default();
    to_stdout.replace(output_bytes(OutputMessage::Ready {
        nonce: options.nonce,
        owner: options.expected_incarnation,
        session,
        encoding: "terminal-ansi".into(),
    })?);
    let result = pump(
        &stdio,
        &mut stream,
        &mut to_server,
        &mut to_stdout,
        &mut server_buffer,
    );
    // A partial record cannot be abandoned and followed by a different JSON line.
    // Finish at most that record, then a terminal record, within one bounded budget.
    let close_deadline = Instant::now() + Duration::from_millis(150);
    let terminal = match &result {
        Ok(reason) => OutputMessage::Closed {
            reason: (*reason).into(),
        },
        Err(error) => failure_output(error),
    };
    let mut terminal = Some(output_bytes(terminal)?);
    // Best-effort detach never stops the server or its workspaces.
    if to_server.empty() && !matches!(result, Ok("detached")) {
        to_server.replace(server_bytes(&ClientMessage::Detach)?);
    }
    while Instant::now() < close_deadline {
        if !to_server.empty() {
            let result = stream.write(&to_server.bytes[to_server.offset..]);
            if to_server.advance(result).is_err() {
                to_server.bytes.clear();
                to_server.offset = 0;
            }
        }
        if to_stdout.empty() {
            if let Some(bytes) = terminal.take() {
                to_stdout.replace(bytes);
            } else {
                break;
            }
        }
        let result = stdio.write_output(&to_stdout.bytes[to_stdout.offset..]);
        if to_stdout.advance(result).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    result.map(|_| ())
}

fn fence_result(
    fence: Option<(String, bool, Instant)>,
    id: String,
    error: Option<String>,
    now: Instant,
) -> io::Result<Option<OutputMessage>> {
    let Some((expected, explicit, deadline)) = fence else {
        return Err(invalid("unsolicited input fence result"));
    };
    if id != expected || now >= deadline {
        return Err(invalid("late or mismatched input fence result"));
    }
    if error.is_some() {
        return Err(io::Error::other(BridgeFailure::Release));
    }
    Ok(explicit.then_some(OutputMessage::InputFenceAck { id }))
}

fn pump(
    stdio: &crate::platform::BridgeStdioGuard,
    stream: &mut crate::ipc::LocalStream,
    to_server: &mut Pending,
    to_stdout: &mut Pending,
    server_buffer: &mut Vec<u8>,
) -> io::Result<&'static str> {
    let mut input = Vec::new();
    let mut last_input = Instant::now();
    let mut mode = (false, false, false);
    let mut mode_pending = false;
    let mut pong_pending = false;
    let mut detaching = false;
    // One decoded private frame can wait behind the single encoded stdout
    // record. Stop socket reads there; never accumulate a frame/output deque.
    let mut frame_pending = None;
    // One private request, including ordinary ReleaseInput, can await a receipt.
    // The bool distinguishes negotiated fences from old parents' silent releases.
    let mut fence: Option<(String, bool, Instant)> = None;
    let mut fence_ack = None;
    loop {
        if fence
            .as_ref()
            .is_some_and(|(_, _, deadline)| Instant::now() >= *deadline)
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                BridgeFailure::Release,
            ));
        }
        check_liveness(Instant::now(), last_input, to_stdout)?;
        if !to_stdout.empty() {
            let result = stdio.write_output(&to_stdout.bytes[to_stdout.offset..]);
            to_stdout.advance(result)?;
        }
        if !to_server.empty() {
            let result = stream.write(&to_server.bytes[to_server.offset..]);
            to_server.advance(result)?;
        }
        if detaching && to_server.empty() {
            return Ok("detached");
        }
        // Parsing/control remains live even when stdout is blocked. At most one
        // server-bound write and one line are retained under socket backpressure.
        if !detaching && to_server.empty() && fence.is_none() && fence_ack.is_none() {
            if let Some(end) = input.iter().position(|b| *b == b'\n') {
                let record = wire::decode_input(&input[..=end])?;
                input.drain(..=end);
                last_input = Instant::now();
                let message = match record.message {
                    InputMessage::Input { data_base64 } => Some(ClientMessage::Input {
                        data: STANDARD
                            .decode(data_base64)
                            .map_err(|_| invalid("invalid input bytes"))?,
                    }),
                    InputMessage::Paste { data_base64 } => Some(ClientMessage::InputEvents {
                        events: vec![crate::protocol::ClientInputEvent::Paste {
                            text: String::from_utf8(
                                STANDARD
                                    .decode(data_base64)
                                    .map_err(|_| invalid("invalid paste bytes"))?,
                            )
                            .map_err(|_| invalid("paste is not UTF-8"))?,
                        }],
                    }),
                    InputMessage::ReleaseInput {} => {
                        let id = uuid::Uuid::new_v4().to_string();
                        fence = Some((id.clone(), false, Instant::now() + Duration::from_secs(10)));
                        Some(ClientMessage::InputFence { id })
                    }
                    InputMessage::InputFence { id } => {
                        fence = Some((id.clone(), true, Instant::now() + Duration::from_secs(10)));
                        Some(ClientMessage::InputFence { id })
                    }
                    InputMessage::Resize { cols, rows } => Some(ClientMessage::Resize {
                        cols,
                        rows,
                        cell_width_px: 0,
                        cell_height_px: 0,
                    }),
                    InputMessage::Detach {} => {
                        detaching = true;
                        Some(ClientMessage::Detach)
                    }
                    InputMessage::Ping {} => {
                        pong_pending = true;
                        None
                    }
                };
                if let Some(message) = message {
                    to_server.replace(server_bytes(&message)?);
                }
            } else {
                if input.len() >= wire::MAX_LINE_BYTES {
                    return Err(invalid("oversized bridge input line"));
                }
                let mut chunk = [0; 8192];
                let limit = chunk.len().min(wire::MAX_LINE_BYTES - input.len());
                match stdio.read_input(&mut chunk[..limit]) {
                    Ok(0) => {
                        return if input.is_empty() {
                            Ok("stdin_eof")
                        } else {
                            Err(invalid("truncated bridge input"))
                        }
                    }
                    Ok(n) => input.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        if frame_pending.is_none() {
            if let Some(message) = read_server(stream, server_buffer)? {
                match message {
                    ServerMessage::InputFenceResult { id, error } => {
                        fence_ack = fence_result(fence.take(), id, error, Instant::now())?;
                    }
                    ServerMessage::Terminal(frame) => frame_pending = Some(frame),
                    ServerMessage::MouseCapture { enabled } => {
                        mode.0 = enabled;
                        mode_pending = true;
                    }
                    ServerMessage::KittyKeyboardReportAll { enabled } => {
                        mode.1 = enabled;
                        mode_pending = true;
                    }
                    ServerMessage::PrefixInputSource { active } => {
                        mode.2 = active;
                        mode_pending = true;
                    }
                    ServerMessage::ServerShutdown { reason } => {
                        if reason.as_deref() == Some(protocol::EMBEDDED_RENDER_LIMIT_REASON) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                BridgeFailure::RenderLimit,
                            ));
                        }
                        return Ok("server_closed");
                    }
                    ServerMessage::Frame(_) | ServerMessage::Welcome { .. } => {
                        return Err(invalid("unexpected bridge server message"))
                    }
                    // No host-side effects, including prefix input-source actions.
                    ServerMessage::Graphics { .. }
                    | ServerMessage::Clipboard { .. }
                    | ServerMessage::WindowTitle { .. }
                    | ServerMessage::Notify { .. }
                    | ServerMessage::ReloadSoundConfig => {}
                }
            }
        }
        if to_stdout.empty() {
            if let Some(ack) = fence_ack.take() {
                to_stdout.replace(output_bytes(ack)?);
            }
        }
        queue_output(
            to_stdout,
            &mut pong_pending,
            mode,
            &mut mode_pending,
            &mut frame_pending,
        )?;
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn queue_output(
    output: &mut Pending,
    pong_pending: &mut bool,
    mode: (bool, bool, bool),
    mode_pending: &mut bool,
    frame_pending: &mut Option<protocol::TerminalFrame>,
) -> io::Result<()> {
    if !output.empty() {
        return Ok(());
    }
    // A fresh Mode can arrive on every socket read. Heartbeats must win the
    // next free record slot without discarding the latest mode or queued frame.
    if *pong_pending {
        output.replace(output_bytes(OutputMessage::Pong {})?);
        *pong_pending = false;
    } else if *mode_pending {
        output.replace(output_bytes(OutputMessage::Mode {
            mouse_capture: mode.0,
            kitty_report_all: mode.1,
            prefix_input_source: mode.2,
        })?);
        *mode_pending = false;
    } else if let Some(frame) = frame_pending.take() {
        output.replace(output_bytes(OutputMessage::Frame {
            seq: frame.seq,
            cols: frame.width,
            rows: frame.height,
            full: frame.full,
            data_base64: STANDARD.encode(frame.bytes),
        })?);
    }
    Ok(())
}

fn check_liveness(now: Instant, last_input: Instant, output: &Pending) -> io::Result<()> {
    if now.saturating_duration_since(last_input) >= wire::PEER_IDLE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "bridge peer idle limit",
        ));
    }
    // Absolute per-record budget, not a last-write timer: neither trickling
    // stdout nor a live stdin heartbeat can hide a blackholed output stream.
    if output
        .started
        .is_some_and(|started| now.saturating_duration_since(started) >= OUTPUT_RECORD_LIMIT)
    {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "bridge output record deadline",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_release_is_silent_for_old_parent_and_fence_ack_is_explicit_and_matched() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(10);
        assert_eq!(
            fence_result(Some(("f".into(), false, deadline)), "f".into(), None, now).unwrap(),
            None
        );
        assert_eq!(
            fence_result(Some(("f".into(), true, deadline)), "f".into(), None, now).unwrap(),
            Some(OutputMessage::InputFenceAck { id: "f".into() })
        );
        assert!(fence_result(None, "f".into(), None, now).is_err());
        assert!(fence_result(
            Some(("f".into(), true, deadline)),
            "wrong".into(),
            None,
            now
        )
        .is_err());
        assert!(fence_result(
            Some(("f".into(), true, deadline)),
            "f".into(),
            None,
            deadline
        )
        .is_err());
        let failure = fence_result(
            Some(("f".into(), false, deadline)),
            "f".into(),
            Some("full".into()),
            now,
        )
        .unwrap_err();
        assert!(
            matches!(failure_output(&failure), OutputMessage::Error { code, .. } if code == "attachment_release_failed")
        );
    }

    #[test]
    fn render_limit_error_code_comes_from_typed_control_failure_not_error_text() {
        assert_eq!(
            failure_output(&io::Error::new(
                io::ErrorKind::InvalidData,
                BridgeFailure::RenderLimit
            )),
            OutputMessage::Error {
                code: protocol::EMBEDDED_RENDER_LIMIT_REASON.into(),
                message: "embedded frame exceeds transport limit".into()
            }
        );
        assert_eq!(
            failure_output(&io::Error::other(protocol::EMBEDDED_RENDER_LIMIT_REASON)),
            OutputMessage::Error {
                code: "bridge_closed".into(),
                message: "attachment stream closed".into()
            }
        );
    }

    #[test]
    fn continuous_modes_cannot_starve_pong_or_lose_latest_mode_and_queued_frame() {
        let ready = output_bytes(OutputMessage::Ready {
            nonce: "nonce".into(),
            owner: "owner".into(),
            session: "default".into(),
            encoding: "terminal-ansi".into(),
        })
        .unwrap();
        let mut output = Pending::default();
        output.replace(ready.clone());
        let mut pong_pending = true;
        let mut mode_pending = true;
        let mut frame_pending = None;
        queue_output(
            &mut output,
            &mut pong_pending,
            (false, false, false),
            &mut mode_pending,
            &mut frame_pending,
        )
        .unwrap();
        assert_eq!(output.bytes, ready);
        assert!(pong_pending && mode_pending);
        output.advance(Ok(output.bytes.len())).unwrap();

        for step in 0..8 {
            let mode = (step % 2 == 0, step % 3 == 0, step % 4 == 0);
            mode_pending = true; // Another valid Mode arrives on every iteration.
            if step % 2 == 0 {
                pong_pending = true;
            }
            queue_output(
                &mut output,
                &mut pong_pending,
                mode,
                &mut mode_pending,
                &mut frame_pending,
            )
            .unwrap();
            let message = wire::decode_output(&output.bytes).unwrap().message;
            if step % 2 == 0 {
                assert_eq!(message, OutputMessage::Pong {});
                assert!(!pong_pending && mode_pending);
            } else {
                assert_eq!(
                    message,
                    OutputMessage::Mode {
                        mouse_capture: mode.0,
                        kitty_report_all: mode.1,
                        prefix_input_source: mode.2
                    }
                );
                assert!(!mode_pending);
            }
            output.advance(Ok(output.bytes.len())).unwrap();
        }

        // A queued frame stops further socket reads. One Pong, then the latest
        // coalesced mode, must leave the next slot for that exact frame.
        frame_pending = Some(protocol::TerminalFrame {
            seq: 7,
            width: 80,
            height: 24,
            full: true,
            bytes: b"frame".to_vec(),
        });
        mode_pending = true;
        pong_pending = true;
        for expected in [
            OutputMessage::Pong {},
            OutputMessage::Mode {
                mouse_capture: true,
                kitty_report_all: true,
                prefix_input_source: true,
            },
            OutputMessage::Frame {
                seq: 7,
                cols: 80,
                rows: 24,
                full: true,
                data_base64: STANDARD.encode(b"frame"),
            },
        ] {
            queue_output(
                &mut output,
                &mut pong_pending,
                (true, true, true),
                &mut mode_pending,
                &mut frame_pending,
            )
            .unwrap();
            assert_eq!(
                wire::decode_output(&output.bytes).unwrap().message,
                expected
            );
            output.advance(Ok(output.bytes.len())).unwrap();
        }
        assert!(!pong_pending && !mode_pending && frame_pending.is_none());
    }

    #[test]
    fn partial_writes_preserve_framing_and_do_not_renew_record_deadline() {
        let message = ClientMessage::Input {
            data: vec![0, 255, 27, b'x'],
        };
        let mut pending = Pending::default();
        pending.replace(server_bytes(&message).unwrap());
        let started = pending.started.unwrap();
        let mut delivered = Vec::new();
        while !pending.empty() {
            let offset = pending.offset;
            pending
                .advance(Err(io::ErrorKind::WouldBlock.into()))
                .unwrap();
            pending
                .advance(Err(io::ErrorKind::Interrupted.into()))
                .unwrap();
            assert_eq!(pending.offset, offset);
            assert_eq!(pending.started, Some(started));
            delivered.push(pending.bytes[pending.offset]);
            pending.advance(Ok(1)).unwrap();
            if !pending.empty() {
                assert_eq!(pending.started, Some(started));
            }
        }
        assert_eq!(pending.started, None);
        let decoded: ClientMessage =
            protocol::read_message(&mut delivered.as_slice(), protocol::MAX_FRAME_SIZE).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn output_deadline_is_absolute_while_healthy_heartbeats_outlive_idle_limit() {
        let start = Instant::now();
        let mut pending = Pending::default();
        pending.replace(vec![0; 64]);
        pending.started = Some(start);
        for second in 1..10 {
            let now = start + Duration::from_secs(second);
            // Even genuine one-byte progress plus current valid stdin cannot
            // extend this record's absolute ten-second deadline.
            pending.advance(Ok(1)).unwrap();
            assert!(check_liveness(now, now, &pending).is_ok());
        }
        let now = start + OUTPUT_RECORD_LIMIT;
        assert_eq!(
            check_liveness(now, now, &pending).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        let empty = Pending::default();
        for second in (0..=60).step_by(2) {
            let now = start + Duration::from_secs(second);
            assert!(check_liveness(now, now, &empty).is_ok());
        }
        let now = start + wire::PEER_IDLE_LIMIT;
        assert_eq!(
            check_liveness(now, start, &empty).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn incremental_server_framing_survives_split_headers_payloads_and_would_block() {
        struct Fragmented {
            bytes: io::Cursor<Vec<u8>>,
            pending: bool,
        }
        impl Read for Fragmented {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.pending = !self.pending;
                if self.pending {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                let count = bytes.len().min(1);
                self.bytes.read(&mut bytes[..count])
            }
        }
        let expected = ServerMessage::Welcome {
            version: protocol::PROTOCOL_VERSION,
            encoding: RenderEncoding::TerminalAnsi,
            error: None,
        };
        let mut framed = Vec::new();
        protocol::write_message(&mut framed, &expected).unwrap();
        let mut reader = Fragmented {
            bytes: io::Cursor::new(framed.clone()),
            pending: false,
        };
        let mut buffer = Vec::new();
        let mut received = None;
        for _ in 0..framed.len() * 2 {
            if let Some(message) = read_server(&mut reader, &mut buffer).unwrap() {
                received = Some(message);
                break;
            }
        }
        assert_eq!(received, Some(expected));
        assert!(buffer.is_empty());
        assert!(read_server(&mut reader, &mut buffer).unwrap().is_none());
        assert_eq!(
            read_server(&mut reader, &mut buffer).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut oversized = io::Cursor::new(((protocol::MAX_FRAME_SIZE + 1) as u32).to_le_bytes());
        assert_eq!(
            read_server(&mut oversized, &mut Vec::new())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn options_are_required_unique_and_bounded() {
        let valid = [
            "--expected-incarnation=-owner",
            "--nonce=-nonce",
            "--cols=80",
            "--rows=24",
        ]
        .map(String::from);
        assert!(parse_options(&valid).is_ok());
        for end in 0..4 {
            assert!(parse_options(&valid[..end]).is_err());
        }
        let mut duplicate = valid.to_vec();
        duplicate.push("--rows=20".into());
        assert!(parse_options(&duplicate).is_err());
        for replacement in ["--cols=0", "--cols=513", "--cols=65536", "--cols=-1"] {
            let mut args = valid.clone();
            args[2] = replacement.into();
            assert!(parse_options(&args).is_err());
        }
    }
}
