#![cfg(any(target_os = "linux", target_os = "macos"))]

//! Hidden helper tests use only pipes and a controlled private-protocol socket.
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::{json, Value};

const PROTOCOL: u32 = 18;
const TIMEOUT: Duration = Duration::from_secs(7);

struct Fixture {
    root: PathBuf,
    child: Option<Child>,
    output: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "b{}",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        ));
        fs::create_dir(&root).unwrap();
        Self {
            root,
            child: None,
            output: Vec::new(),
        }
    }

    fn listener(&self, named: bool) -> UnixListener {
        let socket = if named {
            self.root
                .join("c")
                .join(if cfg!(debug_assertions) {
                    "kitsune-dev"
                } else {
                    "kitsune"
                })
                .join("sessions/s/kitsune-client.sock")
        } else {
            self.root.join("api-client.sock")
        };
        assert!(
            socket.as_os_str().as_bytes().len() < 104,
            "use a short disk-backed TMPDIR for bridge fixtures: {}",
            socket.display()
        );
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    fn start(&mut self, named: bool) -> UnixListener {
        let listener = self.listener(named);
        self.spawn(named);
        listener
    }

    fn spawn(&mut self, named: bool) {
        // Invalid user config is intentional: this helper must never load it.
        fs::write(self.root.join("config.toml"), "not [ valid config").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        command
            .env_clear()
            .env("HOME", &self.root)
            .env("TMPDIR", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_RUNTIME_DIR", &self.root)
            .env("KITSUNE_CONFIG_PATH", self.root.join("config.toml"))
            .env("KITSUNE_SOCKET_PATH", self.root.join("api.sock"))
            .env("KITSUNE_REMOTE_KEYBINDINGS", "local")
            .env("KITSUNE_RENDER_ENCODING", "semantic-frame")
            .args([
                "client-bridge",
                "--expected-incarnation=-checked-owner",
                "--nonce=-receipt-nonce",
                "--cols=80",
                "--rows=24",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if named {
            command.args(["--session", "s"]);
        }
        self.child = Some(command.spawn().unwrap());
        let child = self.child.as_ref().unwrap();
        nonblocking(child.stdin.as_ref().unwrap().as_raw_fd());
        nonblocking(child.stdout.as_ref().unwrap().as_raw_fd());
    }

    fn accept(&mut self, listener: &UnixListener) -> UnixStream {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                    return stream;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("accept: {e}"),
            }
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "helper exited before admission"
            );
            assert!(Instant::now() < deadline, "helper did not connect");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn input(&mut self, bytes: &[u8]) {
        let deadline = Instant::now() + TIMEOUT;
        let mut offset = 0;
        while offset < bytes.len() {
            match self
                .child
                .as_mut()
                .unwrap()
                .stdin
                .as_mut()
                .unwrap()
                .write(&bytes[offset..])
            {
                Ok(0) => panic!("stdin closed"),
                Ok(n) => offset += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("stdin: {e}"),
            }
            assert!(Instant::now() < deadline, "helper stopped reading input");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn command(&mut self, value: Value) {
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        self.input(&bytes);
    }

    fn record(&mut self) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(end) = self.output.iter().position(|b| *b == b'\n') {
                let value = serde_json::from_slice(&self.output[..end]).unwrap();
                self.output.drain(..=end);
                return value;
            }
            let mut bytes = [0; 8192];
            match self
                .child
                .as_mut()
                .unwrap()
                .stdout
                .as_mut()
                .unwrap()
                .read(&mut bytes)
            {
                Ok(0) => panic!("helper stdout closed before record"),
                Ok(n) => self.output.extend_from_slice(&bytes[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("stdout: {e}"),
            }
            assert!(
                self.output.len() <= 3 * 1024 * 1024,
                "unbounded helper output"
            );
            assert!(Instant::now() < deadline, "helper record deadline");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                return status.success();
            }
            assert!(
                Instant::now() < deadline,
                "helper exceeded exit deadline (stdin stays open)"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Err(e) = fs::remove_dir_all(&self.root) {
            eprintln!(
                "bridge fixture cleanup failed at {}: {e}",
                self.root.display()
            );
        }
    }
}

fn nonblocking(fd: i32) {
    // SAFETY: fd is borrowed from a live child pipe owned by the fixture.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(flags >= 0);
    assert_eq!(
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
}

fn send(peer: &mut UnixStream, value: impl Serialize) {
    let bytes = bincode::serde::encode_to_vec(value, bincode::config::standard()).unwrap();
    assert!(bytes.len() <= 2 * 1024 * 1024);
    peer.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
    peer.write_all(&bytes).unwrap();
}

fn receive<T: serde::de::DeserializeOwned>(peer: &mut UnixStream) -> T {
    let mut length = [0; 4];
    peer.read_exact(&mut length).unwrap();
    let length = u32::from_le_bytes(length) as usize;
    assert!(length < 128 * 1024);
    let mut bytes = vec![0; length];
    peer.read_exact(&mut bytes).unwrap();
    let (value, used) =
        bincode::serde::decode_from_slice(&bytes, bincode::config::standard()).unwrap();
    assert_eq!(used, length);
    value
}

fn admit(f: &mut Fixture, listener: &UnixListener, named: bool) -> UnixStream {
    let mut peer = f.accept(listener);
    let hello: (u32, u32, u16, u16, u32, u32, u32, String) = receive(&mut peer);
    assert_eq!(
        hello,
        (10, PROTOCOL, 80, 24, 0, 0, 1, "-checked-owner".into())
    );
    send(&mut peer, (0_u32, PROTOCOL, 1_u32, None::<String>));
    assert_eq!(
        f.record(),
        json!({"version":1,"type":"ready","nonce":"-receipt-nonce","owner":"-checked-owner","session":if named { "s" } else { "default" },"encoding":"terminal-ansi"})
    );
    peer
}

#[test]
fn rejected_or_wrong_encoding_admission_never_emits_ready_or_retries() {
    for (version, encoding, error) in [
        (PROTOCOL, 1, Some("owner mismatch")),
        (PROTOCOL - 1, 1, None),
        (PROTOCOL, 0, None),
    ] {
        let mut f = Fixture::new();
        let listener = f.start(false);
        let mut peer = f.accept(&listener);
        let _: (u32, u32, u16, u16, u32, u32, u32, String) = receive(&mut peer);
        send(
            &mut peer,
            (0_u32, version, encoding as u32, error.map(str::to_owned)),
        );
        assert!(!f.wait(TIMEOUT));
        let mut bytes = Vec::new();
        f.child
            .as_mut()
            .unwrap()
            .stdout
            .as_mut()
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.is_empty(), "rejection emitted output: {bytes:?}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn receipt_raw_input_resize_detach_modes_and_suppressed_host_actions() {
    for named in [false, true] {
        let mut f = Fixture::new();
        let listener = f.start(named);
        let mut peer = admit(&mut f, &listener, named);
        for value in [(9_u32, true), (10, true), (11, true)] {
            send(&mut peer, value);
        }
        let mut modes = Vec::new();
        for _ in 0..3 {
            modes.push(f.record());
        }
        assert_eq!(
            modes.last().unwrap(),
            &json!({"version":1,"type":"mode","mouse_capture":true,"kitty_report_all":true,"prefix_input_source":true})
        );
        send(&mut peer, (3_u32, vec![27_u8, b'G'])); // Graphics
        send(&mut peer, (6_u32, "clipboard"));
        send(&mut peer, (7_u32, Some("host title")));
        send(&mut peer, 8_u32); // ReloadSoundConfig
        send(&mut peer, (5_u32, 0_u32, "sound", Some("body")));
        let ansi = b"\x1b[2J\x1b]52;c;do-not-execute\x07";
        send(
            &mut peer,
            (2_u32, 42_u64, 80_u16, 24_u16, true, ansi.as_slice()),
        );
        assert_eq!(
            f.record(),
            json!({"version":1,"type":"frame","seq":42,"cols":80,"rows":24,"full":true,"data_base64":STANDARD.encode(ansi)})
        );
        let raw = [0, 255, 27, b'[', b'M'];
        f.command(json!({"version":1,"type":"input","data_base64":STANDARD.encode(raw)}));
        assert_eq!(receive::<(u32, Vec<u8>)>(&mut peer), (1, raw.to_vec()));
        // Same size is deliberately forwarded: server promotion/repaint policy
        // is not replaced by a client-local no-op refresh.
        f.command(json!({"version":1,"type":"resize","cols":80,"rows":24}));
        assert_eq!(
            receive::<(u32, u16, u16, u32, u32)>(&mut peer),
            (3, 80, 24, 0, 0)
        );
        f.command(json!({"version":1,"type":"ping"}));
        assert_eq!(f.record(), json!({"version":1,"type":"pong"}));
        f.command(json!({"version":1,"type":"detach"}));
        assert_eq!(receive::<u32>(&mut peer), 4);
        assert!(f.wait(TIMEOUT));
    }
}

#[test]
fn malformed_lines_and_oversized_decoded_input_fail_closed() {
    for line in [
        b"{\"version\":1,\"type\":\"ping\",\"extra\":{\"x\":1,\"x\":2}}\n".to_vec(),
        b"{\"version\":1,\"type\":\"ping\"} {}\n".to_vec(),
        b"{\"version\":2,\"type\":\"ping\"}\n".to_vec(),
        b"{\"version\":1,\"type\":\"resize\",\"cols\":0,\"rows\":1}\n".to_vec(),
        format!(
            "{{\"version\":1,\"type\":\"input\",\"data_base64\":\"{}\"}}\n",
            STANDARD.encode(vec![0; 65537])
        )
        .into_bytes(),
    ] {
        let mut f = Fixture::new();
        let listener = f.start(false);
        let _peer = admit(&mut f, &listener, false);
        f.input(&line);
        assert!(!f.wait(TIMEOUT));
    }
}

#[test]
fn eof_broken_output_and_partial_server_frames_exit_with_stdin_open() {
    for scenario in 0..4 {
        let mut f = Fixture::new();
        let listener = f.start(false);
        let mut peer = admit(&mut f, &listener, false);
        match scenario {
            0 => {
                f.child.as_mut().unwrap().stdin.take();
            }
            1 => {
                peer.shutdown(std::net::Shutdown::Both).unwrap();
            }
            2 => {
                f.child.as_mut().unwrap().stdout.take();
                send(
                    &mut peer,
                    (2_u32, 1_u64, 80_u16, 24_u16, true, b"frame".as_slice()),
                );
            }
            _ => {
                peer.write_all(&[20, 0, 0, 0, 2]).unwrap();
                peer.shutdown(std::net::Shutdown::Write).unwrap();
            }
        }
        f.wait(TIMEOUT);
    }
}

#[test]
fn admission_stall_is_bounded_without_stdin_reader_thread() {
    let mut f = Fixture::new();
    let listener = f.start(false);
    let _peer = f.accept(&listener);
    assert!(!f.wait(TIMEOUT));
}

#[test]
fn blocked_stdout_does_not_disable_peer_idle_deadline() {
    let mut f = Fixture::new();
    let listener = f.start(false);
    let mut peer = admit(&mut f, &listener, false);
    // Fill the helper's stdout pipe, then blackhole it while keeping stdin open.
    send(
        &mut peer,
        (2_u32, 1_u64, 80_u16, 24_u16, true, vec![b'x'; 1024 * 1024]),
    );
    assert!(!f.wait(Duration::from_secs(18)));
}

#[test]
fn saturated_connect_has_one_admission_deadline_and_observes_parent_hup() {
    use interprocess::local_socket::{ConnectOptions, GenericFilePath, ToFsName};
    use interprocess::os::unix::uds_local_socket::Stream;

    for parent_closes in [false, true] {
        let mut f = Fixture::new();
        let listener = f.listener(false);
        // SAFETY: Change only this fixture-owned listening socket's backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
        let socket = f.root.join("api-client.sock");
        let mut occupied = Vec::new();
        for _ in 0..16 {
            let stream = ConnectOptions::new()
                .name(socket.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .wait_mode(interprocess::ConnectWaitMode::Deferred)
                .nonblocking_stream(true)
                .connect_sync_as::<Stream>()
                .unwrap();
            occupied.push(stream);
        }
        assert!(
            occupied
                .iter()
                .any(|stream| stream.inner().peer_addr().is_err()),
            "fixture did not saturate backlog"
        );
        f.spawn(false);
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            f.child.as_mut().unwrap().try_wait().unwrap().is_none(),
            "unconnected EAGAIN socket was treated as admitted or failed without retry"
        );
        if parent_closes {
            f.child.as_mut().unwrap().stdin.take();
        }
        assert!(!f.wait(if parent_closes {
            Duration::from_secs(2)
        } else {
            TIMEOUT
        }));
        let mut bytes = Vec::new();
        f.child
            .as_mut()
            .unwrap()
            .stdout
            .as_mut()
            .unwrap()
            .take(4096)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.is_empty(), "connect failure must not emit Ready");
    }
}

#[test]
fn split_welcome_completes_only_after_the_entire_record() {
    let mut f = Fixture::new();
    let listener = f.start(false);
    let mut peer = f.accept(&listener);
    let _: (u32, u32, u16, u16, u32, u32, u32, String) = receive(&mut peer);
    let payload = bincode::serde::encode_to_vec(
        (0_u32, PROTOCOL, 1_u32, None::<String>),
        bincode::config::standard(),
    )
    .unwrap();
    let mut bytes = (payload.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&payload);
    peer.write_all(&bytes[..3]).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        f.child
            .as_mut()
            .unwrap()
            .stdout
            .as_mut()
            .unwrap()
            .read(&mut [0])
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    for byte in &bytes[3..] {
        peer.write_all(&[*byte]).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    let ready = f.record();
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["owner"], "-checked-owner");
    f.child.as_mut().unwrap().stdin.take();
    assert!(f.wait(TIMEOUT));
}

#[test]
fn trickling_welcome_cannot_extend_admission_and_parent_eof_cancels_it() {
    for parent_closes in [false, true] {
        let mut f = Fixture::new();
        let listener = f.start(false);
        let mut peer = f.accept(&listener);
        let _: (u32, u32, u16, u16, u32, u32, u32, String) = receive(&mut peer);
        let payload = bincode::serde::encode_to_vec(
            (0_u32, PROTOCOL, 1_u32, Some("rejection".repeat(128))),
            bincode::config::standard(),
        )
        .unwrap();
        peer.write_all(&(payload.len() as u32).to_le_bytes())
            .unwrap();
        if parent_closes {
            peer.write_all(&payload[..1]).unwrap();
            f.child.as_mut().unwrap().stdin.take();
            assert!(!f.wait(Duration::from_secs(2)));
        } else {
            let deadline = Instant::now() + TIMEOUT;
            let mut offset = 0;
            loop {
                if let Some(status) = f.child.as_mut().unwrap().try_wait().unwrap() {
                    assert!(!status.success());
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "trickled Welcome extended admission deadline"
                );
                if offset < payload.len() {
                    match peer.write(&payload[offset..offset + 1]) {
                        Ok(1) => offset += 1,
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                            ) => {}
                        other => panic!("trickle write: {other:?}"),
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let mut bytes = Vec::new();
        f.child
            .as_mut()
            .unwrap()
            .stdout
            .as_mut()
            .unwrap()
            .take(4096)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.is_empty(), "partial Welcome emitted Ready");
    }
}

#[test]
fn blocked_output_and_queued_frame_exit_after_socket_eof_despite_continuing_pings() {
    let mut f = Fixture::new();
    let listener = f.start(false);
    let mut peer = admit(&mut f, &listener, false);
    send(
        &mut peer,
        (2_u32, 1_u64, 80_u16, 24_u16, true, vec![b'x'; 1024 * 1024]),
    );
    send(
        &mut peer,
        (2_u32, 2_u64, 80_u16, 24_u16, false, b"queued".as_slice()),
    );
    peer.shutdown(std::net::Shutdown::Both).unwrap();
    // Leave stdout open but unread, and stdin alive. The queued frame prevents
    // reading UDS EOF; only the independent output-record budget can end this.
    let deadline = Instant::now() + Duration::from_secs(14);
    let ping = b"{\"version\":1,\"type\":\"ping\"}\n";
    loop {
        if let Some(status) = f.child.as_mut().unwrap().try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "live heartbeats hid blackholed stdout/socket EOF"
        );
        match f
            .child
            .as_mut()
            .unwrap()
            .stdin
            .as_mut()
            .unwrap()
            .write(ping)
        {
            Ok(n) => assert_eq!(n, ping.len()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                assert!(!f.wait(TIMEOUT));
                break;
            }
            Err(error) => panic!("heartbeat write: {error}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn exact_render_limit_close_reason_is_a_framed_failure_not_a_normal_close() {
    // Private control metadata, never a screen/ANSI substring classifier.
    const REASON: &str = "embedded_frame_too_large";
    for (reason, baseline) in [
        (Some(REASON), false),
        (Some(REASON), true),
        (Some("detached"), false),
        (Some("embedded_frame_too_large_suffix"), false),
        (None, false),
    ] {
        let mut f = Fixture::new();
        let listener = f.start(false);
        let mut peer = admit(&mut f, &listener, false);
        if baseline {
            send(
                &mut peer,
                (2_u32, 1_u64, 80_u16, 24_u16, true, b"baseline".as_slice()),
            );
            assert_eq!(f.record()["type"], "frame");
        }
        send(&mut peer, (4_u32, reason));
        let record = f.record();
        let failed = reason == Some(REASON);
        if failed {
            assert_eq!(
                record,
                json!({"version":1, "type":"error", "code":REASON, "message":"embedded frame exceeds transport limit"})
            );
        } else {
            assert_eq!(
                record,
                json!({"version":1, "type":"closed", "reason":"server_closed"})
            );
        }
        assert_eq!(f.wait(TIMEOUT), !failed);
        // Failure requests only presentation detach, not a server/workspace stop.
        assert_eq!(receive::<u32>(&mut peer), 4);
        assert!(f.output.is_empty());
        let mut trailing = Vec::new();
        f.child
            .as_mut()
            .unwrap()
            .stdout
            .as_mut()
            .unwrap()
            .take(4096)
            .read_to_end(&mut trailing)
            .unwrap();
        assert!(
            trailing.is_empty(),
            "failure emitted extra paint/lifecycle records"
        );
    }
}
