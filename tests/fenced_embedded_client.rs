#![cfg(unix)]

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);
const PROTOCOL: u32 = 18;

fn assert_socket_path_fits(path: &Path) {
    // Reserve the trailing NUL; macOS and other BSD-style Unix paths use 104.
    let sun_len = if cfg!(target_os = "linux") { 108 } else { 104 };
    let length = path.as_os_str().as_bytes().len();
    assert!(
        length < sun_len,
        "fixture socket path is {length} bytes, must be shorter than SUN_LEN={sun_len}: {}; use a shorter disk-backed TMPDIR within the test run",
        path.display()
    );
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let fixture = Self(std::env::temp_dir().join(format!("fc{}", &id[..8])));
        fs::create_dir(&fixture.0).unwrap();
        fixture
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("c"))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CACHE_HOME", self.0.join("cache"))
            .env("XDG_RUNTIME_DIR", &self.0)
            .env("KITSUNE_CONFIG_PATH", self.0.join("config.toml"))
            .env("KITSUNE_SOCKET_PATH", self.0.join("api.sock"))
            .env("KITSUNE_CLIENT_SOCKET_PATH", self.0.join("client.sock"))
            .env("KITSUNE_RENDER_ENCODING", "terminal-ansi")
            .env("KITSUNE_REMOTE_KEYBINDINGS", "local")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn api_derived_client_socket_path(&self) -> PathBuf {
        // KITSUNE_SOCKET_PATH=api.sock takes precedence over the legacy
        // KITSUNE_CLIENT_SOCKET_PATH override when no explicit session is set.
        let path = self.0.join("api-client.sock");
        assert_socket_path_fits(&path);
        path
    }

    fn listener(&self, named: bool) -> UnixListener {
        let path = if named {
            self.0
                .join("c")
                .join(if cfg!(debug_assertions) {
                    "kitsune-dev"
                } else {
                    "kitsune"
                })
                .join("sessions/s/kitsune-client.sock")
        } else {
            self.api_derived_client_socket_path()
        };
        assert_socket_path_fits(&path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!(
                "fenced-client fixture cleanup failed at {:?}: {error}",
                self.0
            );
        }
    }
}

struct ChildGuard(Option<Child>, Instant);

impl ChildGuard {
    fn spawn(command: &mut Command) -> Self {
        Self(Some(command.spawn().unwrap()), Instant::now() + TIMEOUT)
    }

    fn accept(&mut self, listener: &UnixListener) -> UnixStream {
        loop {
            match listener.accept() {
                Ok((peer, _)) => {
                    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
                    peer.set_write_timeout(Some(TIMEOUT)).unwrap();
                    return peer;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("fake listener failed: {error}"),
            }
            assert!(
                self.0.as_mut().unwrap().try_wait().unwrap().is_none(),
                "client exited before handshake"
            );
            assert!(Instant::now() < self.1, "client never connected");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn output(mut self) -> Output {
        loop {
            if self.0.as_mut().unwrap().try_wait().unwrap().is_some() {
                return self.0.take().unwrap().wait_with_output().unwrap();
            }
            if Instant::now() >= self.1 {
                self.0.as_mut().unwrap().kill().unwrap();
                let output = self.0.take().unwrap().wait_with_output().unwrap();
                panic!("client exceeded watchdog: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// Enum discriminants are u32 values in bincode's standard (varint) encoding;
// only the outer frame length is fixed-width little-endian.
#[derive(Debug, serde::Deserialize)]
struct EmbeddedHello {
    tag: u32,
    version: u32,
    cols: u16,
    rows: u16,
    cell_width_px: u32,
    cell_height_px: u32,
    encoding: u32,
    expected_incarnation: String,
}

fn read_hello(peer: &mut UnixStream) -> EmbeddedHello {
    let mut length = [0; 4];
    peer.read_exact(&mut length).unwrap();
    let length = u32::from_le_bytes(length) as usize;
    assert!(length <= 1024, "unexpected handshake length {length}");
    let mut payload = vec![0; length];
    peer.read_exact(&mut payload).unwrap();
    let (hello, consumed) =
        bincode::serde::decode_from_slice(&payload, bincode::config::standard()).unwrap();
    assert_eq!(
        consumed,
        payload.len(),
        "unexpected fields after guarded Hello"
    );
    hello
}

fn reject(peer: &mut UnixStream, version: u32, error: &str) {
    // WireServerMessage::Welcome is tag 0, version, encoding, optional error.
    let payload = bincode::serde::encode_to_vec(
        (0_u32, version, 1_u32, Some(error.to_string())),
        bincode::config::standard(),
    )
    .unwrap();
    peer.write_all(&(payload.len() as u32).to_le_bytes())
        .unwrap();
    peer.write_all(&payload).unwrap();
}

fn assert_no_connection(listener: &UnixListener) {
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

fn assert_no_terminal_setup(output: &Output) {
    assert!(!output.status.success(), "{output:?}");
    assert!(
        !output
            .stdout
            .windows(b"\x1b[?1049h".len())
            .any(|bytes| bytes == b"\x1b[?1049h"),
        "entered alternate screen: {output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("failed to set up terminal"),
        "{output:?}"
    );
}

#[test]
fn fenced_cli_sends_only_tag_10_and_never_retries_rejected_or_old_servers() {
    for (version, error, named, before_embedded, token) in [
        (
            PROTOCOL,
            Some("owner mismatch"),
            false,
            false,
            " owner ' ; $HOME ",
        ),
        (
            PROTOCOL - 1,
            Some("protocol mismatch"),
            false,
            true,
            "owner",
        ),
        (PROTOCOL, None, false, false, "--session=opaque"),
        (
            PROTOCOL,
            Some("owner mismatch"),
            true,
            true,
            "--session=not-routing",
        ),
        (PROTOCOL, Some("owner mismatch"), true, false, "owner"),
    ] {
        let fixture = Fixture::new();
        let listener = fixture.listener(named);
        let api = UnixListener::bind(fixture.0.join("api.sock")).unwrap();
        api.set_nonblocking(true).unwrap();
        let fence = format!("--expected-incarnation={token}");
        let mut args = Vec::new();
        if named && before_embedded {
            args.extend(["--session", "s"]);
        }
        args.push("client");
        if before_embedded && !token.starts_with('-') {
            args.extend(["--expected-incarnation", token, "--embedded"]);
        } else if before_embedded {
            args.extend([fence.as_str(), "--embedded"]);
        } else {
            args.extend(["--embedded", fence.as_str()]);
        }
        if named && !before_embedded {
            args.extend(["--session", "s"]);
        }
        let mut child = ChildGuard::spawn(&mut fixture.command(&args));
        let mut peer = child.accept(&listener);
        let hello = read_hello(&mut peer);
        assert_eq!(hello.tag, 10);
        assert_eq!(hello.version, PROTOCOL);
        assert_eq!(hello.encoding, 1);
        assert!(hello.cols > 0 && hello.rows > 0);
        assert!(hello.cell_width_px > 0 && hello.cell_height_px > 0);
        assert_eq!(hello.expected_incarnation, token);
        if let Some(error) = error {
            reject(&mut peer, version, error);
            let output = child.output();
            assert_no_terminal_setup(&output);
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(error),
                "{output:?}"
            );
            let mut extra = [0; 1];
            assert_eq!(peer.read(&mut extra).unwrap(), 0, "sent a second handshake");
        } else {
            // An old development server may close on the unknown variant.
            drop(peer);
            let output = child.output();
            assert_no_terminal_setup(&output);
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("server closed connection"),
                "{output:?}"
            );
        }
        assert_no_connection(&listener);
        assert_no_connection(&api);
    }
}

#[test]
fn malformed_fences_fail_before_config_or_canary_socket_access() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("config.toml"), "[malformed TOML").unwrap();
    let listener = fixture.listener(false);
    let api = UnixListener::bind(fixture.0.join("api.sock")).unwrap();
    api.set_nonblocking(true).unwrap();
    let oversized = format!("--expected-incarnation={}", "x".repeat(257));
    for args in [
        vec!["client", "--expected-incarnation=owner"],
        vec!["client", "--embedded", "--expected-incarnation"],
        vec!["client", "--embedded", "--expected-incarnation="],
        vec!["client", "--embedded", "--expected-incarnation", ""],
        vec!["client", "--embedded", "--expected-incarnation=a\nb"],
        vec!["client", "--embedded", oversized.as_str()],
        vec![
            "client",
            "--embedded",
            "--expected-incarnation=a",
            "--expected-incarnation",
            "b",
        ],
        vec![
            "client",
            "--embedded",
            "--embedded",
            "--expected-incarnation=a",
        ],
        vec![
            "client",
            "--embedded",
            "--expected-incarnation",
            "--session=stolen",
            "owner",
        ],
        vec![
            "--session",
            "s",
            "client",
            "--embedded",
            "--expected-incarnation",
            "--session=stolen",
            "owner",
        ],
    ] {
        let output = ChildGuard::spawn(&mut fixture.command(&args)).output();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("usage:"),
            "{output:?}"
        );
        assert_no_connection(&listener);
        assert_no_connection(&api);
    }
    assert_eq!(
        fs::read_to_string(fixture.0.join("config.toml")).unwrap(),
        "[malformed TOML"
    );
    assert!(!fixture.0.join("state").exists());
    assert!(!fixture.0.join("home").exists());
}

#[test]
fn fenced_missing_server_does_not_fallback_or_autostart() {
    let fixture = Fixture::new();
    let api = UnixListener::bind(fixture.0.join("api.sock")).unwrap();
    api.set_nonblocking(true).unwrap();
    let output = ChildGuard::spawn(&mut fixture.command(&[
        "client",
        "--expected-incarnation",
        "owner",
        "--embedded",
    ]))
    .output();
    assert_no_terminal_setup(&output);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("failed to connect to server"),
        "{output:?}"
    );
    assert!(!fixture.api_derived_client_socket_path().exists());
    assert_no_connection(&api);
}

#[test]
fn fenced_client_preserves_captured_parent_and_socket_alias_guards() {
    let fixture = Fixture::new();
    let listener = fixture.listener(false);
    let mut command = fixture.command(&["client", "--embedded", "--expected-incarnation=owner"]);
    let output = ChildGuard::spawn(command.env("KITSUNE_ENV", "1")).output();
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("into itself"),
        "{output:?}"
    );
    assert_no_connection(&listener);

    let output = ChildGuard::spawn(
        fixture
            .command(&[
                "--session",
                "p",
                "client",
                "--embedded",
                "--expected-incarnation=owner",
            ])
            .env_remove("KITSUNE_SOCKET_PATH")
            .env_remove("KITSUNE_CLIENT_SOCKET_PATH")
            .env("KITSUNE_SESSION", "p")
            .env("KITSUNE_ENV", "1"),
    )
    .output();
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("into itself"),
        "{output:?}"
    );

    let alias = fixture
        .0
        .join("c")
        .join(if cfg!(debug_assertions) {
            "kitsune-dev"
        } else {
            "kitsune"
        })
        .join("sessions/a/kitsune-client.sock");
    assert_socket_path_fits(&alias);
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(fixture.api_derived_client_socket_path(), alias).unwrap();
    let output = ChildGuard::spawn(
        fixture
            .command(&[
                "--session",
                "a",
                "client",
                "--embedded",
                "--expected-incarnation=owner",
            ])
            .env("KITSUNE_ENV", "1"),
    )
    .output();
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("into itself"),
        "{output:?}"
    );
    assert_no_connection(&listener);
}
