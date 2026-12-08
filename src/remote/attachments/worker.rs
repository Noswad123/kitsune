use std::io::{self, Read, Write};
use std::process::Stdio;

use super::*;
use crate::remote::attachment_protocol::{
    self as protocol, InputMessage, InputRecord, OutputMessage,
};

const STARTUP_LIMIT: Duration = Duration::from_secs(10);
const STDERR_LIMIT: usize = 64 * 1024;

fn io_error(e: io::Error) -> ErrorBody {
    error("attachment_io", diagnostic(e.to_string().as_bytes()))
}
fn diagnostic(bytes: &[u8]) -> String {
    let mut result = String::new();
    for ch in String::from_utf8_lossy(bytes).chars() {
        let escaped = if ch.is_control() {
            ch.escape_default().to_string()
        } else {
            ch.to_string()
        };
        if result.len() + escaped.len() > 4096 {
            break;
        }
        result.push_str(&escaped);
    }
    result
}
pub(super) fn encode(message: InputMessage) -> Outcome<Vec<u8>> {
    protocol::encode_input(&InputRecord {
        version: protocol::VERSION,
        message,
    })
    .map_err(|e| error("attachment_protocol", e.to_string()))
}

type PendingInput = Option<(Vec<u8>, usize, Option<(usize, u64)>)>;

pub(super) fn discard_unsent(pending: &mut PendingInput, state: &mut Shared) {
    if let Some((_, 0, Some((count, epoch)))) = pending {
        if *epoch != state.input_epoch {
            state.pending_bytes -= *count;
            state.pending_messages -= 1;
            *pending = None;
        }
    }
}

pub(super) fn run(
    endpoint: Endpoint,
    params: AttachmentOpenParams,
    policy: OpeningPolicy,
    parent: &str,
    claims: &Claims,
    shared: Arc<Mutex<Shared>>,
    cancelled: &AtomicBool,
    wake: &Wake,
) -> Outcome<()> {
    let result = run_inner(
        endpoint, params, policy, parent, claims, shared, cancelled, wake,
    );
    // A requested close is successful once the owned process group has been dropped.
    if cancelled.load(Ordering::Acquire) {
        Ok(())
    } else {
        result
    }
}

fn run_inner(
    endpoint: Endpoint,
    mut params: AttachmentOpenParams,
    policy: OpeningPolicy,
    parent: &str,
    claims: &Claims,
    shared: Arc<Mutex<Shared>>,
    cancelled: &AtomicBool,
    wake: &Wake,
) -> Outcome<()> {
    let runtime = super::control::describe(&endpoint, cancelled)?;
    {
        let mut state = lock(&shared);
        state.info.discovered_incarnation = Some(runtime.incarnation.clone());
        if matches!(&policy, OpeningPolicy::Discover) {
            state.info.expected_incarnation = runtime.incarnation.clone();
        }
        state.revision();
        state.metadata_changed();
    }
    if runtime.incarnation == parent {
        return Err(error(
            "attachment_self_owner",
            "cannot attach this runtime to itself",
        ));
    }
    if matches!(&policy, OpeningPolicy::Expected(expected) if expected != &runtime.incarnation)
        || runtime.session != params.session
    {
        return Err(error(
            "runtime_incarnation_mismatch",
            "remote owner/session changed; no automatic refresh or retry",
        ));
    }
    if runtime
        .embedded_attachment
        .as_ref()
        .is_none_or(|cap| cap.version != 1)
        || runtime
            .attachment_stream
            .as_ref()
            .is_none_or(|cap| cap.version != 1)
    {
        return Err(error(
            "attachment_unsupported",
            "remote requires embedded_attachment and attachment_stream version 1",
        ));
    }
    {
        let mut state = lock(&shared);
        claim(claims, &runtime.incarnation, &state.info.attachment_id)?;
        params.expected_incarnation = runtime.incarnation.clone();
        state.info.expected_incarnation = runtime.incarnation.clone();
        state.fence_supported = runtime
            .attachment_input_fence
            .as_ref()
            .is_some_and(|cap| cap.version == ATTACHMENT_INPUT_FENCE_VERSION);
        state.runtime = Some(runtime);
        state.inventory_at = Some(Instant::now());
        state.control_completed = state.inventory_at;
        state.inventory_revision += 1;
        state.refreshing = false;
        state.revision();
        state.metadata_changed();
    }
    wake.signal();
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    let nonce = uuid::Uuid::new_v4().to_string();
    let mut command = endpoint.stream_command(&[
        "client-bridge".into(),
        format!("--expected-incarnation={}", params.expected_incarnation),
        format!("--nonce={nonce}"),
        format!("--cols={}", params.cols),
        format!("--rows={}", params.rows),
    ]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = crate::platform::OwnedProcessGroup::spawn(&mut command).map_err(io_error)?;
    // Reverse drop order gates input before the process owner's potentially
    // blocking cleanup on every post-spawn return or unwind, including setup errors.
    let _closing = ClosingOnDrop {
        shared: &shared,
        wake,
    };
    // The group guard exists before every fallible pipe operation. Its Drop kills
    // descendants and reaps the direct child on every return, including EOF.
    let mut stdin = process
        .child
        .stdin
        .take()
        .ok_or_else(|| error("attachment_io", "missing stdin"))?;
    let mut stdout = process
        .child
        .stdout
        .take()
        .ok_or_else(|| error("attachment_io", "missing stdout"))?;
    let mut stderr = process
        .child
        .stderr
        .take()
        .ok_or_else(|| error("attachment_io", "missing stderr"))?;
    crate::platform::nonblocking_child_streams(&stdin, &stdout, &stderr).map_err(io_error)?;
    let started = Instant::now();
    let mut ready = false;
    let mut sequence: Option<u64> = None;
    let mut resync_deadline = None;
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let mut pending: PendingInput = None;
    let mut last_ping = Instant::now();
    let mut last_pong = Instant::now();
    let mut recovery_resize = false;
    let mut last_recovery: Option<Instant> = None;
    let mut stdout_eof = false;
    let mut input_started = Instant::now();
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let now = Instant::now();
        if lock(&shared)
            .fence
            .as_ref()
            .is_some_and(|fence| !fence.acknowledged && now >= fence.deadline)
        {
            return Err(error(
                "attachment_fence_deadline",
                "remote input fence was not acknowledged within ten seconds",
            ));
        }
        if pending.is_none() {
            input_started = now;
        } else if now.duration_since(input_started) >= STARTUP_LIMIT {
            return Err(error(
                "attachment_input_deadline",
                "bridge input exceeded its write deadline; release delivery is not confirmed",
            ));
        }
        if !ready && now.duration_since(started) >= STARTUP_LIMIT {
            return Err(error(
                "attachment_startup_deadline",
                "no checked Ready receipt within ten seconds",
            ));
        }
        if resync_deadline.is_some_and(|deadline| now >= deadline) {
            return Err(error(
                "attachment_resync_deadline",
                "no full frame within ten seconds",
            ));
        }
        if ready && now.duration_since(last_pong) >= protocol::PEER_IDLE_LIMIT {
            return Err(error(
                "attachment_peer_idle",
                "peer did not answer heartbeat within fifteen seconds",
            ));
        }
        if pending.is_none() && ready {
            let (fence, release) = {
                let mut state = lock(&shared);
                let fence = state
                    .fence
                    .as_mut()
                    .filter(|fence| !fence.sent)
                    .map(|fence| {
                        fence.sent = true;
                        fence.id.clone()
                    });
                let release = std::mem::take(&mut state.release);
                (fence, release)
            };
            let message = if let Some(id) = fence {
                // The fence includes release, so a coalesced release is satisfied too.
                Some(InputMessage::InputFence { id })
            } else if release {
                Some(InputMessage::ReleaseInput {})
            } else if recovery_resize {
                recovery_resize = false;
                let mut state = lock(&shared);
                // Recover at the latest desired size, not a buffered frame's old size.
                // Consume the matching user slot under this lock; later requests refill it
                // and follow this record even if its write is already in flight.
                let size = state.info.requested_geometry;
                state.resize = None;
                // Existing remote resize promotes this client and repaints peers.
                Some(InputMessage::Resize {
                    cols: size.cols,
                    rows: size.rows,
                })
            } else if now.duration_since(last_ping) >= protocol::HEARTBEAT_INTERVAL {
                last_ping = now;
                Some(InputMessage::Ping {})
            } else {
                lock(&shared)
                    .resize
                    .take()
                    .map(|size| InputMessage::Resize {
                        cols: size.cols,
                        rows: size.rows,
                    })
            };
            if let Some(message) = message {
                pending = Some((encode(message)?, 0, None));
            } else {
                let mut state = lock(&shared);
                if state.info.phase == AttachmentPhase::Ready && !state.release {
                    if let Some(input) = state.input.pop_front() {
                        pending = Some((input.record, 0, Some((input.count, input.epoch))));
                    }
                }
            }
        }
        // Hold the mailbox lock across the nonblocking write: cancellation and
        // the first byte of an input record must have a single ordering point.
        let mut state = lock(&shared);
        discard_unsent(&mut pending, &mut state);
        if let Some((bytes, offset, input_count)) = &mut pending {
            match stdin.write(&bytes[*offset..]) {
                Ok(0) => return Err(error("attachment_io", "bridge stdin closed")),
                Ok(count) => {
                    *offset += count;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(io_error(e)),
            }
            if *offset == bytes.len() {
                if let Some((count, _)) = input_count {
                    state.pending_bytes -= *count;
                    state.pending_messages -= 1;
                }
                pending = None;
            }
        }
        drop(state);
        // Exactly one bounded read per pipe per turn. A flooding peer cannot
        // starve cancellation, heartbeat, input, stderr limits or deadlines.
        let mut chunk = [0u8; 8192];
        if !stdout_eof {
            match stdout.read(&mut chunk) {
                Ok(0) => stdout_eof = true,
                Ok(count) => output.extend_from_slice(&chunk[..count]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(io_error(e)),
            }
        }
        match stderr.read(&mut chunk) {
            Ok(count) => {
                if diagnostics.len() + count > STDERR_LIMIT {
                    return Err(error("attachment_stderr_limit", diagnostic(&diagnostics)));
                }
                diagnostics.extend_from_slice(&chunk[..count]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(io_error(e)),
        }
        let mut consumed = 0;
        for _ in 0..32 {
            let Some(length) = output[consumed..].iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let end = consumed + length + 1;
            if end - consumed > protocol::MAX_LINE_BYTES {
                return Err(error(
                    "attachment_line_limit",
                    "bridge record exceeds line limit",
                ));
            }
            let record = protocol::decode_output(&output[consumed..end])
                .map_err(|e| error("attachment_protocol", e.to_string()))?;
            consumed = end;
            match record.message {
                OutputMessage::Ready {
                    nonce: receipt,
                    owner,
                    session,
                    encoding,
                } => {
                    if ready
                        || receipt != nonce
                        || owner != params.expected_incarnation
                        || session != params.session
                        || encoding != "terminal-ansi"
                    {
                        return Err(error(
                            "attachment_receipt",
                            "duplicate or mismatched Ready receipt",
                        ));
                    }
                    ready = true;
                    last_pong = Instant::now();
                    resync_deadline = Some(Instant::now() + STARTUP_LIMIT);
                    lock(&shared).phase(AttachmentPhase::AwaitingFrame);
                    wake.signal();
                }
                OutputMessage::Frame {
                    seq,
                    cols,
                    rows,
                    full,
                    data_base64,
                } if ready => {
                    let observed = geometry(cols, rows)?;
                    if sequence.is_some_and(|last| seq <= last || (!full && seq != last + 1)) {
                        return Err(error(
                            "attachment_sequence",
                            "nonmonotonic or noncontiguous frame sequence",
                        ));
                    }
                    sequence = Some(seq);
                    let decoded = STANDARD
                        .decode(&data_base64)
                        .map_err(|_| error("attachment_protocol", "invalid frame base64"))?;
                    if decoded.len() > protocol::MAX_FRAME_BYTES {
                        return Err(error("attachment_frame_limit", "frame exceeds 2 MiB"));
                    }
                    let mut state = lock(&shared);
                    if !full
                        && state
                            .info
                            .observed_geometry
                            .is_some_and(|size| size != observed)
                    {
                        return Err(error(
                            "attachment_geometry",
                            "diff changed geometry without full baseline",
                        ));
                    }
                    let metadata_changed = state.info.observed_geometry != Some(observed)
                        || (full && !state.info.cache_valid);
                    state.info.observed_geometry = Some(observed);
                    if full {
                        state.clear_cache();
                        resync_deadline = None;
                        recovery_resize = false;
                        state.info.cache_valid = true;
                        state.phase(AttachmentPhase::Ready);
                    } else if !state.info.cache_valid {
                        if state.info.phase != AttachmentPhase::Resyncing
                            && state.info.phase != AttachmentPhase::Closing
                        {
                            return Err(error("attachment_baseline", "diff before full baseline"));
                        }
                        continue;
                    }
                    if state.cache_bytes + decoded.len() > MAX_CACHE_BYTES
                        || state.frames.len() >= MAX_CACHE_FRAMES
                    {
                        state.clear_cache();
                        state.phase(AttachmentPhase::Resyncing);
                        state.metadata_changed();
                        // Do not restart this deadline on further diffs.
                        if resync_deadline.is_none() {
                            let now = Instant::now();
                            if last_recovery.is_some_and(|last: Instant| {
                                now.duration_since(last) < protocol::HEARTBEAT_INTERVAL
                            }) {
                                return Err(error(
                                    "attachment_resync_limit",
                                    "cache overflow recurred before recovery cooldown",
                                ));
                            }
                            last_recovery = Some(now);
                            resync_deadline = Some(Instant::now() + STARTUP_LIMIT);
                            recovery_resize = true;
                        }
                    } else {
                        let cursor = state.next_cursor;
                        state.next_cursor = cursor
                            .checked_add(1)
                            .ok_or_else(|| error("attachment_cursor", "cursor space exhausted"))?;
                        state.frames.push_back(AttachmentFrame {
                            cursor,
                            seq,
                            cols,
                            rows,
                            full,
                            data_base64,
                        });
                        state.cache_bytes += decoded.len();
                        state.info.first_cursor = state.frames.front().map(|frame| frame.cursor);
                        state.info.last_cursor = Some(cursor);
                        state.revision();
                    }
                    if metadata_changed {
                        state.metadata_changed();
                    }
                    state.frame_changed();
                    drop(state);
                }
                OutputMessage::Mode {
                    mouse_capture,
                    kitty_report_all,
                    prefix_input_source,
                } if ready => {
                    let mut state = lock(&shared);
                    let modes = AttachmentModes {
                        mouse_capture,
                        kitty_report_all,
                        prefix_input_source,
                    };
                    if state.info.modes != modes {
                        state.info.modes = modes;
                        state.revision();
                        state.metadata_changed();
                    }
                    drop(state);
                    wake.signal();
                }
                OutputMessage::Pong {} if ready => last_pong = Instant::now(),
                OutputMessage::InputFenceAck { id } if ready => {
                    let mut state = lock(&shared);
                    let Some(fence) = state.fence.as_mut() else {
                        return Err(error(
                            "attachment_fence_ack",
                            "unsolicited input fence acknowledgement",
                        ));
                    };
                    if !fence.sent
                        || fence.acknowledged
                        || fence.id != id
                        || Instant::now() >= fence.deadline
                    {
                        return Err(error(
                            "attachment_fence_ack",
                            "late, duplicate or mismatched input fence acknowledgement",
                        ));
                    }
                    fence.acknowledged = true;
                    drop(state);
                    wake.signal();
                }
                OutputMessage::Closed { .. } if ready => return Ok(()),
                OutputMessage::Error { code, message } => {
                    return Err(error(&code, diagnostic(message.as_bytes())))
                }
                _ => {
                    return Err(error(
                        "attachment_protocol",
                        "record is not allowed before Ready",
                    ))
                }
            }
        }
        if consumed != 0 {
            output.drain(..consumed);
        }
        if output.len() > protocol::MAX_LINE_BYTES {
            return Err(error(
                "attachment_line_limit",
                "unterminated or undrained record exceeds limit",
            ));
        }
        if stdout_eof && !output.contains(&b'\n') {
            return Err(error(
                "attachment_eof",
                format!("bridge ended without Closed: {}", diagnostic(&diagnostics)),
            ));
        }
        // Observe without reaping, but drain stdout through EOF before deciding:
        // the child's last complete Closed/Error can still be in the pipe.
        let _exited = process.has_exited().map_err(io_error)?;
        std::thread::sleep(Duration::from_millis(2));
    }
}
