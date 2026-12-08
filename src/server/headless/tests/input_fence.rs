use super::*;

#[tokio::test]
async fn ordinary_full_keyup_then_real_fence_cannot_emit_success() {
    let mut server = test_headless_server();
    let mut workspace = crate::workspace::Workspace::test_new("ordinary release");
    let pane = workspace.tabs[0].root_pane;
    let (runtime, mut input) =
        crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
            80,
            24,
            0,
            b"\x1b[>15u",
            1,
        );
    workspace.insert_test_runtime(pane, runtime);
    server.app.state.workspaces = vec![workspace];
    server.app.state.active = Some(0);
    let mut client = test_app_client(None, 1);
    client.embedded_app = true;
    let (writer, output, _render) = test_client_writer();
    client.writer = Some(writer);
    server.clients.insert(1, client);
    server.promote_client_to_foreground(1);
    server.app.state.mode = app::Mode::Terminal;
    for kind in [
        crate::protocol::ClientKeyKind::Press,
        crate::protocol::ClientKeyKind::Release,
    ] {
        server.handle_server_event(ServerEvent::ClientInputEvents {
            client_id: 1,
            events: vec![crate::protocol::ClientInputEvent::Key {
                code: crate::protocol::ClientKeyCode::Char('a'),
                modifiers: 0,
                kind,
            }],
        });
    }
    assert_eq!(
        server.app.pressed_terminal_keys.len(),
        1,
        "Full ordinary keyup retains owner"
    );
    server.handle_server_event(ServerEvent::ClientInputFence {
        client_id: 1,
        id: "keyup-full".into(),
    });
    let results: Vec<_> = output
        .try_iter()
        .map(read_server_message)
        .filter_map(|message| match message {
            ServerMessage::InputFenceResult { id, error } => Some((id, error)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "keyup-full");
    assert!(
        results[0].1.is_some(),
        "channel-only runtime cannot prove release delivery"
    );
    assert_eq!(server.input_releases[&1].completed, Some(false));
    assert_eq!(server.input_releases[&1].obligation.pressed.len(), 1);
    assert_eq!(
        input.try_recv().unwrap(),
        Bytes::from_static(b"\x1b[97;1:1u")
    );
    assert!(input.try_recv().is_err());
}

#[test]
fn fence_ack_waits_for_every_physical_receipt_not_local_queue_or_focuslost() {
    for fail in [false, true] {
        let mut server = test_headless_server();
        let mut client = test_app_client(None, 1);
        client.embedded_app = true;
        let (writer, output, _render) = test_client_writer();
        client.writer = Some(writer);
        server.clients.insert(1, client);
        let (first_tx, first_rx) = std::sync::mpsc::channel();
        let (last_tx, last_rx) = std::sync::mpsc::channel();
        server.input_releases.insert(
            1,
            SourceRelease {
                obligation: CheckedInputRelease {
                    pressed: Vec::new(),
                    touched: Default::default(),
                    receipts: vec![first_rx, last_rx],
                    deadline: Instant::now() + Duration::from_secs(2),
                    failed: false,
                },
                request: None,
                completed: None,
            },
        );
        server.handle_server_event(ServerEvent::ClientInputFence {
            client_id: 1,
            id: "f".into(),
        });
        assert!(output.try_recv().is_err());
        first_tx.send(Ok(())).unwrap();
        server.poll_input_releases(Instant::now());
        assert!(output.try_recv().is_err());
        assert!(server.input_releases.contains_key(&1));
        if fail {
            last_tx
                .send(Err(std::io::ErrorKind::WouldBlock.into()))
                .unwrap();
        } else {
            last_tx.send(Ok(())).unwrap();
        }
        server.poll_input_releases(Instant::now());
        let ServerMessage::InputFenceResult { id, error } =
            read_server_message(output.try_recv().unwrap())
        else {
            panic!("expected requested fence result");
        };
        assert_eq!(id, "f");
        assert_eq!(error.is_some(), fail);
        assert_eq!(server.input_releases.contains_key(&1), fail);
        server.poll_input_releases(Instant::now());
        assert!(output.try_recv().is_err(), "result must not be duplicated");
    }
}

#[test]
fn checked_release_deadline_is_one_absolute_two_second_budget() {
    let start = Instant::now();
    let (_tx, rx) = std::sync::mpsc::channel();
    let mut release = CheckedInputRelease {
        pressed: Vec::new(),
        touched: Default::default(),
        receipts: vec![rx],
        deadline: start + Duration::from_secs(2),
        failed: false,
    };
    for millis in [0, 100, 1000, 1999] {
        assert_eq!(release.poll(start + Duration::from_millis(millis)), None);
    }
    assert_eq!(release.poll(start + Duration::from_secs(2)), Some(false));
    assert!(release.failed);
}

#[test]
fn immediate_full_retains_failed_obligation_and_blocks_source_without_ack_success() {
    let mut server = test_headless_server();
    let mut client = test_app_client(None, 1);
    client.embedded_app = true;
    let (writer, output, _render) = test_client_writer();
    client.writer = Some(writer);
    server.clients.insert(1, client);
    // Immediate Full is not accepted by the lower API. No receipt is created;
    // the upper layer must retain failure rather than treating zero receipts as OK.
    server.input_releases.insert(
        1,
        SourceRelease {
            obligation: CheckedInputRelease {
                pressed: Vec::new(),
                touched: Default::default(),
                receipts: Vec::new(),
                deadline: Instant::now() + Duration::from_secs(2),
                failed: true,
            },
            request: Some("full".into()),
            completed: None,
        },
    );
    server.poll_input_releases(Instant::now());
    assert!(matches!(
        read_server_message(output.try_recv().unwrap()),
        ServerMessage::InputFenceResult { error: Some(_), .. }
    ));
    assert_eq!(server.input_releases[&1].completed, Some(false));
    let mode = server.app.state.mode;
    server.handle_server_event(ServerEvent::ClientInput {
        client_id: 1,
        data: b"unsafe".to_vec(),
    });
    assert_eq!(server.app.state.mode, mode);
    assert!(server.input_releases.contains_key(&1));
}
