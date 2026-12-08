use super::*;
use crate::api::schema::{Method, Request};
use crate::app::test_support::{app_from_state, legacy_control_snapshot};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;

// Run with the main binary's serial test runner and a runner-owned disk-backed TMPDIR.
// Keep the server inside the guard so panic cleanup stops PTYs before deleting files.
struct Fixture {
    server: Option<HeadlessServer>,
    root: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("kitsune-empty-attachment-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).expect("create owned attachment fixture");
        let saved = [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            crate::config::CONFIG_PATH_ENV_VAR,
            crate::session::SESSION_ENV_VAR,
            "ENV",
            "BASH_ENV",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        let fixture = Self {
            server: None,
            root,
            saved,
        };
        for (key, path) in [
            ("HOME", fixture.root.clone()),
            ("XDG_CONFIG_HOME", fixture.root.join("config")),
            ("XDG_STATE_HOME", fixture.root.join("state")),
            (
                crate::config::CONFIG_PATH_ENV_VAR,
                fixture.root.join("config.toml"),
            ),
        ] {
            std::env::set_var(key, path);
        }
        std::env::set_var(crate::session::SESSION_ENV_VAR, "empty-attachment-test");
        std::env::remove_var("ENV");
        std::env::remove_var("BASH_ENV");
        fixture
    }

    fn start(&mut self, name: &str) -> PathBuf {
        assert!(self.server.is_none());
        let cwd = self.root.join(name);
        fs::create_dir(&cwd).unwrap();
        let shell = cwd.join("configured-shell");
        // No user shell, RC files, SSH command, or inherited launch intent. Staying
        // alive keeps discovery assertions independent of pane-exit event timing.
        fs::write(
            &shell,
            "#!/bin/sh\nprintf 'configured-default-shell' > shell-started\nexec /bin/sleep 60\n",
        )
        .unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o700)).unwrap();
        let mut state = AppState::test_new();
        state.default_shell = shell.to_str().unwrap().to_owned();
        state.shell_mode = crate::config::ShellModeConfig::NonLogin;
        state.new_terminal_cwd =
            crate::config::NewTerminalCwdConfig::Path(cwd.to_str().unwrap().to_owned());
        self.server = Some(test_headless_server_with_app(app_from_state(state)));
        cwd
    }

    fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            // The existing server helper owns a separate unique directory under
            // TMPDIR. Do not nest it below root: Unix socket paths are bounded.
            let socket_dir = server.client_socket_path.parent().unwrap().to_owned();
            shutdown_test_runtimes(&mut server);
            drop(server);
            if let Err(error) = fs::remove_dir(&socket_dir) {
                if std::thread::panicking() {
                    eprintln!("attachment socket cleanup failed at {socket_dir:?}: {error}");
                } else {
                    panic!("attachment socket cleanup failed at {socket_dir:?}: {error}");
                }
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!(
                    "attachment fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            } else {
                panic!(
                    "attachment fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

fn describe(server: &mut HeadlessServer) -> serde_json::Value {
    let before = legacy_control_snapshot(&server.app);
    let resources = server.app.terminal_runtimes.len();
    let (respond_to, response) = std::sync::mpsc::channel();
    assert!(
        !server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
            request: Request {
                id: "empty-attachment".into(),
                method: Method::RuntimeDescribe(Default::default()),
            },
            respond_to,
            response_write_complete: None,
        })
    );
    let response: serde_json::Value = serde_json::from_str(&response.try_recv().unwrap()).unwrap();
    assert_eq!(response["result"]["type"], "runtime_description");
    assert_eq!(legacy_control_snapshot(&server.app), before);
    assert_eq!(server.app.terminal_runtimes.len(), resources);
    server.app.state.assert_invariants_for_test();
    response["result"]["runtime"].clone()
}

fn assert_empty(server: &mut HeadlessServer) -> serde_json::Value {
    let runtime = describe(server);
    assert_eq!(runtime["workspaces"], serde_json::json!([]));
    assert!(runtime["focused_workspace_id"].is_null());
    assert!(server.app.state.workspaces.is_empty());
    assert!(server.app.state.terminals.is_empty());
    assert_eq!(server.app.terminal_runtimes.len(), 0);
    assert!(!server.app.state.session_dirty);
    assert!(server.app.session_save_deadline.is_none());
    runtime
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_and_embedded_empty_attachment_use_the_same_configured_shell_bootstrap() {
    let mut fixture = Fixture::new();
    for embedded_app in [false, true] {
        let cwd = fixture.start(if embedded_app { "embedded" } else { "ordinary" });
        let server = fixture.server.as_mut().unwrap();
        let empty = assert_empty(server);
        assert!(!server.ensure_default_workspace_for_app_clients());
        assert_eq!(assert_empty(server), empty);

        let (writer, _control, _render) = test_client_writer();
        assert!(server.handle_server_event(ServerEvent::ClientConnected {
            client_id: 1,
            cols: 106,
            rows: 30,
            cell_width_px: 0,
            cell_height_px: 0,
            render_encoding: RenderEncoding::SemanticFrame,
            keybindings: None,
            direct_attach_requested: false,
            embedded_app,
            writer,
        }));
        assert_eq!(server.app.state.embedded_app, embedded_app);
        assert_eq!(server.foreground_client_id, Some(1));
        // Attachment registration and discovery do not themselves bootstrap.
        assert_eq!(assert_empty(server), empty);
        assert!(server.ensure_default_workspace_for_app_clients());
        assert_eq!(server.app.state.workspaces.len(), 1);
        assert_eq!(server.app.state.terminals.len(), 1);
        assert_eq!(server.app.terminal_runtimes.len(), 1);
        assert_eq!(server.app.state.active, Some(0));
        assert_eq!(server.app.state.mode, app::Mode::Terminal);
        let workspace = &server.app.state.workspaces[0];
        assert_eq!(workspace.tabs.len(), 1);
        let tab = &workspace.tabs[0];
        assert_eq!(tab.panes.len(), 1);
        let terminal_id = tab.panes[&tab.root_pane].attached_terminal_id.clone();
        let terminal = &server.app.state.terminals[&terminal_id];
        assert_eq!(terminal.cwd, cwd);
        assert!(
            terminal.launch_argv.is_none(),
            "normal shell, not a new command launch"
        );
        assert!(terminal.pending_agent_resume_plan.is_none());
        let generation = server
            .app
            .terminal_runtimes
            .get(&terminal_id)
            .unwrap()
            .runtime_generation()
            .to_owned();
        tokio::time::timeout(Duration::from_secs(5), async {
            while fs::read_to_string(cwd.join("shell-started"))
                .ok()
                .as_deref()
                != Some("configured-default-shell")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("configured shell must run in the explicit fixture cwd");
        assert_eq!(
            fs::read_to_string(cwd.join("shell-started")).unwrap(),
            "configured-default-shell"
        );

        let populated = describe(server);
        assert_eq!(populated["incarnation"], empty["incarnation"]);
        assert_eq!(populated["session"], empty["session"]);
        assert_eq!(populated["workspaces"].as_array().unwrap().len(), 1);
        for _ in 0..2 {
            assert!(!server.ensure_default_workspace_for_app_clients());
            assert_eq!(describe(server), populated);
            assert_eq!(server.app.terminal_runtimes.len(), 1);
            assert_eq!(
                server
                    .app
                    .terminal_runtimes
                    .get(&terminal_id)
                    .unwrap()
                    .runtime_generation(),
                generation
            );
        }
        server.app.state.assert_invariants_for_test();
        fixture.stop();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pending_direct_terminal_attachment_does_not_bootstrap_an_app_workspace() {
    let mut fixture = Fixture::new();
    let cwd = fixture.start("direct-terminal");
    let server = fixture.server.as_mut().unwrap();
    let empty = assert_empty(server);
    let (writer, _control, _render) = test_client_writer();
    assert!(server.handle_server_event(ServerEvent::ClientConnected {
        client_id: 1,
        cols: 106,
        rows: 30,
        cell_width_px: 0,
        cell_height_px: 0,
        render_encoding: RenderEncoding::SemanticFrame,
        keybindings: None,
        direct_attach_requested: true,
        embedded_app: false,
        writer,
    }));
    assert!(server.clients[&1].pending_terminal_attach);
    assert_eq!(server.foreground_client_id, None);
    for _ in 0..2 {
        assert!(!server.ensure_default_workspace_for_app_clients());
        assert_eq!(assert_empty(server), empty);
    }
    assert!(!cwd.join("shell-started").exists());
}
