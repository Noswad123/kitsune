use super::*;
use crate::app::managed_view::{ClientPresentation, ManagedAttachmentTarget, SelectedContent};
use crate::ui::sidebar::machines::RuntimeId;

fn managed(id: &str) -> ClientPresentation {
    ClientPresentation {
        content: SelectedContent::Managed(ManagedAttachmentTarget {
            target: api::schema::AttachmentTarget {
                attachment_id: id.into(),
                generation: 1,
            },
            runtime: RuntimeId::Remote {
                endpoint: "private-fixture".into(),
                session: "default".into(),
                incarnation: "owner".into(),
            },
        }),
        native_mode: Some(app::Mode::Terminal),
        ..Default::default()
    }
}

fn semantic_frame(client: &ClientConnection) -> &FrameData {
    match &client.render_state {
        crate::server::render_stream::ClientRenderState::Semantic {
            last_frame: Some(frame),
        } => frame,
        _ => panic!("expected successfully enqueued semantic frame"),
    }
}

#[test]
fn managed_foreground_native_background_and_embedded_render_without_profile_leaks() {
    let (mut server, first_rx, pane) = retained_test_server(b"LOCAL ONLY");
    for tab in &mut server.app.state.workspaces[0].tabs {
        for pane in tab.panes.values_mut() {
            pane.seen = false;
        }
    }
    let native_size = server
        .app
        .state
        .runtime_for_pane_in_workspace(&server.app.terminal_runtimes, 0, pane)
        .unwrap()
        .current_size();
    let (writer, _control, native_rx) = test_client_writer();
    let mut native = test_app_client(Some(true), 2);
    native.writer = Some(writer);
    native.terminal_size = (120, 36);
    server.clients.insert(2, native);
    let (writer, _control, embedded_rx) = test_client_writer();
    let mut embedded = test_app_client(Some(true), 3);
    embedded.writer = Some(writer);
    embedded.embedded_app = true;
    // Even an accidentally copied Managed profile cannot recurse through an embedded client.
    embedded.presentation = managed("forbidden");
    server.clients.insert(3, embedded);
    server.clients.get_mut(&1).unwrap().presentation = managed("one");
    server.clients.get_mut(&1).unwrap().outer_terminal_focus = Some(true);
    server.sync_foreground_client_state();
    let before = crate::app::test_support::legacy_control_snapshot(&server.app);
    server.resize_shared_runtime_to_effective_size_before_input();
    server.render_and_stream();
    first_rx.try_recv().unwrap();
    native_rx.try_recv().unwrap();
    embedded_rx.try_recv().unwrap();
    let remote = semantic_frame(&server.clients[&1]);
    let text: String = remote
        .cells
        .iter()
        .map(|cell| cell.symbol.as_str())
        .collect();
    assert!(text.contains("Waiting for remote display"));
    assert!(!text.contains("LOCAL ONLY"));
    assert!(remote.hyperlinks.is_empty());
    assert!(remote.graphics.is_empty());
    for id in [2, 3] {
        assert_eq!(
            server.clients[&id].presentation.content,
            SelectedContent::Native
        );
        let frame = semantic_frame(&server.clients[&id]);
        let text: String = frame
            .cells
            .iter()
            .map(|cell| cell.symbol.as_str())
            .collect();
        assert!(text.contains("LOCAL ONLY"));
        assert!(!text.contains("Waiting for remote display"));
    }
    assert!(server.app.state.managed_active());
    assert_eq!(server.app.state.managed_view.source, 1);
    assert!(server.app.state.view.pane_infos.is_empty());
    assert_eq!(
        before,
        crate::app::test_support::legacy_control_snapshot(&server.app)
    );
    assert_eq!(
        native_size,
        server
            .app
            .state
            .runtime_for_pane_in_workspace(&server.app.terminal_runtimes, 0, pane)
            .unwrap()
            .current_size()
    );
    server.handle_server_event(ServerEvent::ClientInput {
        client_id: 1,
        data: b"x".to_vec(),
    });
    assert_eq!(
        before,
        crate::app::test_support::legacy_control_snapshot(&server.app)
    );
    assert!(!server.retained_pty_update_allowed_by_app_state());
    assert!(matches!(
        server.render_retained_graphics_update_and_stream(),
        RetainedGraphicsOutcome::Fallback
    ));
}

#[test]
fn managed_display_fence_requires_enqueue_and_identity_only_change_sends_frame() {
    let (mut server, rx, _) = retained_test_server(b"LOCAL");
    server.clients.get_mut(&1).unwrap().presentation = managed("one");
    server.sync_foreground_client_state();
    let writer = server.clients[&1].writer.as_ref().unwrap().clone();
    writer.render.try_send(vec![0]).unwrap();
    server.render_and_stream();
    assert!(server.clients[&1].presentation.displayed.is_none());
    assert!(server
        .app
        .state
        .managed_view
        .presentation
        .displayed
        .is_none());
    rx.try_recv().unwrap();
    server.render_and_stream();
    rx.try_recv().unwrap();
    let displayed = server.clients[&1].presentation.displayed.clone().unwrap();
    assert_eq!(displayed.selected.target.attachment_id, "one");
    let old_pixels = semantic_frame(&server.clients[&1]).clone();
    server.clients.get_mut(&1).unwrap().presentation = managed("two");
    server.sync_foreground_client_state();
    server.render_and_stream();
    rx.try_recv()
        .expect("identical pixels still establish new target identity");
    assert_frame_data_eq(semantic_frame(&server.clients[&1]), &old_pixels);
    assert_eq!(
        server.clients[&1]
            .presentation
            .displayed
            .as_ref()
            .unwrap()
            .selected
            .target
            .attachment_id,
        "two"
    );
}

#[test]
fn managed_image_paste_rejects_before_creating_any_staged_file() {
    let (mut server, _rx, _) = retained_test_server(b"LOCAL");
    let (writer, control, _render) = test_client_writer();
    let client = server.clients.get_mut(&1).expect("source client exists");
    client.writer = Some(writer);
    client.presentation = managed("one");
    let old = server.clients[&1].staged_clipboard_files.clone();
    assert!(old.is_empty());
    assert!(
        !server.handle_server_event(ServerEvent::ClientClipboardImage {
            client_id: 1,
            extension: "png".into(),
            data: vec![1, 2, 3],
        })
    );
    let client = server
        .clients
        .get(&1)
        .expect("rejection keeps source client connected");
    assert_eq!(client.staged_clipboard_files, old);
    assert!(matches!(
        read_server_message(control.try_recv().expect("source receives rejection")),
        ServerMessage::Notify { kind: protocol::NotifyKind::Toast, message, body: None }
            if message == "Remote image paste is not supported"
    ));
}
