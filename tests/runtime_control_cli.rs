#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Fixture {
    root: PathBuf,
    owned: bool,
}

struct RunningCli(Child);

impl Drop for RunningCli {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.owned {
            if let Err(error) = fs::remove_dir_all(&self.root) {
                eprintln!(
                    "runtime-control fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

fn current_protocol() -> u64 {
    let schema: Value =
        serde_json::from_str(include_str!("../docs/next/api/kitsune-api.schema.json")).unwrap();
    schema["protocol"].as_u64().unwrap()
}

impl Fixture {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        // Register cleanup before creating anything; never delete a colliding path.
        let mut fixture = Self {
            root: std::env::temp_dir().join(format!("rc{}", &id[..12])),
            owned: false,
        };
        fs::create_dir(&fixture.root).unwrap();
        fixture.owned = true;
        fixture
    }

    fn selected_socket(&self) -> PathBuf {
        self.root
            .join("c")
            .join(if cfg!(debug_assertions) {
                "kitsune-dev"
            } else {
                "kitsune"
            })
            .join("sessions/s/kitsune.sock")
    }

    fn listen(&self, path: &Path) -> UnixListener {
        assert!(
            path.as_os_str().as_bytes().len() < 104,
            "use a shorter disk-backed TMPDIR for Unix socket fixtures: {path:?}"
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        for (name, _) in std::env::vars_os() {
            if name.as_bytes().starts_with(b"KITSUNE_") || name.as_bytes().starts_with(b"XDG_") {
                command.env_remove(name);
            }
        }
        command
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_RUNTIME_DIR", &self.root)
            .env("KITSUNE_CONFIG_PATH", self.root.join("config.toml"))
            .env("KITSUNE_SESSION", "inherited")
            .env("KITSUNE_SOCKET_PATH", self.root.join("inherited.sock"))
            .env(
                "KITSUNE_CLIENT_SOCKET_PATH",
                self.root.join("inherited-client.sock"),
            )
            .stdin(Stdio::null())
            // Files avoid pipe-buffer deadlocks, including for completion output.
            .stdout(fs::File::create(self.root.join("stdout")).unwrap())
            .stderr(fs::File::create(self.root.join("stderr")).unwrap());
        command
    }

    fn run(
        &self,
        args: &[&str],
        listener: Option<&UnixListener>,
        protocol: u64,
        operation_response: Value,
    ) -> (Output, Vec<Value>) {
        let mut child = RunningCli(self.command(args).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requests = Vec::new();
        // Pump fake peers here instead of spawning listener threads that could
        // outlive a failed assertion. Both accept and peer I/O are bounded.
        let status = loop {
            assert!(Instant::now() < deadline, "CLI watchdog expired: {args:?}");
            let exited = child.0.try_wait().unwrap();
            if let Some(listener) = listener {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_millis(500)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_millis(500)))
                            .unwrap();
                        let mut line = String::new();
                        BufReader::new((&stream).take(64 * 1024))
                            .read_line(&mut line)
                            .unwrap();
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let response = if request["method"] == "ping" {
                            json!({"id": request["id"], "result": {
                                "type": "pong", "version": "different-release-same-protocol",
                                "protocol": protocol
                            }})
                        } else {
                            operation_response.clone()
                        };
                        writeln!(stream, "{response}").unwrap();
                        stream.flush().unwrap();
                        requests.push(request);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("fake API accept failed: {error}"),
                }
            }
            if let Some(status) = exited {
                break status;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        (
            Output {
                status,
                stdout: fs::read(self.root.join("stdout")).unwrap(),
                stderr: fs::read(self.root.join("stderr")).unwrap(),
            },
            requests,
        )
    }
}

fn assert_no_contact(listener: &UnixListener) {
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn runtime_control_cli_describe_routes_explicit_session_over_inherited_overrides() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    let response = json!({"id": "cli:api:describe", "result": {
        "type": "runtime_description", "runtime": {
            "runtime_control": {"version": 1}, "incarnation": "opaque-token", "session": "s",
            "version": "different-release-same-protocol", "protocol": current_protocol(),
            "focused_workspace_id": null, "workspaces": []
        }
    }});
    let (output, requests) = fixture.run(
        &["--session", "s", "api", "describe"],
        Some(&selected),
        current_protocol(),
        response.clone(),
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        response
    );
    assert_eq!(
        requests,
        vec![
            json!({"id": "api-client:status", "method": "ping", "params": {}}),
            json!({"id": "cli:api:describe", "method": "runtime.describe", "params": {}}),
        ]
    );
    assert_no_contact(&inherited);
    assert_no_contact(&inherited_client);
}

#[test]
fn runtime_control_cli_focus_forwards_exact_id_and_fence_and_preserves_error_envelope() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    for workspace_id in ["w42", "001", "named workspace", "focused", " w1 "] {
        for reject in [false, true] {
            let response = if reject {
                json!({"id": "cli:api:focus-workspace", "error": {
                    "code": "runtime_incarnation_mismatch", "message": "stale runtime"
                }})
            } else {
                json!({"id": "cli:api:focus-workspace", "result": {
                    "type": "runtime_workspace_focused", "incarnation": "opaque-token",
                    "workspace_id": workspace_id
                }})
            };
            let (output, requests) = fixture.run(
                &[
                    "--session",
                    "s",
                    "api",
                    "focus-workspace",
                    workspace_id,
                    "--expected-incarnation",
                    "opaque-token",
                ],
                Some(&selected),
                current_protocol(),
                response.clone(),
            );
            assert_eq!(
                output.status.code(),
                Some(if reject { 1 } else { 0 }),
                "{output:?}"
            );
            let (envelope, empty) = if reject {
                (&output.stderr, &output.stdout)
            } else {
                (&output.stdout, &output.stderr)
            };
            assert!(empty.is_empty(), "{output:?}");
            assert_eq!(serde_json::from_slice::<Value>(envelope).unwrap(), response);
            assert_eq!(
                requests.len(),
                2,
                "unexpected retry/discovery: {requests:?}"
            );
            assert_eq!(requests[0]["method"], "ping");
            assert_eq!(
                requests[1],
                json!({
                    "id": "cli:api:focus-workspace", "method": "runtime.focus_workspace",
                    "params": {"workspace_id": workspace_id, "expected_incarnation": "opaque-token"}
                })
            );
        }
    }
}

#[test]
fn runtime_control_cli_invalid_arguments_exit_two_before_config_or_socket_access() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    fs::write(fixture.root.join("config.toml"), "[malformed TOML").unwrap();
    for tail in [
        vec!["describe", "--json"],
        vec!["describe", "extra"],
        vec!["focus-workspace"],
        vec!["focus-workspace", "w1"],
        vec!["focus-workspace", "w1", "--expected-incarnation"],
        vec!["focus-workspace", "w1", "--expected-incarnation", ""],
        vec!["focus-workspace", "w1", "--expected-incarnation="],
        vec!["focus-workspace", "", "--expected-incarnation", "token"],
        vec![
            "focus-workspace",
            "w1",
            "w2",
            "--expected-incarnation",
            "token",
        ],
        vec!["focus-workspace", "w1", "--unknown", "token"],
        vec![
            "focus-workspace",
            "w1",
            "--expected-incarnation",
            "a",
            "--expected-incarnation",
            "b",
        ],
        vec![
            "focus-workspace",
            "w1",
            "--expected-incarnation",
            "token",
            "--json",
        ],
    ] {
        let mut args = vec!["--session", "s", "api"];
        args.extend(tail);
        let (output, requests) =
            fixture.run(&args, Some(&selected), current_protocol(), Value::Null);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(requests.is_empty(), "{args:?} contacted API: {requests:?}");
        assert_no_contact(&inherited);
    }
    assert_eq!(
        fs::read_to_string(fixture.root.join("config.toml")).unwrap(),
        "[malformed TOML"
    );
    for directory in ["state", "cache", "data"] {
        assert!(!fixture.root.join(directory).exists());
    }
}

#[test]
fn runtime_control_cli_protocol_mismatch_blocks_both_operations_with_correct_response_id() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    for (tail, id) in [
        (vec!["describe"], "cli:api:describe"),
        (
            vec!["focus-workspace", "w1", "--expected-incarnation", "opaque"],
            "cli:api:focus-workspace",
        ),
    ] {
        for protocol in [current_protocol() - 1, current_protocol() + 1] {
            let mut args = vec!["--session", "s", "api"];
            args.extend_from_slice(&tail);
            let (output, requests) = fixture.run(&args, Some(&selected), protocol, Value::Null);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["id"], id);
            assert_eq!(error["error"]["code"], "protocol_mismatch");
            assert_eq!(
                requests.len(),
                1,
                "operational request after mismatch: {requests:?}"
            );
            assert_eq!(requests[0]["method"], "ping");
        }
    }
}

#[test]
fn runtime_control_cli_missing_server_never_autostarts() {
    let fixture = Fixture::new();
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    for tail in [
        vec!["describe"],
        vec!["focus-workspace", "w1", "--expected-incarnation", "opaque"],
    ] {
        let mut args = vec!["--session", "s", "api"];
        args.extend(tail);
        let (output, requests) = fixture.run(&args, None, current_protocol(), Value::Null);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert!(requests.is_empty());
        assert!(
            !fixture.root.join("c").exists(),
            "missing-server route created session state"
        );
        assert_no_contact(&inherited);
    }
}

#[test]
fn runtime_control_cli_help_and_completions_expose_fenced_api_routes_without_socket_access() {
    let fixture = Fixture::new();
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    for args in [
        vec!["api", "--help"],
        vec!["api", "focus-workspace", "--help"],
        vec!["completion", "bash"],
        vec!["completion", "elvish"],
        vec!["completion", "fish"],
        vec!["completion", "powershell"],
        vec!["completion", "zsh"],
    ] {
        let (output, _) = fixture.run(&args, None, current_protocol(), Value::Null);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("focus-workspace"), "{args:?}: {text}");
        if args != ["api", "--help"] {
            assert!(text.contains("expected-incarnation"), "{args:?}: {text}");
        }
        if args != ["api", "focus-workspace", "--help"] {
            assert!(text.contains("describe"), "{args:?}: {text}");
        }
        assert_no_contact(&inherited);
    }
}
