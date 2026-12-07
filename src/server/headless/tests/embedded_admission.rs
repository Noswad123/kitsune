use super::*;
use crate::api::schema::{Method, Request};
use crate::app::test_support::{app_from_state, legacy_control_snapshot};
use crate::ipc::LocalStream;
use crate::protocol::{ClientMessage, PROTOCOL_VERSION};
use interprocess::local_socket::traits::Stream as _;
use std::ffi::OsString;

// Serial tests only; the runner supplies an isolated disk-backed TMPDIR.
struct Fixture {
    server: Option<HeadlessServer>,
    client: Option<LocalStream>,
    root: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ha-{}", uuid::Uuid::new_v4()));
        let saved = [
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            crate::api::SOCKET_PATH_ENV_VAR,
            crate::server::socket_paths::CLIENT_SOCKET_PATH_ENV_VAR,
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        let fixture = Self {
            server: None,
            client: None,
            root,
            saved,
        };
        fs::create_dir(&fixture.root).expect("create owned admission fixture");
        std::env::set_var("XDG_CONFIG_HOME", fixture.root.join("config"));
        std::env::set_var("XDG_STATE_HOME", fixture.root.join("state"));
        std::env::set_var(
            crate::api::SOCKET_PATH_ENV_VAR,
            fixture.root.join("api.sock"),
        );
        std::env::set_var(
            crate::server::socket_paths::CLIENT_SOCKET_PATH_ENV_VAR,
            fixture.root.join("client.sock"),
        );
        // Even an explicit named-session route must remain inside the fixture.
        assert!(client_socket_path().starts_with(&fixture.root));
        fixture
    }

    fn connect(&mut self, message: &ClientMessage) -> ServerMessage {
        assert!(self.client.is_none());
        let server = self.server.as_mut().unwrap();
        let mut client = crate::ipc::connect_local_stream(&server.client_socket_path).unwrap();
        client
            .set_recv_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        protocol::write_message(&mut client, message).unwrap();
        self.client = Some(client);
        server.accept_client_connections().unwrap();
        protocol::read_message(self.client.as_mut().unwrap(), MAX_FRAME_SIZE).unwrap()
    }

    fn rejected_connection_closed(&mut self) {
        assert!(protocol::read_message::<_, ServerMessage>(
            self.client.as_mut().unwrap(),
            MAX_FRAME_SIZE
        )
        .is_err());
        drop(self.client.take());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.client.take());
        if let Some(server) = self.server.take() {
            server.should_quit.store(true, Ordering::Release);
            drop(server);
        }
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!(
                    "admission fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            } else {
                panic!(
                    "admission fixture cleanup failed at {:?}: {error}",
                    self.root
                );
            }
        }
    }
}

fn describe(server: &mut HeadlessServer) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(&server.app.handle_api_request(Request {
        id: "admission".into(),
        method: Method::RuntimeDescribe(Default::default()),
    }))
    .unwrap()["result"]["runtime"]
        .clone()
}

fn hello(owner: &str) -> ClientMessage {
    ClientMessage::EmbeddedHello {
        version: PROTOCOL_VERSION,
        cols: 44,
        rows: 12,
        cell_width_px: 8,
        cell_height_px: 16,
        requested_encoding: RenderEncoding::TerminalAnsi,
        expected_incarnation: owner.into(),
    }
}

fn next_event(server: &mut HeadlessServer) -> ServerEvent {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match server.server_event_rx.try_recv() {
            Ok(event) => return event,
            Err(mpsc::error::TryRecvError::Empty) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            other => panic!("expected admission event: {other:?}"),
        }
    }
}

#[tokio::test]
async fn embedded_render_limit_control_survives_actual_writer_teardown() {
    let mut fixture = Fixture::new();
    let mut state = AppState::test_new();
    state.workspaces = vec![crate::workspace::Workspace::test_new("remote-work")];
    state.active = Some(0);
    state.ensure_test_terminals();
    let pane = state.workspaces[0].focused_pane_id().unwrap();
    let terminal = state.terminal_id_for_pane(0, pane).unwrap().clone();
    let workspace_id = state.workspaces[0].id.clone();
    let owner = state.runtime_incarnation.clone();
    let mut app = app_from_state(state);
    let (runtime, mut input) = crate::terminal::TerminalRuntime::test_with_channel(512, 256);
    let generation = runtime.runtime_generation().to_owned();
    app.terminal_runtimes.insert(terminal.clone(), runtime);
    fixture.server = Some(HeadlessServer::new(app, &[], None, None).unwrap());
    assert!(matches!(
        fixture.connect(&ClientMessage::EmbeddedHello {
            version: PROTOCOL_VERSION,
            cols: 512,
            rows: 256,
            cell_width_px: 0,
            cell_height_px: 0,
            requested_encoding: RenderEncoding::TerminalAnsi,
            expected_incarnation: owner,
        }),
        ServerMessage::Welcome { error: None, .. }
    ));
    let server = fixture.server.as_mut().unwrap();
    let event = next_event(server);
    let id = match &event {
        ServerEvent::ClientConnected { client_id, .. } => *client_id,
        other => panic!("expected registration: {other:?}"),
    };
    server.handle_server_event(event);
    let mut broken = Vec::new();
    assert!(!server.send_retained_frame_to_client(
        id,
        super::render_limit_tests::alternating_frame(),
        &mut broken
    ));
    assert_eq!(broken, vec![id]);
    for id in broken {
        server.remove_client_and_resize_if_needed(id);
    }
    assert!(server.clients.is_empty());
    assert!(!server.should_quit.load(Ordering::Acquire) && !server.shutting_down);
    assert_eq!(server.app.state.workspaces[0].id, workspace_id);
    let runtime = server.app.terminal_runtimes.get(&terminal).unwrap();
    assert_eq!(runtime.runtime_generation(), generation);
    while input.try_recv().is_ok() {}
    runtime
        .try_send_bytes(Bytes::from_static(b"still-alive"))
        .unwrap();
    assert_eq!(
        input.try_recv().unwrap(),
        Bytes::from_static(b"still-alive")
    );
    server.app.state.assert_invariants_for_test();

    // Exercise the real reliable writer queue, not just the test-channel adapter:
    // removing all client senders must not erase its already queued close reason.
    let mut received = false;
    for _ in 0..16 {
        match protocol::read_message::<_, ServerMessage>(
            fixture.client.as_mut().unwrap(),
            MAX_FRAME_SIZE,
        )
        .unwrap()
        {
            ServerMessage::ServerShutdown { reason } => {
                assert_eq!(
                    reason.as_deref(),
                    Some(protocol::EMBEDDED_RENDER_LIMIT_REASON)
                );
                received = true;
                break;
            }
            ServerMessage::Frame(_) | ServerMessage::Terminal(_) => {
                panic!("oversized render must not reach client")
            }
            _ => {}
        }
    }
    assert!(
        received,
        "render-limit control was lost during writer teardown"
    );
}

#[tokio::test]
async fn actual_headless_listener_checks_app_owner_before_any_event_or_state_change() {
    for adversarial in [false, true] {
        let mut fixture = Fixture::new();
        let state = if adversarial {
            AppState::test_with_adversarial_identity_state()
        } else {
            AppState::test_new()
        };
        let owner = state.runtime_incarnation.clone();
        uuid::Uuid::parse_str(&owner).unwrap();
        let mut app = app_from_state(state);
        assert!(!app.state.embedded_attachment_available);
        let ordinary =
            serde_json::from_str::<serde_json::Value>(&app.handle_api_request(Request {
                id: "ordinary".into(),
                method: Method::RuntimeDescribe(Default::default()),
            }))
            .unwrap();
        assert!(ordinary["result"]["runtime"]
            .get("embedded_attachment")
            .is_none());
        fixture.server = Some(HeadlessServer::new(app, &[], None, None).unwrap());
        let runtime = describe(fixture.server.as_mut().unwrap());
        assert_eq!(runtime["incarnation"], owner);
        assert_eq!(
            runtime["embedded_attachment"],
            serde_json::json!({"version":1})
        );
        let before = legacy_control_snapshot(&fixture.server.as_ref().unwrap().app);
        let effective_size = fixture.server.as_ref().unwrap().effective_size;
        let events_before = fixture
            .server
            .as_ref()
            .unwrap()
            .app
            .event_hub
            .events_after(0)
            .len();
        for token in ["stale-owner", "", "owner\n", &"x".repeat(257)] {
            assert!(matches!(
                fixture.connect(&hello(token)),
                ServerMessage::Welcome { error: Some(_), .. }
            ));
            fixture.rejected_connection_closed();
            let server = fixture.server.as_mut().unwrap();
            assert!(server.server_event_rx.try_recv().is_err());
            assert!(!server.drain_server_events());
            assert!(server.clients.is_empty());
            assert!(server.foreground_client_id.is_none());
            assert!(server.terminal_attach_owners.is_empty());
            assert_eq!(server.effective_size, effective_size);
            assert_eq!(server.app.event_hub.events_after(0).len(), events_before);
            assert_eq!(legacy_control_snapshot(&server.app), before);
            assert_eq!(describe(server), runtime);
            assert_eq!(server.app.terminal_runtimes.len(), 0);
            assert!(server.app.event_rx.try_recv().is_err());
            server.app.state.assert_invariants_for_test();
        }
        assert!(matches!(
            fixture.connect(&hello(&owner)),
            ServerMessage::Welcome { error: None, .. }
        ));
        let server = fixture.server.as_mut().unwrap();
        let connected = next_event(server);
        let client_id = match &connected {
            ServerEvent::ClientConnected {
                client_id,
                embedded_app: true,
                keybindings: None,
                direct_attach_requested: false,
                cols: 44,
                rows: 12,
                ..
            } => *client_id,
            other => panic!("expected guarded embedded registration: {other:?}"),
        };
        assert!(server.handle_server_event(connected));
        assert_eq!(server.foreground_client_id, Some(client_id));
        assert!(server.clients[&client_id].embedded_app);
        assert_eq!(server.clients.len(), 1);
        assert_eq!(describe(server), runtime);
        server.app.state.assert_invariants_for_test();
        // Do not run housekeeping here: normal empty attachment shell policy has
        // separate coverage and is deliberately unchanged by admission.
        drop(fixture.client.take());
        let server = fixture.server.as_mut().unwrap();
        let disconnected = next_event(server);
        assert!(
            matches!(disconnected, ServerEvent::ClientDisconnected { client_id: id } if id == client_id)
        );
        server.handle_server_event(disconnected);
        assert!(server.clients.is_empty());
    }
}
