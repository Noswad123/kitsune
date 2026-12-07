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
                    "attachment fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

fn protocol() -> u64 {
    let schema: Value =
        serde_json::from_str(include_str!("../docs/next/api/kitsune-api.schema.json")).unwrap();
    schema["protocol"].as_u64().unwrap()
}

impl Fixture {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        // The runner supplies a short disk-backed TMPDIR. Register cleanup first,
        // and never claim ownership of an already existing directory.
        let mut fixture = Self {
            root: std::env::temp_dir().join(format!("a{}", &id[..8])),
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
            "supply a shorter disk-backed TMPDIR for socket fixtures: {path:?}"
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
            .env("TMPDIR", &self.root)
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
            // Any accidental SSH fallback fails without reaching the real executable.
            .env("PATH", self.root.join("no-executables"))
            .stdin(Stdio::null())
            .stdout(fs::File::create(self.root.join("stdout")).unwrap())
            .stderr(fs::File::create(self.root.join("stderr")).unwrap());
        command
    }

    fn run(
        &self,
        args: &[&str],
        listener: Option<&UnixListener>,
        peer_protocol: u64,
        response: Value,
    ) -> (Output, Vec<Value>) {
        let mut child = RunningCli(self.command(args).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requests = Vec::new();
        // No detached fake-peer threads: accept and all peer I/O are bounded.
        let status = loop {
            assert!(Instant::now() < deadline, "CLI watchdog expired: {args:?}");
            assert!(requests.len() < 8, "unexpected retries: {requests:?}");
            for name in ["stdout", "stderr"] {
                assert!(fs::metadata(self.root.join(name)).unwrap().len() <= 4 * 1024 * 1024);
            }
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
                        BufReader::new((&stream).take(128 * 1024))
                            .read_line(&mut line)
                            .unwrap();
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let reply = if request["method"] == "ping" {
                            json!({"id": request["id"], "result": {
                                "type": "pong", "version": "same-protocol-other-release", "protocol": peer_protocol
                            }})
                        } else {
                            response.clone()
                        };
                        writeln!(stream, "{reply}").unwrap();
                        stream.flush().unwrap();
                        requests.push(request);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("fake API accept: {error}"),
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

fn no_contact(listener: &UnixListener) {
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn operations() -> Vec<(Vec<&'static str>, Value)> {
    vec![
        (
            vec!["connect", "host", "--remote-session", "remote"],
            json!({"target":"host", "session":"remote", "binary":"kitsune", "cols":80, "rows":24}),
        ),
        (
            vec!["inventory", "id", "--generation", "7"],
            json!({"attachment_id":"id", "generation":7}),
        ),
        (
            vec!["refresh", "id", "--generation", "7"],
            json!({"attachment_id":"id", "generation":7}),
        ),
        (
            vec![
                "focus",
                "id",
                "--generation",
                "7",
                "--expected-incarnation",
                "owner",
                "--workspace-id",
                " exact ",
            ],
            json!({"target":{"attachment_id":"id", "generation":7}, "expected_incarnation":"owner", "workspace_id":" exact "}),
        ),
        (
            vec![
                "focus-status",
                "id",
                "--generation",
                "7",
                "--operation-id",
                "op",
            ],
            json!({"target":{"attachment_id":"id", "generation":7}, "operation_id":"op"}),
        ),
        (
            vec!["paste", "id", "--generation", "7", "--text", "ctrl+/"],
            json!({"target":{"attachment_id":"id", "generation":7}, "text":"ctrl+/"}),
        ),
        (
            vec!["release-input", "id", "--generation", "7"],
            json!({"attachment_id":"id", "generation":7}),
        ),
        (
            vec![
                "open",
                " target ; '$HOME ",
                "--remote-session",
                " remote session ",
                "--expected-incarnation",
                " owner token ",
            ],
            json!({"target":" target ; '$HOME ", "session":" remote session ", "binary":"kitsune", "expected_incarnation":" owner token ", "cols":80, "rows":24}),
        ),
        (vec!["list"], json!({})),
        (
            vec![
                "inspect",
                " exact attachment ",
                "--generation",
                "18446744073709551615",
            ],
            json!({"attachment_id":" exact attachment ", "generation":u64::MAX}),
        ),
        (
            vec!["read", "001", "--generation", "7"],
            json!({"attachment_id":"001", "generation":7, "after_cursor":null, "max_bytes":4194304}),
        ),
        (
            vec![
                "write",
                "focused",
                "--generation",
                "8",
                "--data-base64",
                "G1sySgD/",
            ],
            json!({"attachment_id":"focused", "generation":8, "data_base64":"G1sySgD/"}),
        ),
        (
            vec![
                "resize",
                " name ; '$HOME ",
                "--generation",
                "9",
                "--cols",
                "512",
                "--rows",
                "256",
            ],
            json!({"attachment_id":" name ; '$HOME ", "generation":9, "cols":512, "rows":256}),
        ),
        (
            vec!["close", "1", "--generation", "10"],
            json!({"attachment_id":"1", "generation":10}),
        ),
    ]
}

#[test]
fn all_operations_forward_exact_payloads_and_raw_envelopes_to_explicit_local_session() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    for (tail, params) in operations().into_iter().chain([
        (vec!["open", "host", "--remote-session=remote", "--expected-incarnation=--opaque-token", "--binary", " program with spaces ", "--cols", "1", "--rows", "1"],
            json!({"target":"host", "session":"remote", "binary":" program with spaces ", "expected_incarnation":"--opaque-token", "cols":1, "rows":1})),
        (vec!["read", "id", "--generation", "1", "--after", "18446744073709551615", "--max-bytes", "1024"],
            json!({"attachment_id":"id", "generation":1, "after_cursor":u64::MAX, "max_bytes":1024})),
    ]) {
        for reject in [false, true] {
            let op = tail[0];
            let id = format!("cli:attachment:{op}");
            let response = if reject {
                json!({"id":id, "error":{"code":"attachment_generation_mismatch", "message":"stale generation"}})
            } else {
                // The CLI must not decode this terminal-clear sequence or NUL byte.
                json!({"id":id, "result":{"type":"attachment_read", "frames":[{"data_base64":"G1sySgA="}], "next_cursor":42, "reset_required":false}})
            };
            let mut args = vec!["--session", "s", "attachment"];
            args.extend_from_slice(&tail);
            let (output, requests) = fixture.run(&args, Some(&selected), protocol(), response.clone());
            assert_eq!(output.status.code(), Some(if reject { 1 } else { 0 }), "{args:?}: {output:?}");
            let (envelope, empty) = if reject { (&output.stderr, &output.stdout) } else { (&output.stdout, &output.stderr) };
            assert!(empty.is_empty(), "{output:?}");
            assert_eq!(serde_json::from_slice::<Value>(envelope).unwrap(), response);
            assert!(!envelope.contains(&0x1b));
            assert!(!envelope.contains(&0));
            assert_eq!(requests.len(), 2, "unexpected retry/discovery: {requests:?}");
            assert_eq!(requests[0], json!({"id":"api-client:status", "method":"ping", "params":{}}));
            assert_eq!(requests[1], json!({"id":id, "method":format!("attachment.{}", op.replace('-', "_")), "params":params}));
            no_contact(&inherited);
            no_contact(&inherited_client);
        }
    }
}

#[test]
fn invalid_arguments_fail_before_config_or_socket_io() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    fs::write(fixture.root.join("config.toml"), "[malformed TOML").unwrap();
    let mut invalid = vec![
        vec![],
        vec!["unknown"],
        vec!["list", "extra"],
        vec!["list", "--json"],
        vec!["open"],
        vec!["open", "host", "--expected-incarnation", "token"],
        vec!["open", "host", "--remote-session", "remote"],
        vec!["inspect", "id"],
        vec!["inspect", "id", "--generation"],
        vec!["inspect", "", "--generation", "1"],
        vec!["write", "id", "--generation", "1"],
        vec!["write", "id", "--generation", "1", "--data-base64", ""],
        vec!["resize", "id", "--generation", "1", "--cols", "80"],
        vec![
            "read",
            "id",
            "--generation",
            "1",
            "--after",
            "18446744073709551616",
        ],
        vec!["read", "id", "--generation", "1", "--max-bytes", "1023"],
        vec!["read", "id", "--generation", "1", "--max-bytes", "4194305"],
    ];
    for (tail, _) in operations() {
        let mut unknown = tail.clone();
        unknown.push("--unknown");
        invalid.push(unknown);
        if tail[0] != "open" && tail[0] != "list" && tail[0] != "connect" {
            for generation in ["0", "-1", "18446744073709551616", "no", ""] {
                let mut bad = tail.clone();
                bad[3] = generation;
                invalid.push(bad);
            }
            let mut duplicate = tail.clone();
            duplicate.extend(["--generation", "1"]);
            invalid.push(duplicate);
        }
    }
    let open = vec![
        "open",
        "host",
        "--remote-session",
        "remote",
        "--expected-incarnation",
        "token",
    ];
    for (flag, value) in [
        ("--remote-session", "other"),
        ("--expected-incarnation", "other"),
        ("--cols", "0"),
        ("--cols", "513"),
        ("--rows", "0"),
        ("--rows", "257"),
        ("--binary", ""),
        ("--data-base64", "YQ=="),
    ] {
        let mut bad = open.clone();
        bad.extend([flag, value]);
        invalid.push(bad);
    }
    for (index, value) in [(1, ""), (3, ""), (5, "")] {
        let mut bad = open.clone();
        bad[index] = value;
        invalid.push(bad);
    }
    for (tail, _) in operations() {
        for (index, flag) in tail.iter().enumerate() {
            if flag.starts_with("--") && index + 1 < tail.len() {
                let mut duplicate = tail.clone();
                duplicate.extend([*flag, tail[index + 1]]);
                invalid.push(duplicate);
                let mut missing = tail[..index].to_vec();
                missing.push(*flag);
                invalid.push(missing);
            }
        }
    }
    for tail in invalid {
        let mut args = vec!["--session", "s", "attachment"];
        args.extend(tail);
        let (output, requests) = fixture.run(&args, Some(&selected), protocol(), Value::Null);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(requests.is_empty(), "{args:?} contacted API: {requests:?}");
        no_contact(&inherited);
        no_contact(&inherited_client);
    }
    assert_eq!(
        fs::read_to_string(fixture.root.join("config.toml")).unwrap(),
        "[malformed TOML"
    );
    for path in ["state", "cache", "data"] {
        assert!(!fixture.root.join(path).exists());
    }
}

#[test]
fn protocol_mismatch_prevents_every_operation_without_fallback() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    for (tail, _) in operations() {
        for peer_protocol in [protocol() - 1, protocol() + 1] {
            let mut args = vec!["--session", "s", "attachment"];
            args.extend_from_slice(&tail);
            let (output, requests) =
                fixture.run(&args, Some(&selected), peer_protocol, Value::Null);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["id"], format!("cli:attachment:{}", tail[0]));
            assert_eq!(error["error"]["code"], "protocol_mismatch");
            assert_eq!(requests.len(), 1, "operation after mismatch: {requests:?}");
            assert_eq!(requests[0]["method"], "ping");
        }
    }
}

#[test]
fn missing_server_never_autostarts_or_contacts_inherited_sockets() {
    let fixture = Fixture::new();
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    for (tail, _) in operations() {
        let mut args = vec!["--session", "s", "attachment"];
        args.extend(tail);
        let (output, requests) = fixture.run(&args, None, protocol(), Value::Null);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert!(requests.is_empty());
        assert!(
            !fixture.root.join("c").exists(),
            "unexpected session creation"
        );
        no_contact(&inherited);
        no_contact(&inherited_client);
    }
}

#[test]
fn help_and_completions_use_the_attachment_registry_without_socket_io() {
    let fixture = Fixture::new();
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    let (output, _) = fixture.run(&["--help"], None, protocol(), Value::Null);
    assert!(output.status.success(), "{output:?}");
    let root_help = String::from_utf8(output.stdout).unwrap();
    assert!(root_help.contains("attachment <subcommand>"));
    assert!(!root_help.contains("client-bridge"));
    for flag in ["--help", "-h"] {
        let (output, _) = fixture.run(&["attachment", flag], None, protocol(), Value::Null);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Usage: kitsune attachment"), "{text}");
        for (tail, _) in operations() {
            assert!(text.contains(tail[0]), "missing {}: {text}", tail[0]);
            let mut args = vec!["attachment", tail[0], flag];
            let (output, _) = fixture.run(&args, None, protocol(), Value::Null);
            assert!(output.status.success(), "{args:?}: {output:?}");
            let help = String::from_utf8(output.stdout).unwrap();
            assert!(
                help.contains(&format!("Usage: kitsune attachment {}", tail[0])),
                "{help}"
            );
            // Help after ordinary arguments must not fall through to root manual help.
            args = vec!["attachment"];
            args.extend(tail);
            args.push(flag);
            let (output, _) = fixture.run(&args, None, protocol(), Value::Null);
            assert!(output.status.success(), "{args:?}: {output:?}");
            assert!(String::from_utf8(output.stdout)
                .unwrap()
                .contains(&format!("Usage: kitsune attachment {}", args[1])));
        }
    }
    for shell in ["bash", "elvish", "fish", "powershell", "zsh"] {
        let (output, _) = fixture.run(&["completion", shell], None, protocol(), Value::Null);
        assert!(output.status.success(), "{shell}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        for expected in [
            "attachment",
            "open",
            "list",
            "inspect",
            "read",
            "write",
            "resize",
            "close",
            "remote-session",
            "expected-incarnation",
            "generation",
            "data-base64",
            "max-bytes",
        ] {
            assert!(text.contains(expected), "missing {expected} in {shell}");
        }
        assert!(
            !text.contains("client-bridge"),
            "hidden helper leaked into completion"
        );
    }
    no_contact(&inherited);
    no_contact(&inherited_client);
}

#[test]
fn hidden_bridge_rejects_missing_or_unknown_options_before_io() {
    let fixture = Fixture::new();
    let selected = fixture.listen(&fixture.selected_socket());
    let inherited = fixture.listen(&fixture.root.join("inherited.sock"));
    let inherited_client = fixture.listen(&fixture.root.join("inherited-client.sock"));
    fs::write(fixture.root.join("config.toml"), "[malformed TOML").unwrap();
    for tail in [vec![], vec!["--unknown"], vec!["--expected-incarnation"]] {
        let mut args = vec!["--session", "s", "client-bridge"];
        args.extend(tail);
        let (output, requests) = fixture.run(&args, Some(&selected), protocol(), Value::Null);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(requests.is_empty());
        no_contact(&inherited);
        no_contact(&inherited_client);
    }
    for path in ["state", "cache", "data"] {
        assert!(!fixture.root.join(path).exists());
    }
}
