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
fn navigator_overlay_and_query_are_projected_per_client_without_foreign_runtime() {
    let (mut server, first_rx, _) = retained_test_server(b"LOCAL");
    server.app.state.ensure_test_terminals();
    let (writer, _control, second_rx) = test_client_writer();
    let mut second = test_app_client(Some(true), 2);
    second.writer = Some(writer);
    second.terminal_size = (120, 36);
    server.clients.insert(2, second);
    server.sync_foreground_client_state();
    server.app.open_outer_navigator(1);
    server.app.state.navigator.search_focused = true;
    server.app.state.navigator.query = "private-first-query".into();
    server.clients.get_mut(&1).unwrap().presentation = server.app.capture_managed_client();
    server.render_and_stream();
    first_rx.try_recv().unwrap();
    second_rx.try_recv().unwrap();
    let text = |client: &ClientConnection| {
        semantic_frame(client)
            .cells
            .iter()
            .map(|cell| cell.symbol.as_str())
            .collect::<String>()
    };
    assert!(text(&server.clients[&1]).contains("private-first-query"));
    assert!(!text(&server.clients[&2]).contains("private-first-query"));
    assert_eq!(server.app.state.mode, app::Mode::Navigator);
    assert_eq!(server.app.state.navigator.query, "private-first-query");
    let first = server.clients[&1].presentation.clone();
    let second = server.clients[&2].presentation.clone();
    server.app.project_managed_client(2, &second, false);
    assert_ne!(server.app.state.mode, app::Mode::Navigator);
    assert!(server.app.state.navigator.snapshot.is_none());
    server.app.project_managed_client(1, &first, false);
    assert_eq!(server.app.state.navigator.query, "private-first-query");
    server.app.state.assert_invariants_for_test();
}

#[test]
fn pure_local_pty_dirty_keeps_clean_retained_success_path() {
    let (mut server, rx, _) = retained_test_server(b"LOCAL");
    server.render_and_stream();
    rx.try_recv().unwrap();
    server.app.render_dirty.store(true, Ordering::Release);
    assert!(!server.consume_attachment_changes());
    assert!(server.app.render_dirty.swap(false, Ordering::AcqRel));
    assert!(server.render_retained_pty_update_and_stream());
}

#[test]
fn cached_frames_are_ignored_but_background_managed_app_is_an_audience() {
    let (mut server, _rx, _) = retained_test_server(b"LOCAL");
    server.app.render_dirty.store(false, Ordering::Release);
    let target = server.app.attachments.test_insert_attachment();
    assert!(server.consume_attachment_changes());
    for _ in 0..20 {
        server.app.attachments.test_publish_frame(&target);
        assert!(!server.consume_attachment_changes());
    }
    let mut background = test_app_client(Some(true), 2);
    background.presentation = managed(&target.attachment_id);
    if let SelectedContent::Managed(selected) = &mut background.presentation.content {
        selected.target = target.clone();
    }
    server.clients.insert(2, background);
    assert!(!server.app.state.managed_active());
    server.app.attachments.test_publish_frame(&target);
    assert!(server.consume_attachment_changes());
    server.clients.get_mut(&2).unwrap().embedded_app = true;
    server.app.attachments.test_publish_frame(&target);
    assert!(!server.consume_attachment_changes());
    assert!(!server.app.render_dirty.load(Ordering::Acquire));
}

#[cfg(unix)]
#[test]
fn local_selected_ready_heading_classifies_full_even_with_coalesced_clean_pty() {
    use crate::ui::sidebar::machines::ConnectionStatus;
    let fixture = crate::app::managed_view::TestAttachmentFixture::new();
    let (mut server, rx, _) = retained_test_server(b"LOCAL");
    server
        .app
        .attachments
        .set_ssh_program(fixture.0.join("fake-ssh"));
    server
        .app
        .attachments
        .connect(api::schema::AttachmentConnectParams {
            target: "private-fixture".into(),
            session: "default".into(),
            binary: "kitsune".into(),
            cols: 80,
            rows: 24,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        server.app.attachments.poll();
        // The old shared dirty signal could be eaten by a clean retained PTY
        // success. The production classifier must win before that decision.
        server.app.render_dirty.store(true, Ordering::Release);
        if server.consume_attachment_changes() {
            server.app.render_dirty.swap(false, Ordering::AcqRel);
            server.render_and_stream();
        }
        while rx.try_recv().is_ok() {}
        if server
            .app
            .state
            .machine_inventories
            .first()
            .is_some_and(|inventory| inventory.status == ConnectionStatus::Ready)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ready metadata was not projected"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!server.app.state.managed_active());
    assert!(server.app.state.managed_view.catalog[0].info.cache_valid);
}

#[test]
fn attachment_metadata_backpressure_retries_full_on_writer_drained() {
    let (mut server, rx, _) = retained_test_server(b"LOCAL");
    let target = server.app.attachments.test_insert_attachment();
    let writer = server.clients[&1].writer.as_ref().unwrap().clone();
    writer.render.try_send(vec![0]).unwrap();
    assert!(server.consume_attachment_changes());
    server.render_and_stream();
    assert_eq!(server.clients[&1].deferred_render(), DeferredRender::Full);
    assert!(server
        .app
        .state
        .managed_view
        .presentation
        .displayed
        .is_none());
    rx.try_recv().unwrap();
    // Consumption is not an enqueue ACK. Retry still comes from the existing
    // writer-drained path even without another attachment publication.
    assert!(!server.consume_attachment_changes());
    assert_eq!(
        server.handle_server_event_with_render_impact(ServerEvent::ClientWriterDrained {
            client_id: 1
        }),
        RenderImpact::Full
    );
    server.render_and_stream();
    rx.try_recv()
        .expect("latest metadata frame eventually enqueued");
    assert_eq!(server.clients[&1].deferred_render(), DeferredRender::None);
    assert_eq!(
        server.app.state.managed_view.catalog[0].info.attachment_id,
        target.attachment_id
    );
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
