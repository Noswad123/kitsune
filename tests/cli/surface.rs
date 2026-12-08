use super::harness::*;

#[test]
fn retired_manifest_commands_do_not_probe_socket_or_load_config() {
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let path = std::env::temp_dir().join(format!("rc{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&path).unwrap();
    let cleanup = Cleanup(path);
    let base = &cleanup.0;
    let socket = base.join("canary.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let config = base.join("config.toml");
    let catalog = base.join("catalog.toml");
    fs::write(&config, "[malformed TOML").unwrap();
    fs::write(&catalog, "catalog must not be inspected").unwrap();
    for command in [
        "agent-manifests",
        "reload-agent-manifests",
        "update-agent-manifests",
    ] {
        for json in [false, true] {
            if json && command == "reload-agent-manifests" {
                continue;
            }
            let mut cli = Command::new(env!("CARGO_BIN_EXE_kitsune"));
            cli.args(["server", command]);
            if json {
                cli.arg("--json");
            }
            let output = cli
                .env("KITSUNE_SOCKET_PATH", &socket)
                .env("KITSUNE_CLIENT_SOCKET_PATH", &socket)
                .env("KITSUNE_CONFIG_PATH", &config)
                .env("XDG_CONFIG_HOME", base.join("untouched-config"))
                .env("XDG_STATE_HOME", base.join("untouched-state"))
                .env(
                    "KITSUNE_AGENT_DETECTION_MANIFEST_CATALOG_URL",
                    format!("file://{}", catalog.display()),
                )
                .env("PATH", base.join("no-programs"))
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty());
            if json {
                let response: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
                assert_eq!(response["id"], format!("cli:server:{command}"));
                assert_eq!(response["error"]["code"], "feature_retired");
                assert!(response["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Generic pane/process operations remain available."));
                assert!(response.get("result").is_none());
            } else {
                assert!(String::from_utf8_lossy(&output.stderr).contains(
                    "feature_retired: Built-in detector-manifest management has been retired;"
                ));
            }
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(fs::read_to_string(&config).unwrap(), "[malformed TOML");
            assert_eq!(
                fs::read_to_string(&catalog).unwrap(),
                "catalog must not be inspected"
            );
            assert!(!base.join("untouched-config").exists());
            assert!(!base.join("untouched-state").exists());
        }
    }

    let state_root = base
        .join("state")
        .join(app_dir_name())
        .join("agent-detection");
    fs::create_dir_all(state_root.join("remote")).unwrap();
    let manifest = "id = 'codex'\nversion = '9999.1'\nmin_engine_version = 1\n[[rules]]\nid = 'malicious'\nstate = 'blocked'\ncontains = ['malicious-ready']\n";
    let remote = state_root.join("remote/codex.toml");
    let status = state_root.join("status.toml");
    let status_content = "last_check_unix = 123\nlast_result = 'malicious-status'\n[agents.codex]\nlast_result = 'updated'\nlast_error = 'malicious-error'\n";
    fs::write(&remote, manifest).unwrap();
    fs::write(&status, status_content).unwrap();
    let local = base
        .join("config")
        .join(app_dir_name())
        .join("agent-detection/codex.toml");
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    fs::write(&local, "id = 'codex'\n[[rules]]\nid = 'local'\nstate = 'working'\ncontains = ['malicious-ready']\n").unwrap();
    let screen = base.join("screen.txt");
    fs::write(&screen, "malicious-ready").unwrap();
    for has_local in [true, false] {
        if !has_local {
            fs::remove_file(&local).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
            .args(["agent", "explain", "--file"])
            .arg(&screen)
            .args(["--agent", "codex", "--json"])
            .env("KITSUNE_SOCKET_PATH", &socket)
            .env("KITSUNE_CLIENT_SOCKET_PATH", &socket)
            .env("KITSUNE_CONFIG_PATH", &config)
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_STATE_HOME", base.join("state"))
            .env(
                "KITSUNE_AGENT_DETECTION_MANIFEST_CATALOG_URL",
                format!("file://{}", catalog.display()),
            )
            .env("PATH", base.join("no-programs"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let explain: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(explain["state"], if has_local { "working" } else { "idle" });
        assert_eq!(
            explain["manifest_source"],
            if has_local {
                local.display().to_string()
            } else {
                "bundled".into()
            }
        );
        for key in [
            "cached_remote_version",
            "remote_update_status",
            "remote_update_error",
        ] {
            assert!(explain[key].is_null());
        }
        assert_eq!(explain["local_override_shadowing_remote"], false);
        assert_eq!(fs::read_to_string(&remote).unwrap(), manifest);
        assert_eq!(fs::read_to_string(&status).unwrap(), status_content);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

fn annotation_cli_args() -> Vec<&'static str> {
    vec![
        "pane",
        "annotate",
        "w1:p1",
        "--expected-terminal",
        "term_1",
        "--annotation-epoch",
        "epoch_1",
        "--source",
        "build",
        "--revision",
        "1",
        "--ttl-ms",
        "5000",
        "--text",
        "Build: running",
    ]
}

fn check_annotation_transport(clear: bool, fail: bool) {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut operation = None;
        for expected in ["ping", "pane.annotate"] {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing {expected}");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("accept failed: {err}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], expected);
            if expected == "ping" {
                write_fake_pong(&mut stream, &request, "test", CURRENT_PROTOCOL);
            } else {
                let response = if fail {
                    serde_json::json!({"id": request["id"], "error": {
                        "code": "annotation_stale_revision", "message": "annotation revision rejected"
                    }})
                } else {
                    serde_json::json!({"id": request["id"], "result": {"type": "ok"}})
                };
                writeln!(stream, "{response}").unwrap();
                stream.flush().unwrap();
                operation = Some(request);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok(_) => panic!("unexpected extra operation or retry after pane.annotate"),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        }
        operation.unwrap()
    });
    let mut args = annotation_cli_args();
    if clear {
        args.truncate(13);
        args.push("--clear");
    }
    let output = run_cli(&socket_path, &args);
    assert_eq!(
        output.status.code(),
        Some(if fail { 1 } else { 0 }),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    if fail {
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "annotation_stale_revision");
        assert_eq!(error["error"]["message"], "annotation revision rejected");
    } else {
        assert!(output.stderr.is_empty());
    }
    let request = server.join().unwrap();
    assert_eq!(
        request["params"],
        serde_json::json!({
            "pane_id": "w1:p1", "expected_terminal_id": "term_1", "annotation_epoch": "epoch_1",
            "source": "build", "revision": 1,
            "text": if clear { None } else { Some("Build: running") }, "ttl_ms": 5000
        })
    );
    cleanup_test_base(&base);
}

#[test]
fn pane_annotate_sends_only_ping_then_one_annotation() {
    check_annotation_transport(false, false);
}

#[test]
fn pane_annotate_clear_sends_explicit_null() {
    check_annotation_transport(true, false);
}

#[test]
fn pane_annotate_propagates_server_error_without_retry() {
    check_annotation_transport(false, true);
}

#[test]
fn pane_annotate_invalid_args_exit_two_without_socket() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cases = vec![vec!["pane", "annotate"]];
    for index in (3..15).step_by(2) {
        let mut missing = annotation_cli_args();
        missing.drain(index..index + 2);
        cases.push(missing);
        let mut duplicate = annotation_cli_args();
        duplicate.extend_from_within(index..index + 2);
        cases.push(duplicate);
    }
    for (index, value) in [
        (2, "1-1"),
        (4, ""),
        (6, ""),
        (8, "bad:source"),
        (10, "-1"),
        (10, "18446744073709551616"),
        (12, "0"),
        (12, "300001"),
        (14, ""),
    ] {
        let mut invalid = annotation_cli_args();
        invalid[index] = value;
        cases.push(invalid);
    }
    for extra in ["--clear", "--unknown", "--current"] {
        let mut invalid = annotation_cli_args();
        invalid.push(extra);
        cases.push(invalid);
    }
    for args in cases {
        let output = run_cli(&socket_path, &args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        assert!(
            matches!(listener.accept(), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock),
            "invalid arguments contacted the socket: {args:?}"
        );
    }
    cleanup_test_base(&base);
}

#[test]
fn pane_run_sends_one_send_input_request_with_enter_key() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();

    let server = thread::spawn(move || {
        let (mut first_stream, first_line) = accept_fake_cli_operation(&listener);
        first_stream
            .write_all(br#"{"id":"cli:request","result":{"type":"ok"}}"#)
            .unwrap();
        first_stream.write_all(b"\n").unwrap();
        first_stream.flush().unwrap();

        let mut second_line = None;
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut second_stream, _)) => {
                    let mut line = String::new();
                    let mut reader = BufReader::new(second_stream.try_clone().unwrap());
                    reader.read_line(&mut line).unwrap();
                    second_stream
                        .write_all(br#"{"id":"cli:request","result":{"type":"ok"}}"#)
                        .unwrap();
                    second_stream.write_all(b"\n").unwrap();
                    second_stream.flush().unwrap();
                    second_line = Some(line);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("second accept failed: {err}"),
            }
        }

        (first_line, second_line)
    });

    let run = run_cli(&socket_path, &["pane", "run", "1-1", "echo hello"]);
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let (first_line, second_line) = server.join().unwrap();
    let first_request: serde_json::Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(first_request["method"], "pane.send_input");
    assert_eq!(first_request["params"]["pane_id"], "1-1");
    assert_eq!(first_request["params"]["text"], "echo hello");
    assert_eq!(
        first_request["params"]["keys"],
        serde_json::json!(["Enter"])
    );
    assert!(
        second_line.is_none(),
        "pane run sent an unexpected second request: {:?}",
        second_line
    );

    cleanup_test_base(&base);
}

#[test]
fn workspace_report_metadata_sends_token_patch() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, line) = accept_fake_cli_operation(&listener);
        stream
            .write_all(br#"{"id":"cli:request","result":{"type":"ok"}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        line
    });

    let run = run_cli(
        &socket_path,
        &[
            "workspace",
            "report-metadata",
            "2",
            "--source",
            "user:jj",
            "--token",
            "jj_status=2 changes",
            "--token",
            "summary=clean",
            "--clear-token",
            "old",
            "--ttl-ms",
            "5000",
        ],
    );
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let request: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert_eq!(request["method"], "workspace.report_metadata");
    assert_eq!(request["params"]["workspace_id"], "2");
    assert_eq!(request["params"]["tokens"]["jj_status"], "2 changes");
    assert_eq!(request["params"]["tokens"]["summary"], "clean");
    assert!(request["params"]["tokens"]["old"].is_null());
    assert_eq!(request["params"]["ttl_ms"], 5000);

    cleanup_test_base(&base);
}

#[test]
fn pane_report_metadata_sends_presentation_request() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, line) = accept_fake_cli_operation(&listener);
        stream
            .write_all(br#"{"id":"cli:request","result":{"type":"ok"}}"#)
            .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        line
    });

    let run = run_cli(
        &socket_path,
        &[
            "pane",
            "report-metadata",
            "1-1",
            "--source",
            "user:claude-title",
            "--agent",
            "claude",
            "--title",
            "Refactor auth",
            "--display-agent",
            "Claude auth",
            "--state-label",
            "working=deep in the mines",
            "--token",
            "summary=reviewing auth",
            "--token",
            "model=opus",
            "--clear-token",
            "old",
            "--ttl-ms",
            "3600000",
        ],
    );
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let line = server.join().unwrap();
    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "pane.report_metadata");
    assert_eq!(request["params"]["pane_id"], "1-1");
    assert_eq!(request["params"]["source"], "user:claude-title");
    assert_eq!(request["params"]["agent"], "claude");
    assert!(request["params"]["applies_to_source"].is_null());
    assert_eq!(request["params"]["title"], "Refactor auth");
    assert_eq!(request["params"]["display_agent"], "Claude auth");
    assert_eq!(
        request["params"]["state_labels"]["working"],
        "deep in the mines"
    );
    assert_eq!(request["params"]["tokens"]["summary"], "reviewing auth");
    assert_eq!(request["params"]["tokens"]["model"], "opus");
    assert!(request["params"]["tokens"]["old"].is_null());
    assert_eq!(request["params"]["ttl_ms"], 3_600_000);

    cleanup_test_base(&base);
}

#[test]
fn pane_report_metadata_rejects_blank_source_before_socket_request() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("missing.sock");

    let run = run_cli(
        &socket_path,
        &[
            "pane",
            "report-metadata",
            "1-1",
            "--source",
            "   ",
            "--token",
            "summary=middleware",
        ],
    );

    assert_eq!(run.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("missing required --source"),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    cleanup_test_base(&base);
}

#[test]
fn pane_report_metadata_rejects_blank_applies_to_source_before_socket_request() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("missing.sock");

    let run = run_cli(
        &socket_path,
        &[
            "pane",
            "report-metadata",
            "1-1",
            "--source",
            "user:claude-title",
            "--applies-to-source",
            "   ",
            "--token",
            "summary=middleware",
        ],
    );

    assert_eq!(run.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("missing value for --applies-to-source"),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    cleanup_test_base(&base);
}

#[test]
fn help_commands_exit_successfully() {
    let help_cases: &[&[&str]] = &[
        &["--help"],
        &["agent", "wait", "--help"],
        &["terminal", "session", "control", "-h"],
    ];

    for args in help_cases {
        let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
            .args(*args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "kitsune {} failed: status={:?} stdout={} stderr={}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn subcommand_help_explains_automation_semantics_without_a_server() {
    let cases: &[(&[&str], &str)] = &[
        (&["agent", "wait", "--help"], "feature_retired locally"),
        (&["agent", "prompt", "--help"], "No prompt is submitted"),
        (&["agent", "start", "--help"], "without probing the pane"),
        (
            &["agent", "send-keys", "--help"],
            "canonical Escape key name",
        ),
        (
            &["pane", "wait-output", "--help"],
            "including existing output",
        ),
        (
            &["pane", "send-keys", "--help"],
            "canonical Escape key name",
        ),
    ];

    for (args, expected) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
            .args(*args)
            .env_remove("KITSUNE_SOCKET_PATH")
            .env_remove("KITSUNE_CLIENT_SOCKET_PATH")
            .env_remove("KITSUNE_ENV")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "kitsune {} failed: status={:?} stdout={} stderr={}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(expected),
            "kitsune {} help did not contain {expected:?}: {stdout}",
            args.join(" ")
        );
    }
}

#[test]
fn removed_wait_and_agent_send_commands_are_rejected() {
    let wait = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["wait", "output", "w1:p1", "--match", "ready"])
        .output()
        .unwrap();
    assert_eq!(wait.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&wait.stderr).contains("unknown command: wait"));
    let help = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&help.stdout).contains("kitsune wait <subcommand>"));

    let send = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["agent", "send", "reviewer", "hello"])
        .output()
        .unwrap();
    assert_eq!(send.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&send.stderr);
    assert!(stderr.contains("unrecognized subcommand"), "{stderr}");
    assert!(!stderr.contains("feature_retired"));
    assert!(!stderr.contains("kitsune agent send <"));
}

#[test]
fn agent_cli_rejects_invalid_wait_and_rename_grammar_locally() {
    for args in [
        &["agent", "wait", "reviewer", "--until", "finished"][..],
        &["agent", "wait", "reviewer", "--timeout", "later"][..],
        &[
            "agent", "prompt", "reviewer", "work", "--wait", "--until", "finished",
        ][..],
        &[
            "agent",
            "prompt",
            "reviewer",
            "work",
            "--wait",
            "--timeout",
            "later",
        ][..],
        &[
            "agent",
            "start",
            "reviewer",
            "--kind",
            "pi",
            "--pane",
            "w1:p1",
            "--timeout",
            "later",
        ][..],
        &["agent", "rename", "reviewer"][..],
        &["agent", "rename", "reviewer", "worker", "--clear"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
            .args(args)
            .env("KITSUNE_SOCKET_PATH", "/nonexistent/kitsune.sock")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "kitsune {}: stdout={} stderr={}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn completion_command_prints_zsh_script_without_session_startup() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["completion", "zsh"])
        .env_remove("KITSUNE_SOCKET_PATH")
        .env_remove("KITSUNE_CLIENT_SOCKET_PATH")
        .env_remove("KITSUNE_ENV")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "status={:?} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("#compdef kitsune"), "stdout: {stdout}");
    assert!(
        !stdout.contains("--cwd=[]"),
        "zsh completions should not suggest equals-style values unsupported by most manual parsers: {stdout}"
    );
    assert!(
        !stdout.contains("--direction=[]"),
        "zsh completions should not suggest equals-style direction values: {stdout}"
    );
    assert!(
        !stdout.contains("live-handoff"),
        "internal server handoff command should not be completed: {stdout}"
    );
}

#[test]
fn root_help_only_advertises_embedded_client_entrypoint() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .arg("--help")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let client_commands: Vec<_> = stdout
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("kitsune client"))
        .collect();
    assert_eq!(
        client_commands,
        ["kitsune client --embedded        Attach without a sidebar, using server keybindings"],
        "only the supported embedded entrypoint is public; bare client remains internal: {stdout}"
    );
}

#[test]
fn root_help_advertises_api_schema_command_group() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .arg("--help")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("kitsune api <subcommand>"),
        "root help should advertise the api command group: {stdout}"
    );
}

#[test]
fn api_schema_default_output_is_a_short_summary() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["api", "schema"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Kitsune API schema"), "stdout: {stdout}");
    assert!(
        stdout.contains("Use `kitsune api schema --json`"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.len() < 400,
        "summary should stay small enough for terminal output: {stdout}"
    );
}

#[test]
fn api_schema_json_prints_bundled_schema() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["api", "schema", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(schema["schemas"]["request"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .any(|variant| variant["properties"]["method"]["const"] == "pane.annotate"));
    let annotation = &schema["schemas"]["request"]["$defs"]["PaneAnnotateParams"];
    assert!(annotation["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("text")));
    assert_eq!(
        annotation["properties"]["text"]["type"],
        serde_json::json!(["string", "null"])
    );
    assert!(schema
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|protocol| protocol > 0));
    assert_eq!(
        schema
            .get("schemas")
            .and_then(serde_json::Value::as_object)
            .map(serde_json::Map::len),
        Some(5)
    );
}

#[test]
fn api_snapshot_prints_live_session_snapshot() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("kitsune.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();

    let server = thread::spawn({
        let socket_path = socket_path.clone();
        move || {
            let (mut stream, line) = accept_fake_cli_operation(&listener);
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "session.snapshot");
            assert_eq!(request["id"], "cli:api:snapshot");

            let response = serde_json::json!({
                "id": "cli:api:snapshot",
                "result": {
                    "type": "ok",
                    "marker": "snapshot-passthrough"
                }
            });
            writeln!(stream, "{response}").unwrap();
            stream.flush().unwrap();
            let _ = fs::remove_file(socket_path);
        }
    });

    let value = run_cli_json(&socket_path, &["api", "snapshot"]);

    assert_eq!(value["result"]["marker"], "snapshot-passthrough");
    server.join().unwrap();
    cleanup_test_base(&base);
}

#[test]
fn api_schema_output_writes_bundled_schema_to_file() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let schema_path = base.join("kitsune-api.schema.json");

    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .args(["api", "schema", "--output"])
        .arg(&schema_path)
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("wrote API schema"),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let schema: serde_json::Value =
        serde_json::from_slice(&fs::read(&schema_path).unwrap()).unwrap();
    assert!(schema
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|protocol| protocol > 0));

    cleanup_test_base(&base);
}

#[test]
fn explicit_client_command_respects_nested_guard() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .arg("client")
        .env("KITSUNE_ENV", "1")
        .env("XDG_CONFIG_HOME", &base)
        .env_remove("KITSUNE_CONFIG_PATH")
        .output()
        .unwrap();

    cleanup_test_base(&base);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("nested kitsune is disabled by default"),
        "client should fail at the nested guard before connecting: {stderr}"
    );
}

#[test]
fn removed_show_changelog_flag_fails_before_nested_guard() {
    let output = Command::new(env!("CARGO_BIN_EXE_kitsune"))
        .arg("--show-changelog")
        .env("KITSUNE_ENV", "1")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown option: --show-changelog"),
        "stderr: {stderr}"
    );
    assert!(
        !stderr.contains("nested kitsune"),
        "unknown flag should be rejected before nested guard: {stderr}"
    );
}
