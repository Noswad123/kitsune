#![cfg(unix)]

use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Fixture(PathBuf);

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Fixture {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("ec{}", &id[..8]));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        command
            .args(args)
            .env("HOME", self.0.join("home"))
            .env("KITSUNE_SOCKET_PATH", self.0.join("p.sock"))
            .env("KITSUNE_CLIENT_SOCKET_PATH", self.0.join("p-client.sock"))
            .env("KITSUNE_CONFIG_PATH", self.0.join("config.toml"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_RUNTIME_DIR", &self.0)
            .env_remove("KITSUNE_ENV")
            .env_remove("KITSUNE_SESSION")
            .env_remove("KITSUNE_REMOTE_KEYBINDINGS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, command: &mut Command) -> Output {
        // These failure/help paths must never enter a TUI or spawn a server.
        let mut child = ChildGuard(Some(command.spawn().unwrap()));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if child.0.as_mut().unwrap().try_wait().unwrap().is_some() {
                return child.0.take().unwrap().wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = child.0.as_mut().unwrap().kill();
                let output = child.0.take().unwrap().wait_with_output().unwrap();
                panic!("client did not exit before deadline: {output:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!(
                "embedded-client fixture cleanup failed at {:?}: {error}",
                self.0
            );
        }
    }
}

#[test]
fn embedded_client_requires_existing_server_without_autostart() {
    let fixture = Fixture::new();
    let output = fixture.run(&mut fixture.command(&["client", "--embedded"]));
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to connect to server"));
    assert!(!fixture.0.join("p.sock").exists());
    assert!(!fixture.0.join("p-client.sock").exists());
}

#[test]
fn embedded_client_validates_arguments_before_config_or_socket_access() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("config.toml"), "[malformed TOML").unwrap();
    let listener = UnixListener::bind(fixture.0.join("p-client.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    for args in [
        vec!["client", "--embedded", "--no-session"],
        vec!["client", "--embedded", "--embedded"],
        vec!["client", "--unknown"],
    ] {
        let output = fixture.run(&mut fixture.command(&args));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    let output = fixture.run(&mut fixture.command(&["client", "--help"]));
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("--embedded"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("--expected-incarnation"));
    assert_eq!(
        fs::read_to_string(fixture.0.join("config.toml")).unwrap(),
        "[malformed TOML"
    );
    assert!(!fixture.0.join("config").exists());
    assert!(!fixture.0.join("state").exists());
}

#[test]
fn embedded_client_rejects_parent_but_can_explicitly_target_another_session() {
    let fixture = Fixture::new();
    let output = fixture.run(
        fixture
            .command(&["client", "--embedded"])
            .env("KITSUNE_ENV", "1"),
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("into itself"));

    let output = fixture.run(fixture.command(&["client"]).env("KITSUNE_ENV", "1"));
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("nested kitsune is disabled"));

    let output = fixture.run(
        fixture
            .command(&["--session", "other", "client", "--embedded"])
            .env("KITSUNE_ENV", "1"),
    );
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("failed to connect to server"), "{error}");
    assert!(!error.contains("into itself"));
    assert!(!error.contains("nested kitsune is disabled"));
}

#[test]
fn embedded_client_rejects_named_parent_and_canonical_socket_alias() {
    let fixture = Fixture::new();
    let output = fixture.run(
        fixture
            .command(&["--session", "parent", "client", "--embedded"])
            .env_remove("KITSUNE_SOCKET_PATH")
            .env_remove("KITSUNE_CLIENT_SOCKET_PATH")
            .env("KITSUNE_SESSION", "parent")
            .env("KITSUNE_ENV", "1"),
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("into itself"));

    let runtime_dir = if cfg!(debug_assertions) {
        "kitsune-dev"
    } else {
        "kitsune"
    };
    let alias = fixture
        .0
        .join("config")
        .join(runtime_dir)
        .join("sessions/alias/kitsune-client.sock");
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    let parent = fixture.0.join("p-client.sock");
    // Only canonical path resolution is exercised; no listener/server is needed.
    fs::write(&parent, "not a server").unwrap();
    std::os::unix::fs::symlink(&parent, &alias).unwrap();
    let output = fixture.run(
        fixture
            .command(&["--session", "alias", "client", "--embedded"])
            .env("KITSUNE_ENV", "1"),
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("into itself"));
}
