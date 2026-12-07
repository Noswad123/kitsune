use super::*;
use std::io::Write as _;

// Own only the directory created by the existing pure-runtime server fixture.
// No shell/PTY or accept thread is needed by these rendering tests on Linux.
struct Fixture {
    server: Option<HeadlessServer>,
    root: PathBuf,
}

impl Fixture {
    fn new(app: crate::app::App) -> Self {
        let server = test_headless_server_with_app(app);
        let root = server.client_socket_path.parent().unwrap().to_owned();
        Self {
            server: Some(server),
            root,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.should_quit.store(true, Ordering::Release);
            drop(server);
        }
        if let Err(error) = fs::remove_dir_all(&self.root) {
            if std::thread::panicking() {
                eprintln!(
                    "render-limit fixture cleanup failed at {}: {error}",
                    self.root.display()
                );
            } else {
                panic!(
                    "render-limit fixture cleanup failed at {}: {error}",
                    self.root.display()
                );
            }
        }
    }
}

pub(super) fn alternating_frame() -> FrameData {
    FrameData {
        width: 512,
        height: 256,
        cursor: None,
        hyperlinks: Vec::new(),
        graphics: Vec::new(),
        cells: (0..512 * 256)
            .map(|index| crate::protocol::CellData {
                symbol: "X".into(),
                fg: if index % 2 == 0 {
                    0x02_01_02_03
                } else {
                    0x02_04_05_06
                },
                bg: 0,
                modifier: 0,
                skip: false,
                hyperlink: None,
            })
            .collect(),
    }
}

#[test]
fn retained_render_overflow_notifies_and_removes_only_embedded_app_clients() {
    for embedded in [false, true] {
        let mut state = AppState::test_with_adversarial_identity_state();
        state.mode = app::Mode::Terminal;
        let mut fixture = Fixture::new(crate::app::test_support::app_from_state(state));
        let server = fixture.server.as_mut().unwrap();
        let (writer, control, render) = test_client_writer();
        let mut client = ClientConnection::new(
            (512, 256),
            Default::default(),
            Default::default(),
            None,
            1,
            RenderEncoding::TerminalAnsi,
            Some(writer),
        );
        client.embedded_app = embedded;
        server.clients.insert(1, client);
        let before = crate::app::test_support::legacy_control_snapshot(&server.app);
        // Saturating the droppable queue must not discard the terminal control.
        server.clients[&1]
            .writer
            .as_ref()
            .unwrap()
            .render
            .try_send(vec![0])
            .unwrap();
        let mut broken = Vec::new();
        assert!(!server.send_retained_frame_to_client(1, alternating_frame(), &mut broken));
        assert_eq!(broken, if embedded { vec![1] } else { Vec::new() });
        for id in broken {
            server.remove_client_and_resize_if_needed(id);
        }
        assert_eq!(server.clients.contains_key(&1), !embedded);
        if embedded {
            let bytes = control.try_recv().expect("reliable render-limit control");
            assert!(bytes.len() < 256);
            assert_eq!(
                read_server_shutdown_reason(bytes).as_deref(),
                Some(protocol::EMBEDDED_RENDER_LIMIT_REASON)
            );
        }
        assert!(control.try_recv().is_err());
        assert_eq!(render.try_recv().unwrap(), vec![0]);
        assert!(render.try_recv().is_err());
        assert_eq!(
            crate::app::test_support::legacy_control_snapshot(&server.app),
            before
        );
        assert!(!server.shutting_down && !server.should_quit.load(Ordering::Acquire));
        server.app.state.assert_invariants_for_test();
    }
}

#[test]
fn full_render_overflow_closes_attachment_without_stopping_shared_work() {
    for initially_ready in [false, true] {
        let mut state = AppState::test_new();
        state.workspaces = vec![crate::workspace::Workspace::test_new("remote-work")];
        state.active = Some(0);
        state.mode = app::Mode::Terminal;
        state.ensure_test_terminals();
        let pane = state.workspaces[0].focused_pane_id().unwrap();
        let terminal = state.terminal_id_for_pane(0, pane).unwrap().clone();
        let workspace_id = state.workspaces[0].id.clone();
        let mut app = crate::app::test_support::app_from_state(state);
        let (runtime, mut input) = crate::terminal::TerminalRuntime::test_with_channel(512, 256);
        let generation = runtime.runtime_generation().to_owned();
        app.terminal_runtimes.insert(terminal.clone(), runtime);
        let mut fixture = Fixture::new(app);
        let server = fixture.server.as_mut().unwrap();
        let mut outputs = Vec::new();
        for (id, embedded, size) in [
            (1, false, (512, 256)),
            (2, true, (512, 256)),
            (3, false, (80, 24)),
        ] {
            let (writer, control, render) = test_client_writer();
            let mut client = ClientConnection::new(
                size,
                Default::default(),
                Default::default(),
                None,
                id,
                RenderEncoding::TerminalAnsi,
                Some(writer),
            );
            client.embedded_app = embedded;
            server.clients.insert(id, client);
            outputs.push((control, render));
        }
        server.promote_client_to_foreground(2);
        server.resize_shared_runtime_to_effective_size_before_input();
        if initially_ready {
            server.render_and_stream();
            for (_, render) in &outputs {
                assert!(matches!(
                    read_server_message(render.try_recv().expect("initial baseline")),
                    ServerMessage::Terminal(_)
                ));
            }
        }
        for (control, _) in &outputs {
            for _ in control.try_iter() {}
        }
        let runtime = server.app.terminal_runtimes.get(&terminal).unwrap();
        let (rows, cols) = runtime.current_size();
        let mut screen = Vec::new();
        for row in 0..rows {
            write!(screen, "\x1b[{};1H", row + 1).unwrap();
            for col in 0..cols {
                screen.extend_from_slice(if col % 2 == 0 {
                    b"\x1b[38;2;1;2;3mX"
                } else {
                    b"\x1b[38;2;4;5;6mX"
                });
            }
        }
        assert!(screen.len() < 4 * 1024 * 1024);
        runtime.test_process_pty_bytes(&screen);
        for client in server.clients.values_mut() {
            client.request_repaint();
        }
        server.render_and_stream();

        assert!(!server.clients.contains_key(&2));
        assert!(server.clients.contains_key(&1) && server.clients.contains_key(&3));
        let error = outputs[1]
            .0
            .try_recv()
            .expect("attachment terminal failure");
        assert!(error.len() < 256);
        assert_eq!(
            read_server_shutdown_reason(error).as_deref(),
            Some(protocol::EMBEDDED_RENDER_LIMIT_REASON)
        );
        assert!(outputs[1].0.try_recv().is_err() && outputs[1].1.try_recv().is_err());
        // The equally large ordinary client retains its existing skip policy;
        // the smaller ordinary client still receives usable text output.
        assert!(outputs[0].1.try_recv().is_err());
        assert!(matches!(
            read_server_message(outputs[2].1.try_recv().expect("unaffected ordinary render")),
            ServerMessage::Terminal(_)
        ));
        for index in [0, 2] {
            for bytes in outputs[index].0.try_iter() {
                assert!(!matches!(
                    read_server_message(bytes),
                    ServerMessage::ServerShutdown { .. }
                ));
            }
        }
        assert!(!server.shutting_down && !server.should_quit.load(Ordering::Acquire));
        assert_eq!(server.app.state.workspaces.len(), 1);
        assert_eq!(server.app.state.workspaces[0].id, workspace_id);
        assert_eq!(server.app.state.workspaces[0].focused_pane_id(), Some(pane));
        assert_eq!(server.app.terminal_runtimes.len(), 1);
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
    }
}
