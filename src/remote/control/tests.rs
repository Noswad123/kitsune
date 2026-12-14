use super::*;
use serde_json::json;

fn endpoint() -> Endpoint {
    Endpoint::new("test-host".into(), "named-session".into(), "kitsune".into()).unwrap()
}

fn focus() -> ControlOperation {
    ControlOperation::FocusWorkspace {
        workspace_id: " exact workspace ' ; $HOME --session=other ".into(),
        expected_incarnation: "--session=not-a-session ' ; $HOME".into(),
    }
}

#[test]
fn resource_focus_validation_rejects_missing_or_unbounded_generation_before_spawn() {
    for generation in [String::new(), "x".repeat(257), "bad\ngeneration".into()] {
        let operation = ControlOperation::FocusTarget {
            expected_incarnation: "owner".into(),
            target: crate::api::schema::RuntimeFocusTarget::Pane {
                workspace_id: "w1".into(),
                tab_id: "w1:t1".into(),
                pane_id: "w1:p1".into(),
                terminal_id: "terminal".into(),
                expected_runtime_generation: generation,
            },
        };
        assert_eq!(operation.validate().unwrap_err().code, "invalid_target");
    }
}

fn describe() -> Value {
    json!({
        "id": "cli:api:describe",
        "result": {
            "type": "runtime_description",
            "runtime": {
                "runtime_control": {"version": 1},
                "incarnation": "owner-1",
                "session": "named-session",
                "version": "different-supported-build",
                "protocol": 4294967295_u32,
                "focused_workspace_id": " exact id ",
                "workspaces": [{
                    "workspace_id": " exact id ", "label": "workspace",
                    "git_branch": "main", "tokens": {"role": "test"},
                    "worktree": {
                        "repo_key": "repo", "repo_name": "repo", "repo_root": "/repo",
                        "checkout_path": "/repo/work", "is_linked_worktree": true
                    }
                }]
            }
        }
    })
}

fn acknowledgement(operation: &ControlOperation) -> Value {
    let ControlOperation::FocusWorkspace {
        workspace_id,
        expected_incarnation,
    } = operation
    else {
        panic!("focus operation required");
    };
    json!({"id": operation.request_id(), "result": {
        "type": "runtime_workspace_focused", "workspace_id": workspace_id,
        "incarnation": expected_incarnation
    }})
}

#[test]
fn constructor_and_operation_validation_preserve_exact_bytes() {
    for target in [
        "",
        "-host",
        "two hosts",
        "host\n",
        "ssh://host",
        "h;id",
        "h$X",
        "é",
    ] {
        assert_eq!(
            Endpoint::new(target.into(), "default".into(), "kitsune".into())
                .unwrap_err()
                .code,
            "invalid_target"
        );
    }
    assert!(Endpoint::new("h".repeat(257), "default".into(), "kitsune".into()).is_err());
    for target in [
        "host",
        "u@host",
        "u@[::1]",
        "my-alias",
        "u@host.example",
        "fe80::1%en0",
    ] {
        assert!(Endpoint::new(target.into(), "default".into(), "kitsune".into()).is_ok());
    }
    for session in ["", " default", "default ", ".", "..", "a/b", "a\n"] {
        assert_eq!(
            Endpoint::new("host".into(), session.into(), "kitsune".into())
                .unwrap_err()
                .code,
            "invalid_session"
        );
    }
    assert!(Endpoint::new("host".into(), "s".repeat(65), "kitsune".into()).is_err());
    let endpoint = Endpoint::new(
        "host".into(),
        "default".into(),
        "/a path/bin'ary;$(id)".into(),
    )
    .unwrap();
    assert_eq!(endpoint.session, "default");
    assert_eq!(endpoint.binary, "/a path/bin'ary;$(id)");
    for binary in [
        "",
        "-program",
        "prog\0",
        "prog\r",
        "prog\u{85}",
        "NAME=value",
        "/path/with=equals",
    ] {
        assert_eq!(
            Endpoint::new("host".into(), "default".into(), binary.into())
                .unwrap_err()
                .code,
            "invalid_binary"
        );
    }
    assert!(Endpoint::new("host".into(), "default".into(), "b".repeat(4097)).is_err());
    assert!(focus().validate().is_ok());
    for invalid in [String::new(), "x".repeat(257), "a\u{7f}".into()] {
        let op = ControlOperation::FocusWorkspace {
            workspace_id: invalid.clone(),
            expected_incarnation: "owner".into(),
        };
        assert_eq!(op.validate().unwrap_err().code, "invalid_workspace_id");
        let op = ControlOperation::FocusWorkspace {
            workspace_id: "id".into(),
            expected_incarnation: invalid,
        };
        assert_eq!(op.validate().unwrap_err().code, "invalid_incarnation");
    }
}

#[test]
fn ssh_argv_has_fixed_security_policy_and_one_remote_command() {
    let endpoint = endpoint();
    let command = ssh_command(&endpoint, &focus());
    assert_eq!(command.get_program(), "ssh");
    let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
    assert_eq!(
        &args[..args.len() - 1],
        [
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "CheckHostIP=no",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "ConnectionAttempts=1",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "PermitLocalCommand=no",
            "--",
            "test-host"
        ]
    );
    assert_eq!(
        args.last().copied(),
        Some(remote_command(&endpoint, &focus()).as_str())
    );
}

#[test]
fn diagnostic_is_bounded_and_terminal_controls_are_escaped() {
    let text = diagnostic(b"permission\n\x1b[31m\0\r\tdenied");
    assert!(text.contains("\\n\\u{1b}[31m\\u{0}\\r\\t"));
    assert!(!text.chars().any(char::is_control));
    assert!(diagnostic("é\n".repeat(8192).as_bytes()).len() <= 4096);
}

#[test]
fn stream_read_is_one_chunk_and_checks_exact_limit_with_sentinel() {
    let mut source = io::Cursor::new(vec![b'x'; 20000]);
    let mut bytes = Vec::new();
    let mut eof = false;
    assert!(read_chunk(&mut source, &mut bytes, &mut eof, 8192).unwrap());
    assert_eq!(bytes.len(), 8192);
    assert_eq!(
        read_chunk(&mut source, &mut bytes, &mut eof, 8192)
            .unwrap_err()
            .code,
        "remote_output_limit"
    );
    let mut source = io::Cursor::new(b"1234");
    bytes.clear();
    assert!(read_chunk(&mut source, &mut bytes, &mut eof, 4).unwrap());
    assert!(read_chunk(&mut source, &mut bytes, &mut eof, 4).unwrap());
    assert!(eof);
    struct Interrupted;
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::Interrupted.into())
        }
    }
    assert!(!read_chunk(&mut Interrupted, &mut Vec::new(), &mut false, 4).unwrap());
}

#[cfg(windows)]
#[test]
fn windows_rejects_before_spawning_ssh() {
    assert_eq!(
        execute(
            &endpoint(),
            &ControlOperation::Describe,
            &AtomicBool::new(false)
        )
        .unwrap_err()
        .code,
        "remote_unsupported"
    );
    assert_eq!(
        execute(&endpoint(), &focus(), &AtomicBool::new(false))
            .unwrap_err()
            .code,
        "remote_unsupported"
    );
}

#[cfg(unix)]
mod controlled {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::ExitStatus;

    // The validation owner supplies disk-backed TMPDIR. No real SSH is used.
    struct Fixture {
        root: PathBuf,
        created: bool,
    }

    impl Fixture {
        fn new() -> Self {
            let mut fixture = Self {
                root: std::env::temp_dir()
                    .join(format!("kitsune-control-{}", uuid::Uuid::new_v4())),
                created: false,
            };
            fs::create_dir(&fixture.root).expect("create unique fixture in supplied TMPDIR");
            fixture.created = true;
            fixture
        }

        fn shell(&self, script: &str) -> Command {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]).current_dir(&self.root);
            command
        }

        fn executable(&self, path: &str, body: &str) -> PathBuf {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        }

        fn remote(&self, binary: &str, operation: &ControlOperation, bridge: bool) -> Command {
            // Execute the actual final SSH argument, not a reconstructed argv.
            let overrides = REMOTE_ENV_KEYS
                .iter()
                .map(|key| format!("export {key}=wrong\n"))
                .collect::<String>();
            let ssh = self.executable(
                "fake-ssh",
                &format!(
                    "printf 'ssh\\n' >> ssh-calls\nfor last do :; done\n{overrides}exec /bin/sh -c \"$last\""
                ),
            );
            fs::create_dir_all(self.root.join("path")).unwrap();
            let env = self.root.join("path/env");
            if !env.exists() {
                std::os::unix::fs::symlink("/usr/bin/env", env).unwrap();
            }
            let endpoint = Endpoint::new("test-host".into(), "named-session".into(), binary.into())
                .unwrap()
                .with_ssh_program(ssh);
            let mut command = if bridge {
                endpoint.stream_command(&["client-bridge".into()])
            } else {
                ssh_command(&endpoint, operation)
            };
            command
                .env_clear()
                .env("HOME", self.root.join("home ' ; $literal"))
                .env("USER", "kitsune-discovery-test")
                .env("PATH", self.root.join("path"))
                .current_dir(&self.root);
            command
        }

        fn run_remote(
            &self,
            command: Command,
            operation: &ControlOperation,
        ) -> Result<Value, ControlError> {
            run(
                command,
                &endpoint(),
                operation,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                crate::platform::nonblocking_child_pipes,
            )
        }

        fn run(&self, script: &str, operation: &ControlOperation) -> Result<Value, ControlError> {
            run(
                self.shell(script),
                &endpoint(),
                operation,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                crate::platform::nonblocking_child_pipes,
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Runner guards stop/reap owned children before returning/unwinding.
            if self.created {
                if let Err(error) = fs::remove_dir_all(&self.root) {
                    eprintln!(
                        "could not clean control fixture {}: {error}",
                        self.root.display()
                    );
                    if !std::thread::panicking() {
                        panic!("control fixture cleanup failed");
                    }
                }
            }
        }
    }

    fn validate(value: &Value) -> Result<Value, ControlError> {
        validation::response(
            &endpoint(),
            &ControlOperation::Describe,
            ExitStatus::from_raw(0),
            &serde_json::to_vec(value).unwrap(),
            b"",
        )
    }

    fn navigation_description() -> Value {
        let mut value = describe();
        let runtime = &mut value["result"]["runtime"];
        runtime["runtime_navigation"] = json!({"version":1});
        runtime["workspaces"][0]["tabs"] = json!([{
            "tab_id":"tab", "label":"tab", "panes":[{
                "pane_id":"pane", "label":"pane", "terminal_id":"terminal",
                "runtime_generation":"generation"
            }]
        }]);
        value
    }

    #[test]
    fn navigation_inventory_requires_explicit_bounded_unique_hierarchy() {
        let value = navigation_description();
        validate(&value).unwrap();
        for pointer in [
            "/result/runtime/workspaces/0",
            "/result/runtime/workspaces/0/tabs/0",
        ] {
            let mut invalid = value.clone();
            invalid
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(if pointer.ends_with("tabs/0") {
                    "panes"
                } else {
                    "tabs"
                });
            assert!(validate(&invalid).is_err());
        }
        for duplicate in ["tab", "pane", "terminal"] {
            let mut invalid = value.clone();
            let mut tab = invalid["result"]["runtime"]["workspaces"][0]["tabs"][0].clone();
            if duplicate != "tab" {
                tab["tab_id"] = json!("different-tab");
            }
            if duplicate == "terminal" {
                tab["panes"][0]["pane_id"] = json!("different-pane");
            }
            invalid["result"]["runtime"]["workspaces"][0]["tabs"]
                .as_array_mut()
                .unwrap()
                .push(tab);
            assert!(validate(&invalid).is_err(), "{duplicate}");
        }
        let mut invalid = value.clone();
        invalid["result"]["runtime"]["workspaces"][0]["tabs"] = Value::Array(
            (0..4097)
                .map(|index| json!({"tab_id":format!("tab-{index}"), "label":"", "panes":[]}))
                .collect(),
        );
        assert!(validate(&invalid).is_err());
        let mut invalid = value.clone();
        invalid["result"]["runtime"]["workspaces"][0]["tabs"][0]["panes"] = Value::Array((0..16385).map(|index| json!({"pane_id":format!("pane-{index}"), "terminal_id":format!("terminal-{index}"), "label":"", "runtime_generation":null})).collect());
        assert!(validate(&invalid).is_err());
        let mut future = value;
        future["result"]["runtime"]["runtime_navigation"]["version"] = json!(99);
        future["result"]["runtime"]["workspaces"][0]["tabs"] = json!({"future":"shape"});
        let fallback = validate(&future).unwrap();
        assert!(fallback["result"]["runtime"]["workspaces"][0]
            .get("tabs")
            .is_none());
    }

    #[test]
    fn resource_focus_command_and_acknowledgement_preserve_exact_target() {
        let target = crate::api::schema::RuntimeFocusTarget::Pane {
            workspace_id: " exact workspace ".into(),
            tab_id: "tab ' $HOME".into(),
            pane_id: "pane".into(),
            terminal_id: "terminal".into(),
            expected_runtime_generation: "generation".into(),
        };
        let operation = ControlOperation::FocusTarget {
            target: target.clone(),
            expected_incarnation: "owner".into(),
        };
        operation.validate().unwrap();
        let command = remote_command(&endpoint(), &operation);
        assert!(command.contains("'focus-target'"));
        assert!(command.contains("'--expected-incarnation=owner'"));
        assert!(command.contains("--target="));
        let acknowledgement = json!({"id":operation.request_id(), "result":{
            "type":"runtime_focused", "incarnation":"owner", "target":target
        }});
        let check = |value: &Value| {
            validation::response(
                &endpoint(),
                &operation,
                ExitStatus::from_raw(0),
                &serde_json::to_vec(value).unwrap(),
                b"",
            )
        };
        check(&acknowledgement).unwrap();
        for pointer in [
            "/result/incarnation",
            "/result/target/workspace_id",
            "/result/target/tab_id",
            "/result/target/pane_id",
            "/result/target/terminal_id",
            "/result/target/expected_runtime_generation",
            "/result/target/kind",
        ] {
            let mut invalid = acknowledgement.clone();
            *invalid.pointer_mut(pointer).unwrap() = json!("changed");
            assert!(check(&invalid).is_err(), "{pointer}");
        }
        let mut invalid = acknowledgement;
        invalid["result"]["target"]["extra"] = json!(true);
        assert!(check(&invalid).is_err());
        assert_eq!(
            operation
                .after_spawn(ControlError::new("remote_io", "lost ack"))
                .code,
            "remote_outcome_unknown"
        );
    }

    fn reply_script(value: &Value) -> String {
        format!("printf '%s' {}", quote(&value.to_string()))
    }

    #[test]
    fn discovery_local_bin_dispatches_describe_focus_and_bridge_once() {
        for (operation, bridge) in [
            (ControlOperation::Describe, false),
            (focus(), false),
            (ControlOperation::Describe, true),
        ] {
            let fixture = Fixture::new();
            let reply = if matches!(operation, ControlOperation::FocusWorkspace { .. }) {
                acknowledgement(&operation)
            } else {
                describe()
            };
            let assert_cleared = REMOTE_ENV_KEYS
                .iter()
                .map(|key| format!("[ -z \"${{{key}+x}}\" ] || exit 9\n"))
                .collect::<String>();
            fixture.executable(
                "home ' ; $literal/.local/bin/kitsune",
                &format!(
                    "{assert_cleared}printf 'dispatch\\n' >> calls\nprintf '%s\\n' \"$@\" > argv\n{}",
                    reply_script(&reply)
                ),
            );
            let command = fixture.remote("kitsune", &operation, bridge);
            assert_eq!(fixture.run_remote(command, &operation).unwrap(), reply);
            assert_eq!(
                fs::read_to_string(fixture.root.join("calls")).unwrap(),
                "dispatch\n"
            );
            assert_eq!(
                fs::read_to_string(fixture.root.join("ssh-calls")).unwrap(),
                "ssh\n"
            );
            let expected = if bridge {
                vec!["--session=named-session".into(), "client-bridge".into()]
            } else {
                match operation {
                    ControlOperation::FocusTarget { .. } => unreachable!("legacy fixture"),
                    ControlOperation::Describe => vec![
                        "--session=named-session".into(),
                        "api".into(),
                        "describe".into(),
                    ],
                    ControlOperation::FocusWorkspace {
                        workspace_id,
                        expected_incarnation,
                    } => vec![
                        "--session=named-session".into(),
                        "api".into(),
                        "focus-workspace".into(),
                        format!("--expected-incarnation={expected_incarnation}"),
                        "--".into(),
                        workspace_id,
                    ],
                }
            };
            assert_eq!(
                fs::read_to_string(fixture.root.join("argv")).unwrap(),
                format!("{}\n", expected.join("\n"))
            );
        }
    }

    #[test]
    fn discovery_path_precedence_skips_nonexecutable_files_and_directories() {
        let fixture = Fixture::new();
        fixture.executable("home ' ; $literal/.local/bin/kitsune", "exit 91");
        fs::create_dir_all(fixture.root.join("directory/kitsune")).unwrap();
        let nonexec = fixture.executable("nonexec/kitsune", "exit 92");
        fs::set_permissions(nonexec, fs::Permissions::from_mode(0o600)).unwrap();
        fixture.executable("first ' ; $literal/kitsune", &reply_script(&describe()));
        fixture.executable("second/kitsune", "exit 93");
        let operation = ControlOperation::Describe;
        let mut command = fixture.remote("kitsune", &operation, false);
        let path = std::env::join_paths(
            [
                "directory",
                "nonexec",
                "first ' ; $literal",
                "second",
                "path",
            ]
            .map(|path| fixture.root.join(path)),
        )
        .unwrap();
        command.env("PATH", path);
        assert_eq!(fixture.run_remote(command, &operation).unwrap(), describe());
        assert_eq!(
            fs::read_to_string(fixture.root.join("ssh-calls")).unwrap(),
            "ssh\n"
        );
    }

    #[test]
    fn discovery_preserves_empty_relative_and_literal_path_components() {
        for (directory, path) in [
            (".", ":path"),
            (".", "path:"),
            (".", "path::missing"),
            ("relative", "relative:path"),
            ("-relative", "-relative:path"),
            ("literal*[?] ' ; $HOME", "literal*[?] ' ; $HOME:path"),
        ] {
            let fixture = Fixture::new();
            fixture.executable(&format!("{directory}/kitsune"), &reply_script(&describe()));
            fixture.executable("home ' ; $literal/.local/bin/kitsune", "exit 91");
            let operation = ControlOperation::Describe;
            let mut command = fixture.remote("kitsune", &operation, false);
            command.env("PATH", path);
            assert_eq!(
                fixture.run_remote(command, &operation).unwrap(),
                describe(),
                "PATH={path}"
            );
            assert_eq!(
                fs::read_to_string(fixture.root.join("ssh-calls")).unwrap(),
                "ssh\n"
            );
        }
    }

    #[test]
    fn discovery_home_local_precedes_home_nix_profile() {
        let fixture = Fixture::new();
        let local = fixture.executable(
            "home ' ; $literal/.local/bin/kitsune",
            &reply_script(&describe()),
        );
        let operation = ControlOperation::Describe;
        // Redirect every system fallback ahead of the user profile inside the
        // fixture, so neither this test nor its ordering depends on host installs.
        let base = fixture.remote("kitsune", &operation, false);
        let mut argv = remote_prefix(&endpoint());
        let resolver = argv
            .iter_mut()
            .find(|arg| arg.starts_with("remaining="))
            .unwrap();
        for prefix in ["/home/linuxbrew/", "/opt/homebrew/", "/usr/local/"] {
            let isolated = fixture
                .root
                .join("absent")
                .join(prefix.trim_start_matches('/'));
            *resolver = resolver.replace(prefix, &quote(isolated.to_str().unwrap()));
        }
        fixture.executable("home ' ; $literal/.nix-profile/bin/kitsune", "exit 93");
        argv.extend(["api".into(), "describe".into()]);
        let mut command = fixture.shell(&quoted_command(&argv));
        command.env_clear();
        for (key, value) in base.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        assert_eq!(fixture.run_remote(command, &operation).unwrap(), describe());
        fs::remove_file(local).unwrap();
        fixture.executable(
            "home ' ; $literal/.nix-profile/bin/kitsune",
            &reply_script(&describe()),
        );
        let mut command = fixture.shell(&quoted_command(&argv));
        command.env_clear();
        for (key, value) in base.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        assert_eq!(fixture.run_remote(command, &operation).unwrap(), describe());
    }

    #[test]
    fn discovery_never_retries_failed_selected_focus_or_bridge() {
        for bridge in [false, true] {
            let fixture = Fixture::new();
            fixture.executable("path/kitsune", "printf 'selected\\n' >> calls; exit 42");
            fixture.executable(
                "home ' ; $literal/.local/bin/kitsune",
                "printf 'fallback\\n' >> calls; exit 43",
            );
            let operation = focus();
            let command = fixture.remote("kitsune", &operation, bridge);
            assert_eq!(
                fixture.run_remote(command, &operation).unwrap_err().code,
                "remote_outcome_unknown"
            );
            assert_eq!(
                fs::read_to_string(fixture.root.join("calls")).unwrap(),
                "selected\n"
            );
            assert_eq!(
                fs::read_to_string(fixture.root.join("ssh-calls")).unwrap(),
                "ssh\n"
            );
        }
    }

    #[test]
    fn discovery_never_falls_back_after_selected_executable_cannot_start() {
        for bridge in [false, true] {
            let fixture = Fixture::new();
            let selected = fixture.executable("path/kitsune", "exit 42");
            // It passes -f/-x, but exec fails before an interpreter can run it.
            fs::write(
                selected,
                format!(
                    "#!{}\nexit 42\n",
                    fixture.root.join("absent-interpreter").display()
                ),
            )
            .unwrap();
            fixture.executable(
                "home ' ; $literal/.local/bin/kitsune",
                "printf 'fallback\\n' >> fallback-calls; exit 43",
            );
            let operation = focus();
            let command = fixture.remote("kitsune", &operation, bridge);
            assert_eq!(
                fixture.run_remote(command, &operation).unwrap_err().code,
                "remote_outcome_unknown"
            );
            assert!(!fixture.root.join("fallback-calls").exists());
            assert_eq!(
                fs::read_to_string(fixture.root.join("ssh-calls")).unwrap(),
                "ssh\n"
            );
        }
    }

    #[test]
    fn explicit_binary_is_literal_without_discovery_or_expansion() {
        for name in ["literal ' ; $(id) $HOME binary", "~/$HOME/kitsune"] {
            let fixture = Fixture::new();
            let binary = fixture.executable(name, &reply_script(&describe()));
            fixture.executable(
                "path/kitsune",
                "printf 'unexpected\n' >> fallback-calls; exit 94",
            );
            let operation = ControlOperation::Describe;
            let binary = if name.starts_with('~') {
                // Include a slash so env executes this exact relative pathname.
                name
            } else {
                binary.to_str().unwrap()
            };
            let command = fixture.remote(binary, &operation, false);
            assert_eq!(fixture.run_remote(command, &operation).unwrap(), describe());
            let missing = format!("{binary}.missing");
            let command = fixture.remote(&missing, &operation, false);
            assert_eq!(
                fixture.run_remote(command, &operation).unwrap_err().code,
                "remote_execution_failed"
            );
            assert!(!fixture.root.join("fallback-calls").exists());
        }
    }

    #[test]
    fn discovery_missing_binary_is_silent_bounded_and_guards_unset_home_and_user() {
        let fixture = Fixture::new();
        let operation = ControlOperation::Describe;
        let base = fixture.remote("kitsune", &operation, false);
        let mut argv = remote_prefix(&endpoint());
        let resolver = argv
            .iter_mut()
            .find(|arg| arg.starts_with("remaining="))
            .unwrap();
        // Keep this negative test independent of any system-wide installation.
        // Other discovery tests execute the unmodified generated SSH command.
        for prefix in [
            "/home/linuxbrew/",
            "/opt/homebrew/",
            "/usr/local/",
            "/etc/profiles/",
            "/nix/var/",
            "/run/current-system/",
        ] {
            let isolated = fixture
                .root
                .join("absent")
                .join(prefix.trim_start_matches('/'));
            *resolver = resolver.replace(prefix, &quote(isolated.to_str().unwrap()));
        }
        argv.extend(["api".into(), "describe".into()]);
        let remote = quoted_command(&argv);
        for unset in [false, true] {
            let args: Vec<_> = base
                .get_args()
                .map(|s| s.to_str().unwrap().to_owned())
                .collect();
            let mut ssh_args = args[..args.len() - 1].to_vec();
            ssh_args.push(remote.clone());
            // Check raw exit/streams, then let the bounded runner validate its
            // usual fixture response. No unbounded Command::output is needed.
            let script = format!(
                "{} {} > missing-out 2> missing-err\nstatus=$?\n[ \"$status\" -eq 127 ] && [ ! -s missing-out ] || exit 95\n{}",
                quote(base.get_program().to_str().unwrap()),
                quoted_command(&ssh_args),
                reply_script(&describe())
            );
            let mut wrapper = fixture.shell(&script);
            wrapper.env_clear();
            for (key, value) in base.get_envs() {
                if let Some(value) = value {
                    wrapper.env(key, value);
                }
            }
            if unset {
                wrapper.env_remove("HOME").env_remove("USER");
            }
            assert_eq!(fixture.run_remote(wrapper, &operation).unwrap(), describe());
            let stderr = fs::read_to_string(fixture.root.join("missing-err")).unwrap();
            assert!(
                stderr.contains("remote executable not found in PATH or known install locations")
            );
            assert!(stderr.contains("explicit remote binary path"));
            assert!(stderr.len() < 256);
        }
    }

    #[test]
    fn describe_accepts_contract_one_with_different_build_and_protocol() {
        let response = describe();
        assert_eq!(validate(&response).unwrap(), response);
        let fixture = Fixture::new();
        assert_eq!(
            fixture
                .run(&reply_script(&response), &ControlOperation::Describe)
                .unwrap(),
            response
        );
        let mut empty = response.clone();
        empty["result"]["runtime"]["workspaces"] = json!([]);
        empty["result"]["runtime"]["focused_workspace_id"] = Value::Null;
        assert!(validate(&empty).is_ok());
    }

    #[test]
    fn optional_input_fence_requires_its_stream_control_and_embedded_dependencies() {
        let mut response = describe();
        assert!(validate(&response).is_ok());
        response["result"]["runtime"]["attachment_input_fence"] = json!({"version":1});
        assert!(validate(&response).is_err());
        for capability in [
            "attachment_control",
            "attachment_stream",
            "embedded_attachment",
        ] {
            response["result"]["runtime"][capability] = json!({"version":1});
        }
        assert!(validate(&response).is_ok());
        response["result"]["runtime"]["attachment_input_fence"] = json!({"version":99});
        assert!(
            validate(&response).is_ok(),
            "unknown optional versions are not local wire negotiation"
        );
        response["result"]["runtime"]["attachment_input_fence"] = json!({"version":"1"});
        assert!(validate(&response).is_err());
    }

    #[test]
    fn strict_parser_rejects_duplicate_keys_at_every_depth_and_trailing_documents() {
        for bytes in [
            r#"{"id":"cli:api:describe","id":"cli:api:describe","result":{}}"#,
            r#"{"id":"cli:api:describe","result":{"type":"runtime_description","type":"runtime_description"}}"#,
            r#"{"id":"cli:api:describe","result":{},"unknown":[{"nested":{"a":1,"a":2}}]}"#,
            r#"{"id":"cli:api:describe","result":{}} {}"#,
            r#"{"id":"cli:api:describe","result":{}} warning"#,
            "[]",
            "null",
            "true",
            "42",
            "\"string\"",
            "not JSON",
            "",
        ] {
            assert!(
                validation::response(
                    &endpoint(),
                    &ControlOperation::Describe,
                    ExitStatus::from_raw(0),
                    bytes.as_bytes(),
                    b""
                )
                .is_err(),
                "{bytes}"
            );
        }
        let bytes = format!(" \n{}\n\t", describe());
        assert!(validation::response(
            &endpoint(),
            &ControlOperation::Describe,
            ExitStatus::from_raw(0),
            bytes.as_bytes(),
            b""
        )
        .is_ok());
    }

    #[test]
    fn strict_parser_bounds_unknown_field_strings_keys_and_nesting() {
        let envelope = describe().to_string();
        let root = envelope.strip_suffix('}').unwrap();
        let validate_unknown = |fragment: &str| {
            let bytes = format!("{root},\"unknown\":{fragment}}}");
            validation::response(
                &endpoint(),
                &ControlOperation::Describe,
                ExitStatus::from_raw(0),
                bytes.as_bytes(),
                b"",
            )
        };
        for length in [4096, 4097] {
            let text = "x".repeat(length);
            for fragment in [
                format!(r#"{{"nested":[{{"value":"{text}"}}]}}"#),
                format!(r#"{{"nested":[{{"{text}":null}}]}}"#),
            ] {
                let result = validate_unknown(&fragment);
                if length == 4096 {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(result.unwrap_err().code, "remote_invalid_response");
                }
            }
        }
        for depth in [16, 256] {
            for fragment in [
                format!("{}null{}", "[".repeat(depth), "]".repeat(depth)),
                format!("{}null{}", "{\"nested\":".repeat(depth), "}".repeat(depth)),
            ] {
                let result = validate_unknown(&fragment);
                if depth == 16 {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(result.unwrap_err().code, "remote_invalid_response");
                }
            }
        }
    }

    #[test]
    fn validated_api_rejection_survives_cancellation_or_deadline_at_completion() {
        for operation in [ControlOperation::Describe, focus()] {
            let error = json!({
                "id": operation.request_id(),
                "error": {"code": "stale_runtime", "message": "owner changed"}
            });
            for late_cancellation in [true, false] {
                let cancelled = AtomicBool::new(false);
                let started = Instant::now();
                let value = validation::response(
                    &endpoint(),
                    &operation,
                    ExitStatus::from_raw(1 << 8),
                    b"",
                    &serde_json::to_vec(&error).unwrap(),
                )
                .unwrap();
                // Change the boundary state only after validation has completed.
                // Zero budget makes expiry deterministic without sleeps or races.
                let budget = if late_cancellation {
                    cancelled.store(true, Ordering::Relaxed);
                    Duration::MAX
                } else {
                    Duration::ZERO
                };
                let expected_code = if late_cancellation {
                    "remote_cancelled"
                } else {
                    "remote_deadline"
                };
                assert_eq!(
                    check_execution(&cancelled, started, budget)
                        .unwrap_err()
                        .code,
                    expected_code
                );
                let completed = complete_response(value, &cancelled, started, budget)
                    .map_err(|error| operation.after_spawn(error));
                assert_eq!(completed.unwrap(), error);
            }
        }
    }

    #[test]
    fn successful_completion_retains_conservative_late_cancellation_and_deadline_checks() {
        let operation = focus();
        let value = validation::response(
            &endpoint(),
            &operation,
            ExitStatus::from_raw(0),
            &serde_json::to_vec(&acknowledgement(&operation)).unwrap(),
            b"",
        )
        .unwrap();
        for (cancelled, budget) in [(true, Duration::MAX), (false, Duration::ZERO)] {
            let error = complete_response(
                value.clone(),
                &AtomicBool::new(cancelled),
                Instant::now(),
                budget,
            )
            .map_err(|error| operation.after_spawn(error))
            .unwrap_err();
            assert_eq!(error.code, "remote_outcome_unknown");
        }
    }

    #[test]
    fn envelope_identity_kind_type_and_exclusive_result_are_required() {
        let original = describe();
        for (pointer, value) in [
            ("/id", json!("wrong")),
            ("/id", json!(1)),
            ("/result/type", json!("pong")),
            ("/result", Value::Null),
            ("/result/runtime/session", json!("default")),
            ("/result/runtime/session", json!(1)),
            ("/result/runtime/protocol", json!("1")),
            ("/result/runtime/runtime_control/version", json!(2)),
            ("/result/runtime/incarnation", json!("")),
            ("/result/runtime/workspaces/0/label", json!(1)),
            (
                "/result/runtime/workspaces/0/worktree/is_linked_worktree",
                json!("true"),
            ),
            ("/result/runtime/workspaces/0/tokens/role", json!(1)),
            (
                "/result/runtime/focused_workspace_id",
                json!("not-in-inventory"),
            ),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(validate(&changed).is_err(), "accepted {pointer}");
        }
        let mut changed = original.clone();
        changed["error"] = Value::Null;
        assert!(validate(&changed).is_err());
        let mut changed = original;
        changed["result"]["runtime"]
            .as_object_mut()
            .unwrap()
            .remove("focused_workspace_id");
        assert!(validate(&changed).is_err());
    }

    #[test]
    fn structural_caps_are_rejected_without_truncation() {
        let original = describe();
        for pointer in [
            "/result/runtime/incarnation",
            "/result/runtime/version",
            "/result/runtime/workspaces/0/workspace_id",
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("x".repeat(257));
            assert!(validate(&changed).is_err(), "{pointer}");
        }
        for pointer in [
            "/result/runtime/workspaces/0/label",
            "/result/runtime/workspaces/0/git_branch",
            "/result/runtime/workspaces/0/worktree/repo_key",
            "/result/runtime/workspaces/0/worktree/repo_name",
            "/result/runtime/workspaces/0/worktree/repo_root",
            "/result/runtime/workspaces/0/worktree/checkout_path",
            "/result/runtime/workspaces/0/tokens/role",
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("x".repeat(4097));
            assert!(validate(&changed).is_err(), "{pointer}");
        }
        let mut changed = original.clone();
        changed["result"]["runtime"]["workspaces"] = json!([
            original["result"]["runtime"]["workspaces"][0].clone(),
            original["result"]["runtime"]["workspaces"][0].clone()
        ]);
        assert!(validate(&changed).is_err());
        let mut changed = original.clone();
        let workspaces = (0..1024)
            .map(|index| json!({"workspace_id": format!("id-{index}"), "label": ""}))
            .collect::<Vec<_>>();
        changed["result"]["runtime"]["workspaces"] = json!(workspaces);
        changed["result"]["runtime"]["focused_workspace_id"] = Value::Null;
        assert!(validate(&changed).is_ok());
        changed["result"]["runtime"]["workspaces"]
            .as_array_mut()
            .unwrap()
            .push(json!({"workspace_id":"one-too-many", "label":""}));
        assert!(validate(&changed).is_err());
        let mut changed = original;
        let tokens = (0..64)
            .map(|index| (format!("key-{index}"), json!("value")))
            .collect::<serde_json::Map<_, _>>();
        changed["result"]["runtime"]["workspaces"][0]["tokens"] = Value::Object(tokens);
        assert!(validate(&changed).is_ok());
        changed["result"]["runtime"]["workspaces"][0]["tokens"]["extra"] = json!("value");
        assert!(validate(&changed).is_err());
        changed["result"]["runtime"]["workspaces"][0]["tokens"] =
            json!({("x".repeat(257)): "value"});
        assert!(validate(&changed).is_err());
    }

    #[test]
    fn exit_and_stream_pairing_never_salvage_warnings_or_json_noise() {
        let fixture = Fixture::new();
        let reply = reply_script(&describe());
        for script in [
            format!("{reply}; printf warning >&2"),
            format!("{reply}; exit 1"),
            format!("{reply} >&2"),
            format!("{reply}; exit 255"),
            format!("{reply}; printf noise"),
            format!("{reply}; {reply}"),
            "printf 'Permission denied\\033[31m\\n' >&2; exit 255".into(),
            "kill -KILL $$".into(),
        ] {
            assert!(
                fixture.run(&script, &ControlOperation::Describe).is_err(),
                "{script}"
            );
            assert_eq!(
                fixture.run(&script, &focus()).unwrap_err().code,
                "remote_outcome_unknown"
            );
        }
    }

    #[test]
    fn api_errors_are_returned_raw_only_when_fully_validated() {
        let fixture = Fixture::new();
        for operation in [ControlOperation::Describe, focus()] {
            let error = json!({"id":operation.request_id(), "error":{"code":"stale_runtime", "message":"owner changed"}});
            let script = format!("{} >&2; exit 1", reply_script(&error));
            assert_eq!(fixture.run(&script, &operation).unwrap(), error);
            for malformed in [
                json!({"id":operation.request_id(), "error":{"code":"", "message":"bad"}}),
                json!({"id":operation.request_id(), "error":{"code":"x".repeat(257), "message":"bad"}}),
                json!({"id":operation.request_id(), "error":{"code":"bad", "message":"x".repeat(4097)}}),
                json!({"id":operation.request_id(), "error":{"code":true, "message":"bad"}}),
                json!({"id":operation.request_id(), "error":{"code":"bad"}}),
                json!({"id":"wrong", "error":{"code":"bad", "message":"bad"}}),
                json!({"id":operation.request_id(), "result":{}, "error":{"code":"bad", "message":"bad"}}),
            ] {
                let result = fixture.run(
                    &format!("{} >&2; exit 1", reply_script(&malformed)),
                    &operation,
                );
                assert!(result.is_err());
                if matches!(operation, ControlOperation::FocusWorkspace { .. }) {
                    assert_eq!(result.unwrap_err().code, "remote_outcome_unknown");
                }
            }
        }
    }

    #[test]
    fn focus_acknowledgement_requires_exact_fence_and_workspace() {
        let fixture = Fixture::new();
        let operation = focus();
        let ack = acknowledgement(&operation);
        assert_eq!(fixture.run(&reply_script(&ack), &operation).unwrap(), ack);
        for pointer in [
            "/id",
            "/result/type",
            "/result/workspace_id",
            "/result/incarnation",
        ] {
            let mut changed = ack.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("wrong");
            assert_eq!(
                fixture
                    .run(&reply_script(&changed), &operation)
                    .unwrap_err()
                    .code,
                "remote_outcome_unknown"
            );
        }
    }

    #[test]
    fn shell_quote_roundtrip_and_remote_environment_clearing() {
        let fixture = Fixture::new();
        let program = fixture.root.join("bin ' ; $HOME");
        let operation = focus();
        let reply = acknowledgement(&operation);
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > argv\nfor key in {}; do eval \"present=\\${{${{key}}+yes}}\"; [ -z \"$present\" ] || exit 8; done\n{}\n",
            REMOTE_ENV_KEYS.join(" "), reply_script(&reply)
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = Endpoint::new(
            "test-host".into(),
            "named-session".into(),
            program.to_str().unwrap().into(),
        )
        .unwrap();
        let remote = remote_command(&endpoint, &operation);
        // Model inherited remote routing inside the fake SSH shell, after the
        // local runner has sanitized its own environment.
        let exports = REMOTE_ENV_KEYS
            .iter()
            .map(|key| format!("export {key}=wrong; "))
            .collect::<String>();
        let command = fixture.shell(&format!("{exports}{remote}"));
        assert_eq!(
            run(
                command,
                &endpoint,
                &operation,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                crate::platform::nonblocking_child_pipes
            )
            .unwrap(),
            reply
        );
        let captured = fs::read_to_string(fixture.root.join("argv")).unwrap();
        let mut expected = vec![
            "--session=named-session".to_owned(),
            "api".into(),
            "focus-workspace".into(),
        ];
        let ControlOperation::FocusWorkspace {
            workspace_id,
            expected_incarnation,
        } = operation
        else {
            unreachable!()
        };
        expected.extend([
            format!("--expected-incarnation={expected_incarnation}"),
            "--".into(),
            workspace_id,
        ]);
        assert_eq!(captured, format!("{}\n", expected.join("\n")));
    }

    #[test]
    fn local_environment_removes_all_kitsune_overrides_but_retains_ssh_essentials() {
        let fixture = Fixture::new();
        let reply = describe();
        let mut command = fixture.shell(&format!(
            "[ -z \"${{KITSUNE_TEST_ROUTE+x}}\" ] && [ -z \"${{KITSUNE_SOCKET_PATH+x}}\" ] && [ \"$SSH_AUTH_SOCK\" = fixture-agent ] && [ \"$HOME\" = fixture-home ] && [ -n \"$PATH\" ] || exit 9; {}",
            reply_script(&reply)
        ));
        command
            .env("KITSUNE_TEST_ROUTE", "wrong")
            .env("KITSUNE_SOCKET_PATH", "wrong")
            .env("SSH_AUTH_SOCK", "fixture-agent")
            .env("HOME", "fixture-home");
        assert_eq!(
            run(
                command,
                &endpoint(),
                &ControlOperation::Describe,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                crate::platform::nonblocking_child_pipes
            )
            .unwrap(),
            reply
        );
    }

    #[test]
    fn deadline_covers_eof_before_exit_and_exit_before_descendant_eof() {
        let fixture = Fixture::new();
        for script in [
            "exec 1>&- 2>&-; sleep 30",
            "sleep 30 & exit 0",
            "sleep 30 >&2 & exit 0",
        ] {
            let start = Instant::now();
            let result = run(
                fixture.shell(script),
                &endpoint(),
                &ControlOperation::Describe,
                &AtomicBool::new(false),
                start,
                Duration::from_millis(80),
                crate::platform::nonblocking_child_pipes,
            );
            assert_eq!(result.unwrap_err().code, "remote_deadline");
            assert!(start.elapsed() < Duration::from_secs(3));
        }
    }

    #[test]
    fn floods_are_bounded_and_do_not_starve_the_other_stream_or_deadline() {
        let fixture = Fixture::new();
        for script in [
            "while :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; done",
            "while :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; done",
            "(while :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'; done) & while :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; done",
        ] {
            let start = Instant::now();
            let result = fixture.run(script, &ControlOperation::Describe).unwrap_err();
            assert!(matches!(result.code, "remote_output_limit" | "remote_deadline"));
            assert!(start.elapsed() < Duration::from_secs(4));
        }
        // Stdout remains open and intermittently readable; stderr must still hit
        // its independent cap rather than waiting for stdout EOF.
        let script = "(while :; do printf x; sleep 1; done) & while :; do printf 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2; done";
        assert_eq!(
            fixture
                .run(script, &ControlOperation::Describe)
                .unwrap_err()
                .code,
            "remote_output_limit"
        );
        let result = run(
            fixture.shell("while :; do printf x; done"),
            &endpoint(),
            &ControlOperation::Describe,
            &AtomicBool::new(false),
            Instant::now(),
            Duration::from_millis(1),
            crate::platform::nonblocking_child_pipes,
        )
        .unwrap_err();
        assert!(matches!(
            result.code,
            "remote_deadline" | "remote_output_limit"
        ));
    }

    #[test]
    fn cancellation_is_known_before_spawn_and_unknown_for_spawned_focus() {
        let fixture = Fixture::new();
        let cancelled = AtomicBool::new(true);
        let error = run(
            fixture.shell("printf should-not-run > marker"),
            &endpoint(),
            &focus(),
            &cancelled,
            Instant::now(),
            Duration::from_secs(2),
            crate::platform::nonblocking_child_pipes,
        )
        .unwrap_err();
        assert_eq!(error.code, "remote_cancelled");
        assert!(!fixture.root.join("marker").exists());
        for (index, operation) in [ControlOperation::Describe, focus()]
            .into_iter()
            .enumerate()
        {
            let cancelled = AtomicBool::new(false);
            let marker = fixture.root.join(format!("started-{index}"));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let until = Instant::now() + Duration::from_secs(1);
                    while !marker.exists() && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    cancelled.store(true, Ordering::Relaxed);
                });
                let error = run(
                    fixture.shell(&format!(
                        "printf started > {}; sleep 30",
                        quote(marker.to_str().unwrap())
                    )),
                    &endpoint(),
                    &operation,
                    &cancelled,
                    Instant::now(),
                    Duration::from_secs(2),
                    crate::platform::nonblocking_child_pipes,
                )
                .unwrap_err();
                assert!(marker.exists());
                let expected = if matches!(operation, ControlOperation::Describe) {
                    "remote_cancelled"
                } else {
                    "remote_outcome_unknown"
                };
                assert_eq!(error.code, expected);
            });
        }
        let mut missing = Command::new(fixture.root.join("does-not-exist"));
        missing.env("KITSUNE_IGNORED", "wrong");
        assert_eq!(
            run(
                missing,
                &endpoint(),
                &focus(),
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                crate::platform::nonblocking_child_pipes
            )
            .unwrap_err()
            .code,
            "remote_spawn_failed"
        );
    }

    #[test]
    fn setup_failure_and_process_guard_kill_group_and_reap_direct_child() {
        let fixture = Fixture::new();
        fn fail_setup(
            _: &std::process::ChildStdout,
            _: &std::process::ChildStderr,
        ) -> io::Result<()> {
            Err(io::Error::other("injected pipe setup failure"))
        }
        assert_eq!(
            run(
                fixture.shell("sleep 30"),
                &endpoint(),
                &ControlOperation::Describe,
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                fail_setup
            )
            .unwrap_err()
            .code,
            "remote_io"
        );
        assert_eq!(
            run(
                fixture.shell("sleep 30"),
                &endpoint(),
                &focus(),
                &AtomicBool::new(false),
                Instant::now(),
                Duration::from_secs(2),
                fail_setup
            )
            .unwrap_err()
            .code,
            "remote_outcome_unknown"
        );
        let mut command = fixture.shell("sleep 30 & printf '%s' $! > descendant; wait");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let process = crate::platform::OwnedProcessGroup::spawn(&mut command).unwrap();
        let pid = process.child.id();
        let until = Instant::now() + Duration::from_secs(2);
        while !fixture.root.join("descendant").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(fixture.root.join("descendant").exists());
        drop(process);
        // SAFETY: pid is the owned direct child. ECHILD proves the guard reaped it.
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        // The descendant is killed with the group; it must not complete a delayed
        // write after the runner's direct child has already exited.
        let start = Instant::now();
        let result = run(
            fixture.shell("(sleep 1; printf leaked > leaked) & exit 0"),
            &endpoint(),
            &ControlOperation::Describe,
            &AtomicBool::new(false),
            start,
            Duration::from_millis(80),
            crate::platform::nonblocking_child_pipes,
        );
        assert_eq!(result.unwrap_err().code, "remote_deadline");
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!fixture.root.join("leaked").exists());
        let reply = describe();
        let script = format!(
            "{}; (exec 1>&- 2>&-; sleep 1; printf leaked > success-leak) & exit 0",
            reply_script(&reply)
        );
        assert_eq!(
            fixture.run(&script, &ControlOperation::Describe).unwrap(),
            reply
        );
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!fixture.root.join("success-leak").exists());
    }

    #[test]
    fn exit_observation_keeps_the_leader_unreaped_until_group_cleanup() {
        let fixture = Fixture::new();
        let mut command = fixture.shell("exit 0");
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut process = crate::platform::OwnedProcessGroup::spawn(&mut command).unwrap();
        let pid = process.child.id();
        let until = Instant::now() + Duration::from_secs(2);
        while !process.has_exited().unwrap() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(process.has_exited().unwrap());
        // A second WNOWAIT observation still sees the unreaped child.
        assert!(process.has_exited().unwrap());
        assert!(process.finish().unwrap().success());
        drop(process);
        // SAFETY: pid is our direct child, which finish must have reaped.
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
}
