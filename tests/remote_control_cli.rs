#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

// No executable lookup can reach real ssh: PATH contains only our owned fake.
// Absolute helper paths are trusted OS tools, never a shell evaluation of argv.
const FAKE_SSH: &str = r#"#!/bin/sh
printf 'call\n' >> "$TEST_CALLS"
printf '%s\000' "$@" > "$TEST_ARGV"
/usr/bin/env > "$TEST_ENV"
if IFS= read -r line; then
    printf 'unexpected stdin\n' >&2
    exit 99
fi
printf 'eof\n' > "$TEST_STDIN"
/bin/cat "$TEST_STDOUT"
/bin/cat "$TEST_STDERR" >&2
exit "$TEST_EXIT"
"#;

struct Fixture {
    root: PathBuf,
    owned: bool,
    api_canary: Option<UnixListener>,
    client_canary: Option<UnixListener>,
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
        self.api_canary.take();
        self.client_canary.take();
        if self.owned {
            if let Err(error) = fs::remove_dir_all(&self.root) {
                eprintln!(
                    "remote-control fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

impl Fixture {
    fn new() -> Self {
        // The validation runner supplies a short, disk-backed TMPDIR. Register
        // ownership before further setup so assertion failures also clean up.
        let mut fixture = Self {
            root: std::env::temp_dir().join(format!(
                "rs{}",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            )),
            owned: false,
            api_canary: None,
            client_canary: None,
        };
        fs::create_dir(&fixture.root).unwrap();
        fixture.owned = true;
        fs::create_dir(fixture.root.join("bin")).unwrap();
        fs::write(fixture.root.join("bin/ssh"), FAKE_SSH).unwrap();
        fs::set_permissions(
            fixture.root.join("bin/ssh"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        for name in ["api", "client"] {
            let listener = UnixListener::bind(fixture.root.join(name)).expect(
                "use a shorter disk-backed TMPDIR if Unix socket fixture paths exceed OS limits",
            );
            listener.set_nonblocking(true).unwrap();
            if name == "api" {
                fixture.api_canary = Some(listener);
            } else {
                fixture.client_canary = Some(listener);
            }
        }
        fs::write(fixture.root.join("config.toml"), "[malformed TOML").unwrap();
        fixture
    }

    fn run(&self, args: &[&str], stdout: &[u8], stderr: &[u8], exit: i32) -> Output {
        fs::write(self.root.join("remote-out"), stdout).unwrap();
        fs::write(self.root.join("remote-err"), stderr).unwrap();
        fs::write(self.root.join("calls"), "").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        command
            .env_clear()
            .args(args)
            .current_dir(&self.root)
            .env("PATH", self.root.join("bin"))
            .env("HOME", &self.root)
            .env("TMPDIR", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_RUNTIME_DIR", &self.root)
            .env("KITSUNE_CONFIG_PATH", self.root.join("config.toml"))
            .env("KITSUNE_SESSION", "hostile inherited session")
            .env("KITSUNE_SOCKET_PATH", self.root.join("api"))
            .env("KITSUNE_CLIENT_SOCKET_PATH", self.root.join("client"))
            .env("KITSUNE_PANE_ID", "hostile-pane")
            .env("KITSUNE_ENV", "1")
            .env("KITSUNE_REATTACH_COMMAND", "must-not-run")
            .env("KITSUNE_REMOTE_KEYBINDINGS", "hostile")
            .env("KITSUNE_FUTURE_TEST_CANARY", "must-not-leak")
            .env("SSH_AUTH_SOCK", self.root.join("agent"))
            .env("TEST_CALLS", self.root.join("calls"))
            .env("TEST_ARGV", self.root.join("argv"))
            .env("TEST_ENV", self.root.join("env"))
            .env("TEST_STDIN", self.root.join("stdin"))
            .env("TEST_STDOUT", self.root.join("remote-out"))
            .env("TEST_STDERR", self.root.join("remote-err"))
            .env("TEST_EXIT", exit.to_string())
            .stdin(Stdio::null())
            // File capture avoids pipe deadlocks and unjoined reader threads.
            .stdout(fs::File::create(self.root.join("out")).unwrap())
            .stderr(fs::File::create(self.root.join("err")).unwrap());
        let mut child = RunningCli(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "CLI watchdog expired: {args:?}");
            std::thread::sleep(Duration::from_millis(5));
        };
        for canary in [&self.api_canary, &self.client_canary] {
            assert_eq!(
                canary.as_ref().unwrap().accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock,
                "remote command contacted a local socket"
            );
        }
        Output {
            status,
            stdout: fs::read(self.root.join("out")).unwrap(),
            stderr: fs::read(self.root.join("err")).unwrap(),
        }
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.root.join("calls"))
            .unwrap()
            .lines()
            .count()
    }

    fn argv(&self) -> Vec<String> {
        let bytes = fs::read(self.root.join("argv")).unwrap();
        assert_eq!(bytes.last(), Some(&0));
        bytes[..bytes.len() - 1]
            .split(|byte| *byte == 0)
            .map(|arg| String::from_utf8(arg.to_vec()).unwrap())
            .collect()
    }
}

fn description() -> Value {
    json!({"id": "cli:api:describe", "result": {
        "type": "runtime_description", "runtime": {
            "runtime_control": {"version": 1}, "session": "selected",
            "incarnation": "opaque-runtime", "version": "another-build",
            "protocol": 987654, "focused_workspace_id": " w'1;$HOME ",
            "workspaces": [{"workspace_id": " w'1;$HOME ", "label": "Remote workspace",
                "tokens": {"project": "sample"}}]
        }
    }})
}

fn assert_envelope(output: &Output, response: &Value, exit: i32) {
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    let (bytes, empty) = if exit == 0 {
        (&output.stdout, &output.stderr)
    } else {
        (&output.stderr, &output.stdout)
    };
    assert!(empty.is_empty(), "{output:?}");
    assert_eq!(serde_json::from_slice::<Value>(bytes).unwrap(), *response);
}

// Fixed protocol expectations, intentionally independent of production builders.
const REMOTE_PREFIX: &str = concat!(
    "'exec' 'env' '-u' 'KITSUNE_SOCKET_PATH' '-u' 'KITSUNE_CLIENT_SOCKET_PATH' ",
    "'-u' 'KITSUNE_SESSION' '-u' 'KITSUNE_PANE_ID' '-u' 'KITSUNE_TAB_ID' ",
    "'-u' 'KITSUNE_WORKSPACE_ID' '-u' 'KITSUNE_BIN_PATH' '-u' 'KITSUNE_ENV' ",
    "'-u' 'KITSUNE_CONFIG_PATH' '-u' 'KITSUNE_REATTACH_COMMAND' ",
    "'-u' 'KITSUNE_REMOTE_KEYBINDINGS' '-u' 'KITSUNE_INTEGRATION_SOURCE' ",
    "'-u' 'KITSUNE_INTEGRATION_REPORT_COMMAND' '-u' 'KITSUNE_AGENT_MANAGEMENT' ",
    "'-u' 'KITSUNE_INTEGRATION_ID' '-u' 'KITSUNE_STARTUP_CWD' ",
    "'-u' 'KITSUNE_RENDER_ENCODING' '--' ",
);

fn expected_argv(remote_command: String) -> Vec<String> {
    let mut argv = vec!["-T".to_owned()];
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "CheckHostIP=no",
        "UpdateHostKeys=no",
        "ConnectTimeout=5",
        "ConnectionAttempts=1",
        "ControlMaster=no",
        "ControlPath=none",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "PermitLocalCommand=no",
    ] {
        argv.extend(["-o".to_owned(), option.to_owned()]);
    }
    argv.extend(["--".to_owned(), "user@fake-host".to_owned(), remote_command]);
    argv
}

#[test]
fn describe_accepts_contract_one_without_outer_build_or_protocol_equality() {
    let fixture = Fixture::new();
    let response = description();
    let output = fixture.run(
        &[
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
        ],
        response.to_string().as_bytes(),
        b"",
        0,
    );
    assert_envelope(&output, &response, 0);
    assert_eq!(fixture.calls(), 1);
    assert_eq!(fs::read(fixture.root.join("stdin")).unwrap(), b"eof\n");
    let environment = fs::read_to_string(fixture.root.join("env")).unwrap();
    assert!(!environment.lines().any(|line| line.starts_with("KITSUNE_")));
    assert!(environment
        .lines()
        .any(|line| line == format!("SSH_AUTH_SOCK={}", fixture.root.join("agent").display())));
    let argv = fixture.argv();
    let remote = argv.last().unwrap();
    // Keep the SSH policy, cleared environment and operation arguments fixed,
    // without duplicating the resolver implementation as a string snapshot.
    assert!(remote.starts_with(&format!("{REMOTE_PREFIX}'/bin/sh' '-c' '")));
    assert!(remote.ends_with("'kitsune-resolver' '--session=selected' 'api' 'describe'"));
    assert_eq!(argv, expected_argv(remote.clone()));
}

#[test]
fn focus_preserves_opaque_ids_fences_and_structured_api_rejections_without_retry() {
    let fixture = Fixture::new();
    let workspace = " w'1;$HOME ";
    let fence = "runtime ' token;$HOME";
    for reject in [false, true] {
        let response = if reject {
            json!({"id": "cli:api:focus-workspace", "error": {
                "code": "runtime_incarnation_mismatch", "message": "stale\n\u{1b}[31m"
            }})
        } else {
            json!({"id": "cli:api:focus-workspace", "result": {
                "type": "runtime_workspace_focused", "incarnation": fence,
                "workspace_id": workspace
            }})
        };
        let encoded = response.to_string();
        let output = fixture.run(
            &[
                "remote",
                "focus-workspace",
                "user@fake-host",
                workspace,
                "--session",
                "selected",
                "--expected-incarnation",
                fence,
                "--binary",
                "/opt/Kitsune's bin/kitsune",
            ],
            if reject { b"" } else { encoded.as_bytes() },
            if reject { encoded.as_bytes() } else { b"" },
            i32::from(reject),
        );
        assert_envelope(&output, &response, i32::from(reject));
        assert_eq!(fixture.calls(), 1);
        assert_eq!(
            fixture.argv(),
            expected_argv(format!(
                r#"{REMOTE_PREFIX}'/opt/Kitsune'\''s bin/kitsune' '--session=selected' 'api' 'focus-workspace' '--expected-incarnation=runtime '\'' token;$HOME' '--' ' w'\''1;$HOME '"#
            ))
        );
        assert!(!output.stderr.contains(&0x1b));
    }
}

#[test]
fn parser_rejects_invalid_or_inherited_selection_before_any_child_or_local_access() {
    let fixture = Fixture::new();
    for args in [
        vec!["remote"],
        vec![
            "remote",
            "attach",
            "user@fake-host",
            "--session",
            "selected",
        ],
        vec!["remote", "describe", "user@fake-host"],
        vec!["remote", "describe", "user@fake-host", "--session"],
        vec!["remote", "describe", "user@fake-host", "--session", ""],
        vec!["remote", "describe", "", "--session", "selected"],
        vec!["remote", "describe", "--session", "selected"],
        vec!["remote", "describe", "--session", "selected", "--binary"],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--session",
            "selected",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session=selected",
            "--binary=kitsune",
            "--binary=other",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session=selected",
            "--session=other",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--json",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--unknown",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "extra",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--binary",
            "",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--binary=-bad",
        ],
        vec![
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
            "--binary",
            "bad\nprogram",
        ],
        vec![
            "remote",
            "focus-workspace",
            "user@fake-host",
            "w1",
            "--session",
            "selected",
        ],
        vec![
            "remote",
            "focus-workspace",
            "user@fake-host",
            "",
            "--session",
            "selected",
            "--expected-incarnation",
            "token",
        ],
        vec![
            "remote",
            "focus-workspace",
            "user@fake-host",
            "w1",
            "--session",
            "selected",
            "--expected-incarnation=",
        ],
        vec![
            "remote",
            "focus-workspace",
            "user@fake-host",
            "w1",
            "--session",
            "selected",
            "--expected-incarnation",
            "token",
            "--expected-incarnation",
            "other",
        ],
    ] {
        let output = fixture.run(&args, b"", b"", 0);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert_eq!(fixture.calls(), 0, "{args:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("TOML"));
    }
}

#[test]
fn describe_preserves_api_errors_but_rejects_malformed_mixed_or_wrong_contract_envelopes() {
    let fixture = Fixture::new();
    let args = [
        "remote",
        "describe",
        "user@fake-host",
        "--session",
        "selected",
    ];
    let rejection = json!({"id": "cli:api:describe", "error": {
        "code": "session_unavailable", "message": "no runtime\n\u{1b}[31m"
    }});
    let output = fixture.run(&args, b"", rejection.to_string().as_bytes(), 1);
    assert_envelope(&output, &rejection, 1);
    assert_eq!(fixture.calls(), 1);
    assert!(!output.stderr.contains(&0x1b));

    let mut cases = vec![
        (b"not JSON".to_vec(), vec![], 0),
        (b"{}\n{}".to_vec(), vec![], 0),
        (
            b"{\"id\":\"cli:api:describe\",\"id\":\"cli:api:describe\",\"result\":{}}".to_vec(),
            vec![],
            0,
        ),
        (
            description().to_string().into_bytes(),
            b"warning".to_vec(),
            0,
        ),
        (vec![], description().to_string().into_bytes(), 1),
        (rejection.to_string().into_bytes(), vec![], 0),
        (vec![], rejection.to_string().into_bytes(), 0),
    ];
    for (pointer, replacement) in [
        ("/id", json!("cli:api:focus-workspace")),
        ("/result/type", json!("pong")),
        ("/result/runtime/session", json!("inherited")),
        ("/result/runtime/runtime_control/version", json!(2)),
        ("/result/runtime/incarnation", json!("")),
        ("/result/runtime/focused_workspace_id", json!("absent")),
    ] {
        let mut response = description();
        *response.pointer_mut(pointer).unwrap() = replacement;
        cases.push((response.to_string().into_bytes(), vec![], 0));
    }
    let mut both = description();
    both["error"] = rejection["error"].clone();
    cases.push((both.to_string().into_bytes(), vec![], 0));
    for (stdout, stderr, exit) in cases {
        let output = fixture.run(&args, &stdout, &stderr, exit);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["id"], "cli:remote:describe");
        assert!(error["error"]["code"]
            .as_str()
            .unwrap()
            .starts_with("remote_"));
        assert_eq!(fixture.calls(), 1, "invalid response caused a retry");
    }
}

#[test]
fn focus_mismatched_ack_and_transport_failures_are_unknown_outcomes_without_retry() {
    let fixture = Fixture::new();
    let ack = json!({"id": "cli:api:focus-workspace", "result": {
        "type": "runtime_workspace_focused", "workspace_id": "w1", "incarnation": "token"
    }});
    let mut cases = vec![(vec![], b"Permission denied (publickey).".to_vec(), 255)];
    for (pointer, replacement) in [
        ("/id", json!("cli:api:describe")),
        ("/result/workspace_id", json!("w2")),
        ("/result/incarnation", json!("other-runtime")),
    ] {
        let mut response = ack.clone();
        *response.pointer_mut(pointer).unwrap() = replacement;
        cases.push((response.to_string().into_bytes(), vec![], 0));
    }
    cases.push((b"malformed".to_vec(), vec![], 0));
    cases.push((ack.to_string().into_bytes(), b"warning".to_vec(), 0));
    for (stdout, stderr, exit) in cases {
        let output = fixture.run(
            &[
                "remote",
                "focus-workspace",
                "user@fake-host",
                "w1",
                "--session",
                "selected",
                "--expected-incarnation",
                "token",
            ],
            &stdout,
            &stderr,
            exit,
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["id"], "cli:remote:focus-workspace");
        assert_eq!(error["error"]["code"], "remote_outcome_unknown");
        assert_eq!(fixture.calls(), 1);
    }
}

#[test]
fn authentication_diagnostics_are_bounded_and_escaped_not_raw_terminal_output() {
    let fixture = Fixture::new();
    let diagnostic = format!(
        "Permission denied (publickey).\n\u{1b}[31m{}",
        "x".repeat(8000)
    );
    let output = fixture.run(
        &[
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
        ],
        b"",
        diagnostic.as_bytes(),
        255,
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.contains(&0x1b));
    assert!(output.stderr.len() < 5000, "unbounded diagnostics");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["id"], "cli:remote:describe");
    assert_eq!(error["error"]["code"], "remote_execution_failed");
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Permission denied"));
    assert_eq!(fixture.calls(), 1);
}

#[test]
fn leading_global_options_fail_closed_before_session_stripping_or_legacy_remote() {
    let fixture = Fixture::new();
    for prefix in [
        vec!["--session", "local"],
        vec!["--session=local"],
        vec!["--session", "local", "--session=other"],
        vec!["--no-session"],
        vec!["--remote", "legacy-host"],
        vec!["--remote=legacy-host", "--handoff"],
        vec!["--help"],
    ] {
        let mut args = prefix;
        args.extend([
            "remote",
            "describe",
            "user@fake-host",
            "--session",
            "selected",
        ]);
        let output = fixture.run(&args, b"", b"", 0);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert_eq!(fixture.calls(), 0);
        assert!(String::from_utf8_lossy(&output.stderr).contains("leading global options"));
    }
}

#[test]
fn help_and_completion_advertise_only_the_bounded_operations_without_ssh() {
    let fixture = Fixture::new();
    for (args, needles) in [
        (
            vec!["--help"],
            vec!["remote describe", "remote focus-workspace"],
        ),
        (
            vec!["remote", "--help"],
            vec!["describe", "focus-workspace"],
        ),
        (
            vec!["remote", "describe", "--help"],
            vec!["TARGET", "--session", "--binary"],
        ),
        (vec!["remote", "-h"], vec!["describe", "focus-workspace"]),
        (
            vec![
                "remote",
                "describe",
                "user@fake-host",
                "--session",
                "selected",
                "--help",
            ],
            vec!["TARGET", "--session", "--binary"],
        ),
        (
            vec![
                "remote",
                "describe",
                "invalid target",
                "--session",
                "invalid session",
                "-h",
            ],
            vec!["TARGET", "--session", "--binary"],
        ),
        (
            vec!["remote", "focus-workspace", "--help"],
            vec!["WORKSPACE_ID", "--expected-incarnation", "--session"],
        ),
        (
            vec![
                "remote",
                "focus-workspace",
                "user@fake-host",
                "w1",
                "--session",
                "selected",
                "--expected-incarnation",
                "token",
                "--help",
            ],
            vec!["WORKSPACE_ID", "--expected-incarnation", "--session"],
        ),
        (
            vec!["completion", "bash"],
            vec!["remote", "focus-workspace", "--expected-incarnation"],
        ),
        (
            vec!["completion", "zsh"],
            vec!["remote", "focus-workspace", "--binary"],
        ),
        (
            vec!["completion", "fish"],
            vec!["remote", "focus-workspace", "-l session"],
        ),
    ] {
        let output = fixture.run(&args, b"", b"", 0);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        let help = String::from_utf8(output.stdout).unwrap();
        for needle in needles {
            assert!(help.contains(needle), "missing {needle}: {args:?}");
        }
        if args.first() == Some(&"remote") {
            assert!(!help.contains("attach"), "{help}");
        }
        assert_eq!(fixture.calls(), 0);
    }
}
