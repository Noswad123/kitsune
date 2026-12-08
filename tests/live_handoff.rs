mod support;

// This producer deliberately does not use the current HandoffManifest serializer:
// old, already-running stable servers cannot acquire new routing fields.
#[test]
fn historical_v1_stable_default_handoff_preserves_routing_with_independent_dev_server() {
    stable_handoff_fixture(None, false, false, false);
}

#[test]
fn historical_v1_stable_named_handoff_preserves_routing_with_independent_dev_server() {
    stable_handoff_fixture(Some("work"), false, false, false);
}

#[test]
fn historical_v1_custom_sockets_preserve_source_routing_with_independent_dev_server() {
    for name in [None, Some("work")] {
        stable_handoff_fixture(name, true, false, false);
        stable_handoff_fixture(name, false, true, false);
    }
}

#[test]
fn explicit_v1_routes_preserve_cross_profile_default_named_and_custom_handoffs() {
    for name in [None, Some("work")] {
        stable_handoff_fixture(name, false, false, true);
        stable_handoff_fixture(name, true, false, true);
        stable_handoff_fixture(name, false, true, true);
    }
}

fn stable_handoff_fixture(
    session: Option<&str>,
    custom_api: bool,
    custom_client: bool,
    explicit: bool,
) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    let _lock = test_lock();
    assert!(
        std::env::var_os("TMPDIR").is_some(),
        "runner must supply a short disk-backed TMPDIR"
    );
    let mut fixture = HistoricalHandoffFixture::new();
    let stable_root = fixture.root.join("c/kitsune");
    let stable = session.map_or(stable_root.clone(), |name| {
        stable_root.join("sessions").join(name)
    });
    fs::create_dir_all(&stable).unwrap();
    fs::set_permissions(&stable, fs::Permissions::from_mode(0o700)).unwrap();
    let config_path = if explicit || custom_api || custom_client {
        fixture.root.join("source.toml")
    } else {
        stable_root.join("config.toml")
    };
    let dev = fixture.root.join("c/kitsune-dev");
    let config = "onboarding=false\n[terminal]\ndefault_shell='/bin/false'\nshell_mode='non_login'\n[integrations]\nsources=[]\n";
    for dir in [&stable_root, &dev] {
        fs::write(dir.join("config.toml"), config).unwrap();
    }
    fs::write(&config_path, config).unwrap();
    for dir in [&stable, &dev] {
        fs::write(
            dir.join("session.json"),
            r#"{"version":3,"workspaces":[],"active":null,"selected":0,"sidebar_width":37}"#,
        )
        .unwrap();
    }
    let stable_api = if custom_api {
        fixture.root.join("custom.sock")
    } else {
        stable.join("kitsune.sock")
    };
    let stable_client = if custom_api {
        fixture.root.join("custom-client.sock")
    } else if custom_client {
        fixture.root.join("only-client.sock")
    } else {
        stable.join("kitsune-client.sock")
    };
    let dev_api = dev.join("kitsune.sock");
    let dev_client = dev.join("kitsune-client.sock");
    let private = stable.join(format!("kitsune-handoff-{}.sock", std::process::id()));
    assert!(
        private.as_os_str().as_encoded_bytes().len() < 104,
        "supply a shorter disk-backed TMPDIR: {private:?}"
    );

    // These listeners have the simulator's peer identity, but never accept or
    // answer API requests: the historical source is synchronously blocked here.
    let source_api = UnixListener::bind(&stable_api).unwrap();
    let source_client = UnixListener::bind(&stable_client).unwrap();
    let listener = UnixListener::bind(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();

    let dev_index = fixture.spawn(&[]);
    fixture.wait_api(&dev_api);
    fixture.wait_socket(&dev_client);
    let dev_owner = fixture.call(&dev_api, "runtime.describe")["result"]["runtime"].clone();
    assert!(dev_owner["incarnation"].as_str().is_some());
    let dev_socket_identity = [
        fs::metadata(&dev_api).unwrap().ino(),
        fs::metadata(&dev_client).unwrap().ino(),
    ];
    let dev_config = fs::read(dev.join("config.toml")).unwrap();
    let dev_session = fs::read(dev.join("session.json")).ok();
    let dev_log = wait_for_file_contains(
        &dev.join("kitsune-server.log"),
        "kitsune server started",
        Duration::from_secs(2),
    )
    .into_bytes();

    const TOKEN: &str = "historical-v1-test-token";
    let mut inherited = Vec::new();
    if custom_api || custom_client {
        inherited.push((
            "KITSUNE_CONFIG_PATH",
            config_path.to_str().unwrap().to_owned(),
        ));
    }
    if let Some(name) = session {
        inherited.push(("KITSUNE_SESSION", name.to_owned()));
    }
    if custom_api {
        inherited.push((
            "KITSUNE_SOCKET_PATH",
            stable_api.to_str().unwrap().to_owned(),
        ));
        // Historical API override precedence ignores a conflicting client env.
        inherited.push((
            "KITSUNE_CLIENT_SOCKET_PATH",
            fixture
                .root
                .join("ignored.sock")
                .to_str()
                .unwrap()
                .to_owned(),
        ));
    } else if custom_client {
        inherited.push((
            "KITSUNE_CLIENT_SOCKET_PATH",
            stable_client.to_str().unwrap().to_owned(),
        ));
    }
    // Explicit routing must not depend on the importer's inherited namespace or
    // socket choices. An empty environment would otherwise select the live dev.
    let importer_index = fixture.spawn_with_env(
        &["--handoff-import", private.to_str().unwrap(), TOKEN],
        if explicit { &[] } else { &inherited },
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break BufReader::new(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "importer did not connect");
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept historical handoff: {error}"),
        }
    };
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    historical_handoff_expect(&mut stream, TOKEN);
    // Literal historical v1 wire shape, routing ABSENT, valid empty v3 snapshot.
    // Empty panes means no SCM_RIGHTS byte is sent (historical send_fds behavior).
    let historical_manifest = r#"{"version":1,"source_version":"0.1.0","source_protocol":18,"expected_version":null,"expected_protocol":null,"snapshot":{"version":3,"workspaces":[],"active":null,"selected":0,"sidebar_width":41},"panes":[]}"#;
    if explicit {
        let mut manifest: serde_json::Value = serde_json::from_str(historical_manifest).unwrap();
        manifest["routing"] = serde_json::json!({
            "api_socket_path":stable_api, "client_socket_path":stable_client,
            "data_dir":stable, "normalized_session_name":session.unwrap_or("default"),
            "config_path":config_path,
        });
        writeln!(stream.get_mut(), "{manifest}").unwrap();
    } else {
        writeln!(stream.get_mut(), "{historical_manifest}").unwrap();
    }
    stream.get_mut().flush().unwrap();
    historical_handoff_expect(&mut stream, "validated");
    fs::remove_file(&private).unwrap();
    historical_handoff_expect(&mut stream, "restored");

    // Match old source timing: relinquish ONLY source public paths after restore.
    drop(source_api);
    drop(source_client);
    fs::remove_file(&stable_api).unwrap();
    fs::remove_file(&stable_client).unwrap();
    historical_handoff_expect(&mut stream, "ready");
    stream.get_mut().write_all(b"committed\n").unwrap();
    stream.get_mut().flush().unwrap();
    historical_handoff_expect(&mut stream, "owned");
    drop(stream);
    drop(listener);

    fixture.wait_api(&stable_api);
    fixture.wait_socket(&stable_client);
    assert!(fixture.children[importer_index]
        .try_wait()
        .unwrap()
        .is_none());
    let stable_owner = fixture.call(&stable_api, "runtime.describe")["result"]["runtime"].clone();
    assert_eq!(stable_owner["session"], session.unwrap_or("default"));
    assert_ne!(stable_owner["incarnation"], dev_owner["incarnation"]);
    let snapshot = fixture.call(&stable_api, "session.snapshot");
    assert_eq!(
        snapshot["result"]["snapshot"]["workspaces"],
        serde_json::json!([])
    );
    // A config reload must still read the stable file, never the dev config.
    fs::write(&config_path, "onboarding = [\n").unwrap();
    let reload = fixture.call(&stable_api, "server.reload_config");
    assert_eq!(reload["result"]["status"], "failed", "{reload}");
    fs::write(&config_path, config).unwrap();
    assert_ok(fixture.call(&stable_api, "server.reload_config"));
    assert_eq!(fs::read(&config_path).unwrap(), config.as_bytes());
    let stable_log = fs::read_to_string(stable.join("kitsune-server.log")).unwrap();
    assert!(stable_log.contains("handoff import server started"));

    // Ownership, endpoints and persisted dev state must not be merged or evicted.
    assert!(fixture.children[dev_index].try_wait().unwrap().is_none());
    assert_eq!(
        fixture.call(&dev_api, "runtime.describe")["result"]["runtime"],
        dev_owner
    );
    assert_eq!(
        fs::metadata(&dev_api).unwrap().ino(),
        dev_socket_identity[0]
    );
    assert_eq!(
        fs::metadata(&dev_client).unwrap().ino(),
        dev_socket_identity[1]
    );
    assert_eq!(fs::read(dev.join("config.toml")).unwrap(), dev_config);
    assert_eq!(fs::read(dev.join("session.json")).ok(), dev_session);
    assert_eq!(fs::read(dev.join("kitsune-server.log")).unwrap(), dev_log);

    // Empty-session persistence clears the owner's session rather than writing
    // an empty snapshot. Seed immediately before shutdown to observe its route.
    fs::write(stable.join("session.json"), b"source-owned-session").unwrap();
    assert_ok(fixture.call(&stable_api, "server.stop"));
    fixture.wait_exit(importer_index);
    assert!(!stable.join("session.json").exists());
    assert_eq!(fs::read(dev.join("session.json")).ok(), dev_session);
    // Source shutdown must not unlink either independently owned dev endpoint.
    assert_eq!(
        fixture.call(&dev_api, "runtime.describe")["result"]["runtime"],
        dev_owner
    );
    assert!(dev_client.exists());
    assert_ok(fixture.call(&dev_api, "server.stop"));
    fixture.wait_exit(dev_index);
}

fn historical_handoff_expect(stream: &mut BufReader<UnixStream>, expected: &str) {
    let mut line = String::new();
    let read = stream
        .read_line(&mut line)
        .unwrap_or_else(|error| panic!("historical v1 importer must report {expected:?}: {error}"));
    assert!(read > 0, "historical v1 importer closed before {expected:?}; baseline: debug importer waits five seconds on independent dev sockets instead of source sockets");
    assert_eq!(line, format!("{expected}\n"));
}

#[test]
fn handoff_routing_conflicts_fail_before_validated_without_releasing_source_or_dev() {
    use std::os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    };
    let _lock = test_lock();
    assert!(
        std::env::var_os("TMPDIR").is_some(),
        "runner must supply a short disk-backed TMPDIR"
    );
    let mut fixture = HistoricalHandoffFixture::new();
    let source = fixture.root.join("c/kitsune");
    fs::write(
        source.join("config.toml"),
        "onboarding=false\n[terminal]\ndefault_shell='/bin/false'\n[integrations]\nsources=[]\n",
    )
    .unwrap();
    let api = source.join("kitsune.sock");
    let client = source.join("kitsune-client.sock");
    let _api = UnixListener::bind(&api).unwrap();
    let _client = UnixListener::bind(&client).unwrap();
    let source_inodes = [
        fs::metadata(&api).unwrap().ino(),
        fs::metadata(&client).unwrap().ino(),
    ];
    let dev_api = fixture.root.join("c/kitsune-dev/kitsune.sock");
    let dev_client = fixture.root.join("c/kitsune-dev/kitsune-client.sock");
    let dev_index = fixture.spawn(&[]);
    fixture.wait_api(&dev_api);
    fixture.wait_socket(&dev_client);
    let dev_owner = fixture.call(&dev_api, "runtime.describe")["result"]["runtime"].clone();
    let dev_inodes = [
        fs::metadata(&dev_api).unwrap().ino(),
        fs::metadata(&dev_client).unwrap().ino(),
    ];
    let dev_log = wait_for_file_contains(
        &fixture.root.join("c/kitsune-dev/kitsune-server.log"),
        "kitsune server started",
        Duration::from_secs(2),
    );
    for case in [
        "lost-session",
        "aliased-endpoints",
        "unrelated-owner",
        "relative-config",
        "wrong-private-pid",
    ] {
        let filename = if case == "wrong-private-pid" {
            "kitsune-handoff-0.sock".to_owned()
        } else {
            format!("kitsune-handoff-{}.sock", std::process::id())
        };
        let private = source.join(filename);
        assert!(
            private.as_os_str().as_encoded_bytes().len() < 104,
            "supply a shorter disk-backed TMPDIR: {private:?}"
        );
        let listener = UnixListener::bind(&private).unwrap();
        listener.set_nonblocking(true).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
        let inherited = match case {
            "lost-session" => vec![("KITSUNE_SESSION", "lost".to_owned())],
            "unrelated-owner" => {
                vec![("KITSUNE_SOCKET_PATH", dev_api.to_str().unwrap().to_owned())]
            }
            _ => Vec::new(),
        };
        let index = fixture.spawn_with_env(
            &[
                "--handoff-import",
                private.to_str().unwrap(),
                "reject-token",
            ],
            &inherited,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break BufReader::new(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no import connection for {case}");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept {case}: {error}"),
            }
        };
        stream
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .get_ref()
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        if case != "wrong-private-pid" {
            historical_handoff_expect(&mut stream, "reject-token");
            let mut manifest = serde_json::json!({"version":1,"source_version":"historical","source_protocol":18,"expected_version":null,"expected_protocol":null,"snapshot":{"version":3,"workspaces":[],"active":null,"selected":0},"panes":[]});
            if matches!(case, "aliased-endpoints" | "relative-config") {
                manifest["routing"] = serde_json::json!({
                    "api_socket_path":api,
                    "client_socket_path":if case == "aliased-endpoints" { &api } else { &client },
                    "data_dir":source,"normalized_session_name":"default",
                    "config_path":if case == "relative-config" { PathBuf::from("relative.toml") } else { source.join("config.toml") },
                });
            }
            writeln!(stream.get_mut(), "{manifest}").unwrap();
            stream.get_mut().flush().unwrap();
        }
        let mut response = String::new();
        assert_eq!(
            stream.read_line(&mut response).unwrap(),
            0,
            "unsafe route was validated for {case}: {response:?}"
        );
        assert!(
            !fixture.wait_status(index).success(),
            "unsafe importer succeeded for {case}"
        );
        let reason =
            fs::read_to_string(fixture.root.join(format!("child-{index}.stderr"))).unwrap();
        assert!(
            reason.contains(if case == "wrong-private-pid" {
                "source peer PID"
            } else {
                "handoff routing:"
            }),
            "missing bounded rejection reason for {case}: {reason}"
        );
        assert_eq!(fs::metadata(&api).unwrap().ino(), source_inodes[0]);
        assert_eq!(fs::metadata(&client).unwrap().ino(), source_inodes[1]);
        assert_eq!(fs::metadata(&dev_api).unwrap().ino(), dev_inodes[0]);
        assert_eq!(fs::metadata(&dev_client).unwrap().ino(), dev_inodes[1]);
        assert_eq!(
            fixture.call(&dev_api, "runtime.describe")["result"]["runtime"],
            dev_owner
        );
        assert!(!source.join("kitsune-server.log").exists());
        assert_eq!(
            fs::read_to_string(fixture.root.join("c/kitsune-dev/kitsune-server.log")).unwrap(),
            dev_log
        );
        drop(stream);
        drop(listener);
        fs::remove_file(&private).unwrap();
    }
    assert_ok(fixture.call(&dev_api, "server.stop"));
    fixture.wait_exit(dev_index);
}

#[test]
fn historical_v1_real_pty_commit_preserves_pid_io_history_and_source_persistence() {
    populated_handoff_fixture("commit", false);
}

#[test]
fn historical_v1_after_fd_restore_failure_preserves_source_child_and_saved_state() {
    populated_handoff_fixture("after_restored", false);
}

#[test]
fn handoff_exclusive_bind_preserves_intervening_bound_not_listening_socket_inodes() {
    for explicit in [false, true] {
        for endpoint in ["api-race", "client-race"] {
            populated_handoff_fixture(endpoint, explicit);
        }
    }
}

#[test]
fn relative_config_and_socket_overrides_survive_legacy_and_explicit_handoff_reload() {
    for explicit in [false, true] {
        populated_handoff_fixture("commit", explicit);
    }
}

fn populated_handoff_fixture(outcome: &str, explicit: bool) {
    use std::os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    };
    let _lock = test_lock();
    let mut fixture = HistoricalHandoffFixture::new();
    let source = fixture.root.join("c/kitsune");
    let dev = fixture.root.join("c/kitsune-dev");
    let cwd = fixture.root.join("run");
    fs::create_dir(&cwd).unwrap();
    let new_shell = fixture.root.join("new-shell");
    let socket_marker = fixture.root.join("pane-socket");
    let quoted_marker = socket_marker.to_str().unwrap().replace('\'', "'\\''");
    fs::write(&new_shell, format!("#!/bin/sh\nprintf '%s' \"$KITSUNE_SOCKET_PATH\" > '{quoted_marker}'\nprintf 'new-pane-ready\\n'\nwhile IFS= read -r line; do [ \"$line\" != exit ] || exit; done\n")).unwrap();
    fs::set_permissions(&new_shell, fs::Permissions::from_mode(0o700)).unwrap();
    let config = format!("onboarding=false\n[terminal]\ndefault_shell={}\nshell_mode='non_login'\n[experimental]\npane_history=true\n[integrations]\nsources=[]\n", serde_json::to_string(new_shell.to_str().unwrap()).unwrap());
    let config_path = fixture.root.join("config.toml");
    fs::write(&config_path, &config).unwrap();
    fs::write(
        source.join("config.toml"),
        "onboarding=false\n[integrations]\nsources=[]\n",
    )
    .unwrap();
    let api = fixture.root.join("custom.sock");
    let client = fixture.root.join("custom-client.sock");
    let source_api = UnixListener::bind(&api).unwrap();
    let source_client = UnixListener::bind(&client).unwrap();
    let source_inodes = [
        fs::metadata(&api).unwrap().ino(),
        fs::metadata(&client).unwrap().ino(),
    ];
    let private = source.join(format!("kitsune-handoff-{}.sock", std::process::id()));
    assert!(
        private.as_os_str().as_encoded_bytes().len() < 104,
        "supply a shorter disk-backed TMPDIR: {private:?}"
    );
    let listener = UnixListener::bind(&private).unwrap();
    listener.set_nonblocking(true).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new("/bin/sh");
    command.args(["-c", "printf 'historical-history-sentinel\\nsource-ready:%s\\n' \"$$\"; while IFS= read -r line; do printf 'reply:%s:%s\\n' \"$$\" \"$line\"; done"]);
    command.env_clear();
    command.env("HOME", fixture.root.join("h"));
    command.env("TMPDIR", fixture.root.join("t"));
    command.env("PATH", "/usr/bin:/bin");
    command.cwd(&fixture.root);
    let child = pair.slave.spawn_command(command).unwrap();
    fixture.pty_children.push(child);
    let pid = fixture.pty_children[0].process_id().unwrap();
    drop(pair.slave);
    let master = pair.master;
    let fd = master.as_raw_fd().unwrap();
    let mut history = historical_pty_read_until(fd, &format!("source-ready:{pid}"));
    let mut writer = master.take_writer().unwrap();
    writer.write_all(b"before-handoff\n").unwrap();
    writer.flush().unwrap();
    history.push_str(&historical_pty_read_until(
        fd,
        &format!("reply:{pid}:before-handoff"),
    ));

    // Literal historical shapes, independent of today's manifest/snapshot types.
    let snapshot = serde_json::json!({"version":3,"active":0,"selected":0,"sidebar_width":41,"workspaces":[{
        "id":"w1","identity_cwd":fixture.root,"public_pane_numbers":{"7":1},"active_tab":0,
        "tabs":[{"layout":{"Pane":7},"zoomed":false,"focused":7,"root_pane":7,"panes":{"7":{
            "cwd":fixture.root,"label":"persistent-djinn-like-child","launch_argv":["/must-never-respawn-historical-process"],"respawn_shell_on_exit":false
        }}}]
    }]});
    let saved_history = serde_json::json!({"version":3,"workspaces":[{"tabs":[{"panes":{"7":{"ansi":history,"lines":4}}}]}]});
    let saved_session = snapshot.to_string();
    let saved_history = saved_history.to_string();
    fs::write(source.join("session.json"), &saved_session).unwrap();
    fs::write(source.join("session-history.json"), &saved_history).unwrap();
    fs::write(
        dev.join("session.json"),
        r#"{"version":3,"workspaces":[],"active":null,"selected":0}"#,
    )
    .unwrap();
    let dev_index = fixture.spawn(&[]);
    let dev_api = dev.join("kitsune.sock");
    let dev_client = dev.join("kitsune-client.sock");
    fixture.wait_api(&dev_api);
    fixture.wait_socket(&dev_client);
    let dev_owner = fixture.call(&dev_api, "runtime.describe")["result"]["runtime"].clone();
    let dev_inodes = [
        fs::metadata(&dev_api).unwrap().ino(),
        fs::metadata(&dev_client).unwrap().ino(),
    ];
    let dev_session = fs::read(dev.join("session.json")).unwrap();
    let dev_config = fs::read(dev.join("config.toml")).ok();
    let dev_history = fs::read(dev.join("session-history.json")).ok();
    let dev_log = wait_for_file_contains(
        &dev.join("kitsune-server.log"),
        "kitsune server started",
        Duration::from_secs(2),
    );
    let mut env = vec![
        ("KITSUNE_CONFIG_PATH", "../config.toml".into()),
        ("KITSUNE_SOCKET_PATH", "../custom.sock".into()),
    ];
    if outcome == "after_restored" {
        env.push(("KITSUNE_TEST_HANDOFF_IMPORT_FAIL", "after_restored".into()));
    }
    let index = fixture.spawn_with_cwd(
        &["--handoff-import", private.to_str().unwrap(), "pty-token"],
        if explicit { &[] } else { &env },
        &cwd,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break BufReader::new(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "PTY importer did not connect");
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept PTY import: {error}"),
        }
    };
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    stream
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    historical_handoff_expect(&mut stream, "pty-token");
    let mut manifest = serde_json::json!({"version":1,"source_version":"historical-v1","source_protocol":18,"expected_version":null,"expected_protocol":null,"snapshot":snapshot,"panes":[{
        "pane_id":7,"child_pid":pid,"rows":24,"cols":80,"cell_width_px":0,"cell_height_px":0,"initial_history_ansi":history
    }]});
    if explicit {
        manifest["routing"] = serde_json::json!({"api_socket_path":cwd.join("../custom.sock"),"client_socket_path":cwd.join("../custom-client.sock"),"data_dir":source,"normalized_session_name":"default","config_path":cwd.join("../config.toml")});
    }
    writeln!(stream.get_mut(), "{manifest}").unwrap();
    stream.get_mut().flush().unwrap();
    historical_handoff_expect(&mut stream, "validated");
    fs::remove_file(&private).unwrap();
    historical_send_fd(stream.get_ref(), fd);
    historical_handoff_expect(&mut stream, "restored");

    let mut competitor = None;
    let mut competitor_identity = None;
    if outcome != "after_restored" {
        // Keep the other source listener live until the competitor is bound:
        // importer wait cannot finish before this deterministic race is staged.
        if outcome == "client-race" {
            drop(source_client);
            fs::remove_file(&client).unwrap();
            competitor = Some(historical_bound_not_listening(&client));
            competitor_identity = Some((client.clone(), fs::metadata(&client).unwrap().ino()));
            drop(source_api);
            fs::remove_file(&api).unwrap();
        } else {
            drop(source_api);
            fs::remove_file(&api).unwrap();
            if outcome == "api-race" {
                competitor = Some(historical_bound_not_listening(&api));
                competitor_identity = Some((api.clone(), fs::metadata(&api).unwrap().ino()));
            }
            drop(source_client);
            fs::remove_file(&client).unwrap();
        }
    }
    if outcome == "commit" {
        historical_handoff_expect(&mut stream, "ready");
        stream.get_mut().write_all(b"committed\n").unwrap();
        stream.get_mut().flush().unwrap();
        historical_handoff_expect(&mut stream, "owned");
        fixture.wait_api(&api);
        fixture.output(&api, "w1:p1", "historical-history-sentinel");
        fixture.output(&api, "w1:p1", &format!("reply:{pid}:before-handoff"));
        assert_ok(fixture.call_params(
            &api,
            "pane.send_input",
            serde_json::json!({"pane_id":"w1:p1","text":"after-commit","keys":["Enter"]}),
        ));
        fixture.output(&api, "w1:p1", &format!("reply:{pid}:after-commit"));
        let process = fixture.call_params(
            &api,
            "pane.process_info",
            serde_json::json!({"pane_id":"w1:p1"}),
        );
        assert_eq!(process["result"]["process_info"]["shell_pid"], pid);
        assert!(fixture.pty_children[0].try_wait().unwrap().is_none());
        fs::write(&config_path, "onboarding = [\n").unwrap();
        assert_eq!(
            fixture.call(&api, "server.reload_config")["result"]["status"],
            "failed"
        );
        fs::write(&config_path, &config).unwrap();
        assert_eq!(
            fixture.call(&api, "server.reload_config")["result"]["status"],
            "applied"
        );
        let created = fixture.call_params(
            &api,
            "pane.split",
            serde_json::json!({"target_pane_id":"w1:p1","direction":"right","focus":false}),
        );
        let new_pane = created["result"]["pane"]["pane_id"].as_str().unwrap();
        fixture.output(&api, new_pane, "new-pane-ready");
        assert_eq!(
            fs::read_to_string(&socket_marker).unwrap(),
            fs::canonicalize(&api).unwrap().to_str().unwrap()
        );
        assert_ok(fixture.call(&api, "server.stop"));
        fixture.wait_exit(index);
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(source.join("session.json")).unwrap()).unwrap();
        assert_eq!(persisted["workspaces"][0]["id"], "w1");
        let persisted_history = fs::read_to_string(source.join("session-history.json")).unwrap();
        assert!(persisted_history.contains("historical-history-sentinel"));
        assert!(persisted_history.contains(&format!("reply:{pid}:after-commit")));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), config);
        assert!(fs::read_to_string(source.join("kitsune-server.log"))
            .unwrap()
            .contains("handoff import server started"));
    } else {
        let mut line = String::new();
        assert_eq!(
            stream.read_line(&mut line).unwrap(),
            0,
            "failed importer reported {line:?}"
        );
        assert!(!fixture.wait_status(index).success());
        assert!(fixture.pty_children[0].try_wait().unwrap().is_none());
        writer.write_all(b"after-rollback\n").unwrap();
        writer.flush().unwrap();
        historical_pty_read_until(fd, &format!("reply:{pid}:after-rollback"));
        assert_eq!(
            fs::read_to_string(source.join("session.json")).unwrap(),
            saved_session
        );
        assert_eq!(
            fs::read_to_string(source.join("session-history.json")).unwrap(),
            saved_history
        );
        if let Some((path, inode)) = competitor_identity {
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
            assert!(UnixStream::connect(&path).is_err());
        } else {
            assert_eq!(fs::metadata(&api).unwrap().ino(), source_inodes[0]);
            assert_eq!(fs::metadata(&client).unwrap().ino(), source_inodes[1]);
        }
    }
    assert_eq!(
        fixture.call(&dev_api, "runtime.describe")["result"]["runtime"],
        dev_owner
    );
    assert_eq!(fs::metadata(&dev_api).unwrap().ino(), dev_inodes[0]);
    assert_eq!(fs::metadata(&dev_client).unwrap().ino(), dev_inodes[1]);
    assert_eq!(fs::read(dev.join("session.json")).unwrap(), dev_session);
    assert_eq!(fs::read(dev.join("config.toml")).ok(), dev_config);
    assert_eq!(fs::read(dev.join("session-history.json")).ok(), dev_history);
    assert_eq!(
        fs::read_to_string(dev.join("kitsune-server.log")).unwrap(),
        dev_log
    );
    assert_ok(fixture.call(&dev_api, "server.stop"));
    fixture.wait_exit(dev_index);
    drop(competitor);
}

fn historical_pty_read_until(fd: std::os::fd::RawFd, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut text = String::new();
    while !text.contains(needle) {
        assert!(
            Instant::now() < deadline,
            "PTY missing {needle:?}: {text:?}"
        );
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, 25) } <= 0 {
            continue;
        }
        let mut bytes = [0u8; 4096];
        let read = unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
        assert!(
            read > 0,
            "PTY closed before {needle:?}: {}",
            std::io::Error::last_os_error()
        );
        text.push_str(&String::from_utf8_lossy(&bytes[..read as usize]));
        assert!(text.len() < 64 * 1024, "PTY fixture exceeded output budget");
    }
    text
}

fn historical_send_fd(stream: &UnixStream, fd: std::os::fd::RawFd) {
    use std::os::fd::AsRawFd;
    let mut byte = b'F';
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    // usize storage keeps cmsghdr suitably aligned on Linux and Darwin.
    let mut control = [0usize; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of_val(&fd) as _) } as _;
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        assert!(!header.is_null());
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(&fd) as _) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<libc::c_int>(), fd);
        assert_eq!(
            libc::sendmsg(stream.as_raw_fd(), &message, 0),
            1,
            "send historical PTY fd: {}",
            std::io::Error::last_os_error()
        );
    }
}

fn historical_bound_not_listening(path: &Path) -> std::os::fd::OwnedFd {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(raw >= 0);
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    assert_eq!(
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = std::mem::size_of_val(&address) as _;
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    assert!(bytes.len() < address.sun_path.len());
    for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
        *target = *byte as _;
    }
    assert_eq!(
        unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&address) as _,
            )
        },
        0,
        "bind competitor: {}",
        std::io::Error::last_os_error()
    );
    fd
}

struct HistoricalHandoffFixture {
    root: PathBuf,
    children: Vec<std::process::Child>,
    pty_children: Vec<Box<dyn Child + Send + Sync>>,
}

impl HistoricalHandoffFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            std::env::var_os("TMPDIR").is_some(),
            "runner must supply a short disk-backed TMPDIR"
        );
        let fixture = Self {
            root: unique_test_dir(),
            children: Vec::new(),
            pty_children: Vec::new(),
        };
        fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();
        for dir in [
            "h",
            "c/kitsune",
            "c/kitsune-dev",
            "r",
            "s",
            "d",
            "cache",
            "t",
        ] {
            let path = fixture.root.join(dir);
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture
    }
    fn spawn(&mut self, args: &[&str]) -> usize {
        self.spawn_with_env(args, &[])
    }

    fn spawn_with_env(&mut self, args: &[&str], extra_env: &[(&str, String)]) -> usize {
        let cwd = self.root.clone();
        self.spawn_with_cwd(args, extra_env, &cwd)
    }

    fn spawn_with_cwd(&mut self, args: &[&str], extra_env: &[(&str, String)], cwd: &Path) -> usize {
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_kitsune"))
            .arg("server")
            .args(args)
            .env_clear()
            .env("HOME", self.root.join("h"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_RUNTIME_DIR", self.root.join("r"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("TMPDIR", self.root.join("t"))
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/false")
            .env("LANG", "C")
            .envs(extra_env.iter().map(|(key, value)| (*key, value)))
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(
                fs::File::create(
                    self.root
                        .join(format!("child-{}.stderr", self.children.len())),
                )
                .unwrap(),
            )
            .spawn()
            .unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    fn call(&self, path: &Path, method: &str) -> serde_json::Value {
        self.call_params(path, method, serde_json::json!({}))
    }

    fn call_params(
        &self,
        path: &Path,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            serde_json::json!({"id":"historical-v1","method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn output(&self, path: &Path, pane: &str, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let response = self.call_params(path, "pane.read", serde_json::json!({"pane_id":pane,"source":"visible","format":"text","strip_ansi":true,"lines":24}));
            if response["result"]["read"]["text"]
                .as_str()
                .is_some_and(|text| text.contains(needle))
            {
                return;
            }
            assert!(Instant::now() < deadline, "missing {needle:?}: {response}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_socket(&self, path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < deadline, "socket missing: {path:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_api(&self, path: &Path) {
        self.wait_socket(path);
        assert_ok(self.call(path, "ping"));
    }

    fn wait_exit(&mut self, index: usize) {
        let status = self.wait_status(index);
        assert!(status.success(), "fixture server exited with {status}");
    }

    fn wait_status(&mut self, index: usize) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.children[index].try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "fixture server did not stop");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for HistoricalHandoffFixture {
    fn drop(&mut self) {
        // Only direct Child handles are signalled; never discover or kill an
        // installed runtime by socket, process name, or a recycled marker PID.
        let mut failures = Vec::new();
        for child in &mut self.children {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        result => {
                            failures.push(format!(
                                "child {} not confirmed reaped: {result:?}",
                                child.id()
                            ));
                            break;
                        }
                    }
                }
            }
        }
        for child in &mut self.pty_children {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        result => {
                            failures.push(format!(
                                "PTY child {:?} not confirmed reaped: {result:?}",
                                child.process_id()
                            ));
                            break;
                        }
                    }
                }
            }
        }
        if failures.is_empty() {
            if let Err(error) = fs::remove_dir_all(&self.root) {
                failures.push(format!("remove {}: {error}", self.root.display()));
            }
        }
        if !failures.is_empty() {
            let message = failures.join("\n");
            let marker = self.root.parent().unwrap().join(format!(
                "{}-cleanup-failed",
                self.root.file_name().unwrap().to_string_lossy()
            ));
            if let Err(error) = fs::write(&marker, &message) {
                eprintln!("cannot write cleanup failure marker {marker:?}: {error}");
            }
            eprintln!(
                "historical handoff cleanup failed; retained {}: {message}",
                self.root.display()
            );
            assert!(std::thread::panicking(), "{message}");
        }
    }
}

#[test]
fn cold_historical_reference_and_generic_history_survive_actual_handoff_without_respawn() {
    let _lock = test_lock();
    for external in [false, true] {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                cleanup_test_base(&self.0);
            }
        }
        let base = unique_test_dir();
        let _cleanup = Cleanup(base.clone());
        let config_home = base.join("c");
        let data = config_home.join("kitsune-dev");
        let runtime = base.join("runtime");
        let socket = runtime.join("kitsune.sock");
        fs::create_dir_all(&data).unwrap();
        let config = base.join("fixture.toml");
        let ownership = if external {
            "[integrations]\nsources=['custom']\n[integrations.runtime]\nsource='custom'\ncommand=['/not-installed']\nreport_command=['/not-installed-report']\nexternal_agent_management=true\n"
        } else {
            "[integrations]\nsources=[]\n"
        };
        fs::write(
            &config,
            format!("onboarding=false\n[experimental]\npane_history=true\n{ownership}"),
        )
        .unwrap();
        let reference = serde_json::json!({"source":"kitsune:codex","agent":"codex","kind":"id","value":"historical-session"});
        fs::write(data.join("session.json"), serde_json::json!({
            "version":3,"active":0,"selected":0,"workspaces":[{
                "id":"w1","identity_cwd":base,"active_tab":0,"public_pane_numbers":{"7":1},
                "tabs":[{"layout":{"Pane":7},"zoomed":false,"focused":7,"root_pane":7,"panes":{"7":{
                    "cwd":base,"label":"generic-shell","agent_name":"old-codex","managed_agent_kind":"codex",
                    "agent_session":reference,"launch_argv":["/never-execute-historical-provider","--resume","historical-session"],
                    "respawn_shell_on_exit":true
                }}}]
            }]
        }).to_string()).unwrap();
        fs::write(data.join("session-history.json"), serde_json::json!({
            "version":3,"workspaces":[{"tabs":[{"panes":{"7":{"ansi":"cold-history-sentinel\r\n","lines":1}}}]}]
        }).to_string()).unwrap();
        let spawned = spawn_server_with_env(
            &config_home,
            &runtime,
            &socket,
            &[("KITSUNE_CONFIG_PATH", config.to_str().unwrap())],
        );
        register_runtime_dir(&runtime);
        wait_for_socket(&socket, Duration::from_secs(10));
        let pane = "w1:p1";
        wait_for_output(&socket, pane, "cold-history-sentinel");
        assert_ok(request(
            &socket,
            serde_json::json!({"id":"generic-output", "method":"pane.send_input",
            "params":{"pane_id":pane,"text":"printf 'generic-%s\\n' new-output","keys":["Enter"]}}),
        ));
        wait_for_output(&socket, pane, "generic-new-output");
        assert_ok(request(
            &socket,
            serde_json::json!({"id":"handoff", "method":"server.live_handoff","params":{}}),
        ));
        drop(spawned);
        wait_for_api(&socket, Duration::from_secs(10));
        wait_for_output(&socket, pane, "cold-history-sentinel");
        wait_for_output(&socket, pane, "generic-new-output");
        let got = request(
            &socket,
            serde_json::json!({"id":"history-ref","method":"pane.get","params":{"pane_id":pane}}),
        );
        assert_eq!(got["result"]["pane"]["agent_session"], reference);
        assert_eq!(got["result"]["pane"]["agent_status"], "unknown");
        assert!(got["result"]["pane"]["agent"].is_null());
        assert_ok(request(
            &socket,
            serde_json::json!({"id":"exit","method":"pane.send_input","params":{"pane_id":pane,"text":"exit","keys":["Enter"]}}),
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let got = request(
                &socket,
                serde_json::json!({"id":"closed","method":"pane.get","params":{"pane_id":pane}}),
            );
            if got["error"]["code"] == "pane_not_found" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "historical argv incorrectly enabled respawn: {got}"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let _ = request(
            &socket,
            serde_json::json!({"id":"stop","method":"server.stop","params":{}}),
        );
    }
}

#[test]
fn live_handoff_cannot_reenable_retired_agent_controls() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let socket = runtime_dir.join("kitsune.sock");
    let spawned = spawn_server(&config_home, &runtime_dir, &socket);
    wait_for_socket(&socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let created = request(
        &socket,
        serde_json::json!({"id":"create", "method":"workspace.create", "params":{"cwd":base,"focus":false}}),
    );
    let pane = created["result"]["root_pane"]["pane_id"].as_str().unwrap();
    let check = || {
        let before = request(
            &socket,
            serde_json::json!({"id":"before", "method":"pane.get","params":{"pane_id":pane}}),
        );
        let terminal = before["result"]["pane"]["terminal_id"].clone();
        for (method, params) in [
            (
                "agent.start",
                serde_json::json!({"pane_id":pane,"name":"old-agent","kind":"codex"}),
            ),
            (
                "agent.prompt",
                serde_json::json!({"target":pane,"text":"must not execute","wait":{"timeout_ms":60000}}),
            ),
            (
                "pane.report_agent",
                serde_json::json!({"pane_id":pane,"source":"kitsune:codex","agent":"codex","state":"working"}),
            ),
            (
                "pane.report_agent_session",
                serde_json::json!({"pane_id":pane,"source":"kitsune:codex","agent":"codex","agent_session_id":"must-not-be-recorded"}),
            ),
        ] {
            let response = request(
                &socket,
                serde_json::json!({"id":"retired", "method":method,"params":params}),
            );
            assert_eq!(response["error"]["code"], "feature_retired");
        }
        let got = request(
            &socket,
            serde_json::json!({"id":"pane", "method":"pane.get","params":{"pane_id":pane}}),
        );
        assert_eq!(got["result"]["pane"]["terminal_id"], terminal);
        assert_eq!(got["result"]["pane"]["agent_status"], "unknown");
        assert!(got["result"]["pane"]["agent_session"].is_null());
        let snapshot = request(
            &socket,
            serde_json::json!({"id":"snapshot", "method":"session.snapshot","params":{}}),
        );
        assert_eq!(
            snapshot["result"]["snapshot"]["agents"],
            serde_json::json!([])
        );
    };
    check();
    assert_ok(request(
        &socket,
        serde_json::json!({"id":"handoff", "method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&socket, Duration::from_secs(10));
    check();
    let _ = request(
        &socket,
        serde_json::json!({"id":"stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use support::{
    cleanup_test_base, client_handshake, register_runtime_dir, register_spawned_kitsune_pid,
    send_input, unregister_spawned_kitsune_pid, wait_for_disconnect, wait_for_socket,
};

struct SpawnedKitsune {
    _master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

struct RequestError {
    retryable: bool,
    message: String,
}

impl Drop for SpawnedKitsune {
    fn drop(&mut self) {
        let pid = self.child.process_id();
        let _ = self.child.kill();
        let _ = self.child.wait();
        unregister_spawned_kitsune_pid(pid);
    }
}

fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unique_test_dir() -> PathBuf {
    // Keep named-session handoff sockets within SUN_LEN under disk-backed TMPDIR.
    // Reserve atomically instead of spending the socket path budget on a PID.
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("h{n:x}"));
        match fs::create_dir(&path) {
            Ok(()) => return path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("reserve handoff fixture {}: {error}", path.display()),
        }
    }
}

fn spawn_server(config_home: &Path, runtime_dir: &Path, api_socket: &Path) -> SpawnedKitsune {
    spawn_server_with_env(config_home, runtime_dir, api_socket, &[])
}

fn spawn_server_with_env(
    config_home: &Path,
    runtime_dir: &Path,
    api_socket: &Path,
    extra_env: &[(&str, &str)],
) -> SpawnedKitsune {
    fs::create_dir_all(config_home.join("kitsune")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("kitsune/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_kitsune"));
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env("KITSUNE_SOCKET_PATH", api_socket);
    cmd.env(
        "KITSUNE_CLIENT_SOCKET_PATH",
        runtime_dir.join("kitsune-client.sock"),
    );
    cmd.env("SHELL", "/bin/sh");
    for (key, value) in extra_env {
        cmd.env(key, value);
    }

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_kitsune_pid(child.process_id());
    SpawnedKitsune {
        _master: pair.master,
        child,
    }
}

fn spawn_named_session_server(
    config_home: &Path,
    runtime_dir: &Path,
    session_name: &str,
) -> SpawnedKitsune {
    fs::create_dir_all(config_home.join("kitsune-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("kitsune-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_kitsune"));
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env("KITSUNE_SESSION", session_name);
    cmd.env_remove("KITSUNE_SOCKET_PATH");
    cmd.env_remove("KITSUNE_CLIENT_SOCKET_PATH");
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_kitsune_pid(child.process_id());
    SpawnedKitsune {
        _master: pair.master,
        child,
    }
}

fn spawn_default_session_server(config_home: &Path, runtime_dir: &Path) -> SpawnedKitsune {
    fs::create_dir_all(config_home.join("kitsune-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("kitsune-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_kitsune"));
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env("XDG_STATE_HOME", runtime_dir.join("state"));
    cmd.env_remove("KITSUNE_SESSION");
    cmd.env_remove("KITSUNE_SOCKET_PATH");
    cmd.env_remove("KITSUNE_CLIENT_SOCKET_PATH");
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_kitsune_pid(child.process_id());
    SpawnedKitsune {
        _master: pair.master,
        child,
    }
}

fn spawn_server_with_args_and_socket_env(
    config_home: &Path,
    runtime_dir: &Path,
    session_name: Option<&str>,
    api_socket_env: Option<&Path>,
    client_socket_env: Option<&Path>,
) -> SpawnedKitsune {
    fs::create_dir_all(config_home.join("kitsune-dev")).unwrap();
    fs::create_dir_all(runtime_dir).unwrap();
    fs::write(
        config_home.join("kitsune-dev/config.toml"),
        "onboarding = false\n",
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_kitsune"));
    if let Some(session_name) = session_name {
        cmd.arg("--session");
        cmd.arg(session_name);
    }
    cmd.arg("server");
    cmd.env("XDG_CONFIG_HOME", config_home);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    cmd.env_remove("KITSUNE_SESSION");
    if let Some(api_socket_env) = api_socket_env {
        cmd.env("KITSUNE_SOCKET_PATH", api_socket_env);
    } else {
        cmd.env_remove("KITSUNE_SOCKET_PATH");
    }
    if let Some(client_socket_env) = client_socket_env {
        cmd.env("KITSUNE_CLIENT_SOCKET_PATH", client_socket_env);
    } else {
        cmd.env_remove("KITSUNE_CLIENT_SOCKET_PATH");
    }
    cmd.env("SHELL", "/bin/sh");

    let child = pair.slave.spawn_command(cmd).unwrap();
    register_spawned_kitsune_pid(child.process_id());
    SpawnedKitsune {
        _master: pair.master,
        child,
    }
}

fn try_request(
    socket_path: &Path,
    request: serde_json::Value,
) -> Result<serde_json::Value, RequestError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| RequestError {
        retryable: true,
        message: format!("connect {}: {err}", socket_path.display()),
    })?;
    let request_text = request.to_string();
    stream
        .write_all(request_text.as_bytes())
        .map_err(|err| RequestError {
            retryable: true,
            message: format!("write request to {}: {err}", socket_path.display()),
        })?;
    stream.write_all(b"\n").map_err(|err| RequestError {
        retryable: true,
        message: format!("write newline to {}: {err}", socket_path.display()),
    })?;
    stream.flush().map_err(|err| RequestError {
        retryable: true,
        message: format!("flush request to {}: {err}", socket_path.display()),
    })?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|err| RequestError {
            retryable: true,
            message: format!("read response from {}: {err}", socket_path.display()),
        })?;
    if line.is_empty() {
        return Err(RequestError {
            retryable: true,
            message: format!(
                "empty response from {} for request {request_text}",
                socket_path.display()
            ),
        });
    }
    serde_json::from_str(&line).map_err(|err| RequestError {
        retryable: false,
        message: format!(
            "parse response from {} for request {request_text}: {err}; response was {line:?}",
            socket_path.display()
        ),
    })
}

fn request(socket_path: &Path, request: serde_json::Value) -> serde_json::Value {
    try_request(socket_path, request).unwrap_or_else(|err| panic!("{}", err.message))
}

fn assert_ok(response: serde_json::Value) {
    assert!(
        response.get("result").is_some(),
        "api request failed: {response}"
    );
}

fn workspace_pane_count(socket_path: &Path) -> usize {
    let response = request(
        socket_path,
        serde_json::json!({"id":"test:workspace-list","method":"workspace.list","params":{}}),
    );
    assert_ok(response.clone());
    response["result"]["workspaces"]
        .as_array()
        .map(|workspaces| {
            workspaces
                .iter()
                .map(|workspace| workspace["pane_count"].as_u64().unwrap_or(0) as usize)
                .sum()
        })
        .unwrap_or(0)
}

fn wait_for_api(socket_path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last_error = String::new();
    while Instant::now() < deadline {
        match try_request(
            socket_path,
            serde_json::json!({"id":"test:ping","method":"ping","params":{}}),
        ) {
            Ok(response) if response.get("result").is_some() => return,
            Ok(response) => panic!("api ping returned non-success response: {response}"),
            Err(err) if !err.retryable => panic!("{}", err.message),
            Err(err) => {
                last_error = err.message;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "api did not become ready at {}; last error: {last_error}",
        socket_path.display()
    );
}

fn wait_for_output(socket_path: &Path, pane_id: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last_text = String::new();
    let mut last_response = serde_json::Value::Null;
    while Instant::now() < deadline {
        let response = request(
            socket_path,
            serde_json::json!({
                "id": "test:pane:read",
                "method": "pane.read",
                "params": {
                    "pane_id": pane_id,
                    "source": "visible",
                    "lines": 20,
                    "format": "text",
                    "strip_ansi": true
                }
            }),
        );
        last_response = response.clone();
        let text = response["result"]["read"]["text"]
            .as_str()
            .unwrap_or_default();
        last_text = text.to_string();
        if text.contains(needle) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "pane output did not contain {needle:?}; last text was {last_text:?}; last response was {last_response}"
    );
}

fn wait_for_file_contains(path: &Path, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last_text = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path) {
            last_text = text;
            if last_text.contains(needle) {
                return last_text;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "{} did not contain {needle:?}; last text was {last_text:?}",
        path.display()
    );
}

#[cfg(target_os = "linux")]
fn server_ptmx_fd_count(pid: u32) -> usize {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .filter(|target| target == Path::new("/dev/ptmx"))
        .count()
}

#[cfg(target_os = "macos")]
fn server_ptmx_fd_count(pid: u32) -> usize {
    let Ok(output) = std::process::Command::new("lsof")
        .args(["-nP", "-p", &pid.to_string()])
        .output()
    else {
        return 0;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("/dev/ptmx"))
        .count()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_server_ptmx_fd_count(pid: u32, expected: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last_count = 0;
    while Instant::now() < deadline {
        last_count = server_ptmx_fd_count(pid);
        if last_count == expected {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    #[cfg(target_os = "macos")]
    if let Ok(output) = std::process::Command::new("lsof")
        .args(["-nP", "-p", &pid.to_string()])
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let ptmx_lines = stdout
            .lines()
            .filter(|line| line.contains("/dev/ptmx"))
            .collect::<Vec<_>>()
            .join("\n");
        panic!(
            "server pid {pid} had {last_count} /dev/ptmx fds; expected {expected}; lsof ptmx lines:\n{ptmx_lines}"
        );
    }
    panic!("server pid {pid} had {last_count} /dev/ptmx fds; expected {expected}");
}

#[cfg(target_os = "linux")]
fn wait_for_replacement_server_pid(runtime_dir: &Path, old_pid: u32, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    let mut last_pids = Vec::new();
    while Instant::now() < deadline {
        last_pids = support::kitsune_server_pids_for_runtime_dir(runtime_dir).unwrap_or_default();
        if let Some(pid) = last_pids.iter().copied().find(|pid| *pid != old_pid) {
            return pid;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "replacement server for {} did not appear; last pids: {:?}",
        runtime_dir.display(),
        last_pids
    );
}

#[cfg(target_os = "macos")]
fn wait_for_replacement_server_pid(_runtime_dir: &Path, old_pid: u32, timeout: Duration) -> u32 {
    let handoff_socket_pattern = format!("kitsune-handoff-{old_pid}.sock");
    let deadline = Instant::now() + timeout;
    let mut last_stdout = String::new();
    while Instant::now() < deadline {
        if let Ok(output) = std::process::Command::new("pgrep")
            .args(["-af", &handoff_socket_pattern])
            .output()
        {
            last_stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            for line in last_stdout.lines() {
                let Some(pid_text) = line.split_whitespace().next() else {
                    continue;
                };
                let Ok(pid) = pid_text.parse::<u32>() else {
                    continue;
                };
                if pid != old_pid {
                    return pid;
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "replacement server for {} did not appear; last pgrep output: {}",
        _runtime_dir.display(),
        last_stdout
    );
}

fn unused_local_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for_http_contains(port: u16, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last_response = String::new();
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ =
                stream.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            last_response = response;
            if last_response.contains(needle) {
                return last_response;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "http server on port {port} did not return {needle:?}; last response was {last_response:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn live_server_holds_one_pty_master_fd_per_pane() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);
    let server_pid = spawned
        .child
        .process_id()
        .expect("test server should expose pid");
    wait_for_server_ptmx_fd_count(server_pid, 0, Duration::from_secs(5));

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_server_ptmx_fd_count(
        server_pid,
        workspace_pane_count(&api_socket),
        Duration::from_secs(5),
    );

    let second = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split-second",
            "method": "pane.split",
            "params": {
                "target_pane_id": pane_id,
                "direction": "right",
                "focus": true
            }
        }),
    );
    assert_ok(second.clone());
    let second_pane_id = second["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_server_ptmx_fd_count(
        server_pid,
        workspace_pane_count(&api_socket),
        Duration::from_secs(5),
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split-third",
            "method": "pane.split",
            "params": {
                "target_pane_id": second_pane_id,
                "direction": "down",
                "focus": true
            }
        }),
    ));
    wait_for_server_ptmx_fd_count(
        server_pid,
        workspace_pane_count(&api_socket),
        Duration::from_secs(5),
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    let replacement_pid =
        wait_for_replacement_server_pid(&runtime_dir, server_pid, Duration::from_secs(10));
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_server_ptmx_fd_count(
        replacement_pid,
        workspace_pane_count(&api_socket),
        Duration::from_secs(5),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_named_session_socket_paths() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let session_dir = config_home.join("kitsune-dev/sessions/work");
    let api_socket = session_dir.join("kitsune.sock");
    let client_socket = session_dir.join("kitsune-client.sock");

    let spawned = spawn_named_session_server(&config_home, &runtime_dir, "work");
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert!(
        !config_home.join("kitsune-dev/kitsune.sock").exists(),
        "named handoff unexpectedly bound the default session API socket"
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_ignores_leaked_default_socket_env_for_named_session() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let default_session_dir = config_home.join("kitsune-dev");
    let default_api_socket = default_session_dir.join("kitsune.sock");
    let default_client_socket = default_session_dir.join("kitsune-client.sock");
    let work_session_dir = config_home.join("kitsune-dev/sessions/work");
    let work_api_socket = work_session_dir.join("kitsune.sock");
    let work_client_socket = work_session_dir.join("kitsune-client.sock");

    let default_spawned = spawn_default_session_server(&config_home, &runtime_dir);
    wait_for_socket(&default_api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let work_spawned = spawn_server_with_args_and_socket_env(
        &config_home,
        &runtime_dir,
        Some("work"),
        Some(&default_api_socket),
        Some(&default_client_socket),
    );
    wait_for_socket(&work_api_socket, Duration::from_secs(10));

    assert_ok(request(
        &work_api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(work_spawned);
    wait_for_api(&default_api_socket, Duration::from_secs(10));
    wait_for_api(&work_api_socket, Duration::from_secs(10));
    wait_for_socket(&work_client_socket, Duration::from_secs(5));

    let _ = request(
        &work_api_socket,
        serde_json::json!({"id":"test:stop-work","method":"server.stop","params":{}}),
    );
    let _ = request(
        &default_api_socket,
        serde_json::json!({"id":"test:stop-default","method":"server.stop","params":{}}),
    );
    drop(default_spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_client_socket_env_without_api_socket_env() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = config_home.join("kitsune-dev/kitsune.sock");
    let client_socket = runtime_dir.join("custom-client.sock");

    let spawned = spawn_server_with_args_and_socket_env(
        &config_home,
        &runtime_dir,
        None,
        None,
        Some(&client_socket),
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_pane_process_io() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let client_socket = runtime_dir.join("kitsune-client.sock");
    let marker = base.join("child.pid");
    let second_marker = base.join("second-child.pid");
    let hup_marker = base.join("hup");
    let second_hup_marker = base.join("second-hup");
    let received_marker = base.join("received");
    let second_received_marker = base.join("second-received");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let split = request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:split",
            "method": "pane.split",
            "params": {
                "target_pane_id": pane_id,
                "direction": "right",
                "focus": false
            }
        }),
    );
    assert_ok(split.clone());
    let second_pane_id = split["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();

    let command = format!(
        "sh -c 'echo READY $$ > {}; trap \"echo HUP >> {}\" HUP; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        hup_marker.display(),
        received_marker.display()
    );
    let second_command = format!(
        "sh -c 'echo SECOND_READY $$ > {}; trap \"echo HUP >> {}\" HUP; while read line; do echo second:$line; echo second:$line >> {}; done'",
        second_marker.display(),
        second_hup_marker.display(),
        second_received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:second-pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": second_pane_id, "text": second_command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    support::wait_for_file(&second_marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();
    let second_pid_text = fs::read_to_string(&second_marker).unwrap();
    let second_child_pid: u32 = second_pid_text
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);
    assert_eq!(unsafe { libc::kill(second_child_pid as libc::pid_t, 0) }, 0);

    let protocol = request(
        &api_socket,
        serde_json::json!({"id":"test:protocol","method":"ping","params":{}}),
    )["result"]["protocol"]
        .as_u64()
        .unwrap() as u32;
    let mut client_stream = UnixStream::connect(&client_socket).unwrap();
    let (server_protocol, error) = client_handshake(&mut client_stream, protocol, 80, 24).unwrap();
    assert_eq!(server_protocol, protocol);
    assert!(error.is_none(), "client handshake failed: {error:?}");

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:before-log",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "before_replay", "keys": ["Enter"]}
        }),
    ));
    wait_for_output(&api_socket, &pane_id, "got:before_replay");

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    assert!(
        wait_for_disconnect(&mut client_stream, Duration::from_secs(5)).unwrap(),
        "connected clients should disconnect during live handoff"
    );
    thread::sleep(Duration::from_millis(300));
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);
    assert_eq!(unsafe { libc::kill(second_child_pid as libc::pid_t, 0) }, 0);
    assert!(
        !hup_marker.exists(),
        "pane process received HUP during handoff"
    );
    assert!(
        !second_hup_marker.exists(),
        "second pane process received HUP during handoff"
    );
    wait_for_output(&api_socket, &pane_id, "got:before_replay");

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "after-handoff", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        "got:after-handoff",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &pane_id, "got:after-handoff");
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:second-pane:send",
            "method": "pane.send_input",
            "params": {"pane_id": second_pane_id, "text": "after-handoff-second", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &second_received_marker,
        "second:after-handoff-second",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &second_pane_id, "second:after-handoff-sec");

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    let _ = client_socket;
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_keyboard_protocol_for_client_input() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let client_socket = runtime_dir.join("kitsune-client.sock");
    let script = base.join("read-raw.py");
    let ready_marker = base.join("keyboard-ready");
    let received_marker = base.join("keyboard-received");

    fs::create_dir_all(&base).unwrap();
    fs::write(
        &script,
        format!(
            r#"import os
import pathlib
import select
import sys
import tty

sys.stdout.buffer.write(b"\x1b[>5u")
sys.stdout.flush()
pathlib.Path({ready:?}).write_text("ready")
tty.setraw(sys.stdin.fileno())
ready_fds, _, _ = select.select([sys.stdin.fileno()], [], [], 5)
data = os.read(sys.stdin.fileno(), 32) if ready_fds else b""
pathlib.Path({received:?}).write_text(data.hex())
"#,
            ready = ready_marker.display().to_string(),
            received = received_marker.display().to_string()
        ),
    )
    .unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("python3 {}", script.display()), "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&ready_marker, Duration::from_secs(5));

    let protocol = request(
        &api_socket,
        serde_json::json!({"id":"test:protocol","method":"ping","params":{}}),
    )["result"]["protocol"]
        .as_u64()
        .unwrap() as u32;
    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));

    let mut client_stream = UnixStream::connect(&client_socket).unwrap();
    let (server_protocol, error) = client_handshake(&mut client_stream, protocol, 80, 24).unwrap();
    assert_eq!(server_protocol, protocol);
    assert!(error.is_none(), "client handshake failed: {error:?}");
    send_input(&mut client_stream, b"\x1b[13;2u").unwrap();

    wait_for_file_contains(&received_marker, "1b5b31333b3275", Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_modify_other_keys_for_client_input() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let client_socket = runtime_dir.join("kitsune-client.sock");
    let script = base.join("read-raw.py");
    let ready_marker = base.join("modify-ready");
    let received_marker = base.join("modify-received");

    fs::create_dir_all(&base).unwrap();
    fs::write(
        &script,
        format!(
            r#"import os
import pathlib
import select
import sys
import tty

sys.stdout.buffer.write(b"\x1b[>4;2m")
sys.stdout.flush()
pathlib.Path({ready:?}).write_text("ready")
tty.setraw(sys.stdin.fileno())
ready_fds, _, _ = select.select([sys.stdin.fileno()], [], [], 5)
data = os.read(sys.stdin.fileno(), 32) if ready_fds else b""
pathlib.Path({received:?}).write_text(data.hex())
"#,
            ready = ready_marker.display().to_string(),
            received = received_marker.display().to_string()
        ),
    )
    .unwrap();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("python3 {}", script.display()), "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&ready_marker, Duration::from_secs(5));

    let protocol = request(
        &api_socket,
        serde_json::json!({"id":"test:protocol","method":"ping","params":{}}),
    )["result"]["protocol"]
        .as_u64()
        .unwrap() as u32;
    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));

    let mut client_stream = UnixStream::connect(&client_socket).unwrap();
    let (server_protocol, error) = client_handshake(&mut client_stream, protocol, 80, 24).unwrap();
    assert_eq!(server_protocol, protocol);
    assert!(error.is_none(), "client handshake failed: {error:?}");
    send_input(&mut client_stream, b"\x1b[13;2u").unwrap();

    wait_for_file_contains(
        &received_marker,
        "1b5b32373b323b31337e",
        Duration::from_secs(5),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_accepts_canonical_pane_id_from_child_env() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let pane_id_marker = base.join("pane-id");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:print-id",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("printf '%s' \"$KITSUNE_PANE_ID\" > {}", pane_id_marker.display()), "keys": ["Enter"]}
        }),
    ));
    let old_pane_id = wait_for_file_contains(&pane_id_marker, &pane_id, Duration::from_secs(5));
    assert!(
        old_pane_id == pane_id,
        "unexpected pane id from env: {old_pane_id:?}"
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));

    let pane = request(
        &api_socket,
        serde_json::json!({"id":"old-pane", "method":"pane.get", "params":{"pane_id":old_pane_id}}),
    );
    assert_eq!(pane["result"]["pane"]["pane_id"], old_pane_id);
    assert_eq!(pane["result"]["pane"]["agent_status"], "unknown");

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_keeps_shell_pane_after_foreground_process_exits() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let started_marker = base.join("foreground-started");
    let exited_marker = base.join("foreground-exited");
    let shell_marker = base.join("shell-after-foreground");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo started > {}; sleep 1; echo exited > {}'",
        started_marker.display(),
        exited_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run-foreground",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&started_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    support::wait_for_file(&exited_marker, Duration::from_secs(5));

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:shell-after-foreground",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": format!("echo alive > {}", shell_marker.display()), "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&shell_marker, Duration::from_secs(5));

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_python_http_server() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let client_socket = runtime_dir.join("kitsune-client.sock");
    let web_root = base.join("web");
    fs::create_dir_all(&web_root).unwrap();
    fs::write(
        web_root.join("index.html"),
        "hello-from-python-before-and-after",
    )
    .unwrap();
    let port = unused_local_port();

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": web_root, "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run-python",
            "method": "pane.send_input",
            "params": {
                "pane_id": pane_id,
                "text": format!("python3 -m http.server {port} --bind 127.0.0.1"),
                "keys": ["Enter"]
            }
        }),
    ));
    wait_for_http_contains(
        port,
        "hello-from-python-before-and-after",
        Duration::from_secs(10),
    );

    assert_ok(request(
        &api_socket,
        serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
    ));
    drop(spawned);
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_http_contains(
        port,
        "hello-from-python-before-and-after",
        Duration::from_secs(10),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    let _ = client_socket;
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_preserves_http_servers_across_multiple_sessions() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let sessions = [
        (None, config_home.join("kitsune-dev/kitsune.sock")),
        (
            Some("work"),
            config_home.join("kitsune-dev/sessions/work/kitsune.sock"),
        ),
    ];
    let mut spawned = Vec::new();
    let mut ports = Vec::new();

    for (session_name, api_socket) in &sessions {
        let web_root = base.join(format!("web-{}", session_name.unwrap_or("default")));
        fs::create_dir_all(&web_root).unwrap();
        fs::write(
            web_root.join("index.html"),
            format!("hello-from-{}", session_name.unwrap_or("default")),
        )
        .unwrap();
        let port = unused_local_port();
        let server = if let Some(session_name) = session_name {
            spawn_named_session_server(&config_home, &runtime_dir, session_name)
        } else {
            spawn_default_session_server(&config_home, &runtime_dir)
        };
        wait_for_socket(api_socket, Duration::from_secs(10));
        let created = request(
            api_socket,
            serde_json::json!({
                "id": "test:workspace:create",
                "method": "workspace.create",
                "params": {"cwd": web_root, "focus": true}
            }),
        );
        let pane_id = created["result"]["root_pane"]["pane_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ok(request(
            api_socket,
            serde_json::json!({
                "id": "test:pane:run-python",
                "method": "pane.send_input",
                "params": {
                    "pane_id": pane_id,
                    "text": format!("python3 -m http.server {port} --bind 127.0.0.1"),
                    "keys": ["Enter"]
                }
            }),
        ));
        wait_for_http_contains(
            port,
            &format!("hello-from-{}", session_name.unwrap_or("default")),
            Duration::from_secs(10),
        );
        spawned.push(server);
        ports.push((port, session_name.unwrap_or("default").to_string()));
    }
    register_runtime_dir(&runtime_dir);

    for (_session_name, api_socket) in &sessions {
        assert_ok(request(
            api_socket,
            serde_json::json!({"id":"test:handoff","method":"server.live_handoff","params":{}}),
        ));
    }
    drop(spawned);

    for (_session_name, api_socket) in &sessions {
        wait_for_api(api_socket, Duration::from_secs(10));
    }
    for (port, label) in ports {
        wait_for_http_contains(
            port,
            &format!("hello-from-{label}"),
            Duration::from_secs(10),
        );
    }

    for (_session_name, api_socket) in &sessions {
        let _ = request(
            api_socket,
            serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
        );
    }
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_bad_expected_protocol_rolls_back_old_server() {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let marker = base.join("child.pid");
    let received_marker = base.join("received");

    let spawned = spawn_server(&config_home, &runtime_dir, &api_socket);
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo READY $$ > {}; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();

    let failed = request(
        &api_socket,
        serde_json::json!({
            "id": "test:bad-handoff",
            "method": "server.live_handoff",
            "params": {"expected_protocol": 999999}
        }),
    );
    assert!(
        failed.get("error").is_some(),
        "bad protocol handoff should fail: {failed}"
    );
    wait_for_api(&api_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send-after-failed-handoff",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": "after-failed-handoff", "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        "got:after-failed-handoff",
        Duration::from_secs(5),
    );
    wait_for_output(&api_socket, &pane_id, "got:after-failed-handoff");

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

fn live_handoff_import_failure_rolls_back_old_server_at(failure_point: &str) {
    let _lock = test_lock();
    let base = unique_test_dir();
    let config_home = base.join("c");
    let runtime_dir = base.join("runtime");
    let api_socket = runtime_dir.join("kitsune.sock");
    let client_socket = runtime_dir.join("kitsune-client.sock");
    let marker = base.join("child.pid");
    let received_marker = base.join("received");

    let spawned = spawn_server_with_env(
        &config_home,
        &runtime_dir,
        &api_socket,
        &[("KITSUNE_TEST_HANDOFF_IMPORT_FAIL", failure_point)],
    );
    wait_for_socket(&api_socket, Duration::from_secs(10));
    register_runtime_dir(&runtime_dir);

    let created = request(
        &api_socket,
        serde_json::json!({
            "id": "test:workspace:create",
            "method": "workspace.create",
            "params": {"cwd": "/tmp", "focus": true}
        }),
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let command = format!(
        "sh -c 'echo READY $$ > {}; while read line; do echo got:$line; echo got:$line >> {}; done'",
        marker.display(),
        received_marker.display()
    );
    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:run",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": command, "keys": ["Enter"]}
        }),
    ));
    support::wait_for_file(&marker, Duration::from_secs(5));
    let pid_text = fs::read_to_string(&marker).unwrap();
    let child_pid: u32 = pid_text.split_whitespace().last().unwrap().parse().unwrap();

    let failed = request(
        &api_socket,
        serde_json::json!({"id":"test:handoff-fail","method":"server.live_handoff","params":{}}),
    );
    assert!(
        failed.get("error").is_some(),
        "{failure_point} handoff should fail: {failed}"
    );
    wait_for_api(&api_socket, Duration::from_secs(10));
    wait_for_socket(&client_socket, Duration::from_secs(5));
    assert_eq!(unsafe { libc::kill(child_pid as libc::pid_t, 0) }, 0);

    assert_ok(request(
        &api_socket,
        serde_json::json!({
            "id": "test:pane:send-after-import-failure",
            "method": "pane.send_input",
            "params": {"pane_id": pane_id, "text": failure_point, "keys": ["Enter"]}
        }),
    ));
    wait_for_file_contains(
        &received_marker,
        &format!("got:{failure_point}"),
        Duration::from_secs(5),
    );

    let _ = request(
        &api_socket,
        serde_json::json!({"id":"test:stop","method":"server.stop","params":{}}),
    );
    drop(spawned);
    cleanup_test_base(&base);
}

#[test]
fn live_handoff_after_restored_failure_rolls_back_old_server() {
    live_handoff_import_failure_rolls_back_old_server_at("after_restored");
}
