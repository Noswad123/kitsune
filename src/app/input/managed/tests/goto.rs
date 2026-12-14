use super::*;
use crate::app::Mode;
use crate::raw_input::RawInputFramer;

fn configured() -> App {
    let mut app = app();
    app.state.prefix_code = KeyCode::Char(' ');
    app.state.prefix_mods = KeyModifiers::CONTROL;
    app.state.keybinds.goto = ActionKeybinds::prefix("f");
    app
}

fn send(app: &mut App, bytes: &[u8]) -> bool {
    let input = raw(bytes);
    app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref())
}

fn pending(app: &App) -> &PrefixCandidate {
    app.managed_input.sources[&SOURCE].prefix.as_ref().unwrap()
}

#[test]
fn default_and_remapped_goto_survive_every_byte_split_and_idle_flush() {
    for (prefix, command, remapped) in [
        (b"\x02".as_slice(), b"g".as_slice(), false),
        (b"\0".as_slice(), b"f".as_slice(), true),
        (
            b"\x1b[32;5:1u".as_slice(),
            b"\x1b[102;1:1u".as_slice(),
            true,
        ),
    ] {
        let sequence = [prefix, command].concat();
        for split in 0..=sequence.len() {
            let mut app = if remapped { configured() } else { app() };
            let mut framer = RawInputFramer::default();
            for part in [&sequence[..split], &sequence[split..]] {
                for input in framer.push_preserving(part) {
                    assert!(app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref()));
                }
            }
            for input in framer.flush_preserving() {
                assert!(app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref()));
            }
            assert_eq!(app.state.mode, Mode::Navigator);
            assert!(!app.state.managed_view.presentation.outer_control);
            assert_eq!(app.state.managed_view.presentation.selection_sequence, 1);
        }
        let mut app = if remapped { configured() } else { app() };
        let mut framer = RawInputFramer::default();
        for byte in prefix {
            for input in framer.push_preserving(&[*byte]) {
                app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref());
            }
        }
        assert!(framer.flush_preserving().is_empty());
        assert_eq!(pending(&app).events.len(), 1);
        assert_eq!(app.state.mode, Mode::Terminal);
        for byte in command {
            for input in framer.push_preserving(&[*byte]) {
                app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref());
            }
        }
        assert_eq!(app.state.mode, Mode::Navigator);
    }
}

#[test]
fn prefix_lifecycle_is_buffered_before_tombstones_and_host_reports_do_not_flush() {
    let mut app = configured();
    let events = [b"\x1b[32;5:1u".as_slice(), b"\x1b[32;5:2u", b"\x1b[32;5:3u"];
    for bytes in events {
        assert!(send(&mut app, bytes));
    }
    assert!(!send(&mut app, b"\x1b]10;#112233\x07"));
    let saved: Vec<_> = pending(&app)
        .events
        .iter()
        .map(|e| e.bytes.as_deref().unwrap())
        .collect();
    assert_eq!(saved, events);
    assert!(send(&mut app, b"\x1b[102;1:1u"));
    let sequence = app.state.managed_view.presentation.selection_sequence;
    for native in [false, true] {
        app.state.mode = Mode::Terminal;
        if native {
            app.state.managed_view.presentation.content = SelectedContent::Native;
        }
        for bytes in [
            b"\x1b[32;5:2u".as_slice(),
            b"\x1b[32;5:3u",
            b"\x1b[102;1:2u",
            b"\x1b[102;1:3u",
        ] {
            assert!(send(&mut app, bytes));
        }
        assert_eq!(app.state.mode, Mode::Terminal);
        assert_eq!(
            app.state.managed_view.presentation.selection_sequence,
            sequence
        );
    }
}

#[test]
fn direct_disabled_and_existing_dialog_bindings_do_not_speculate() {
    let mut app = configured();
    app.state.keybinds.goto = ActionKeybinds::direct("ctrl+g");
    assert!(send(&mut app, b"\0"));
    assert!(app
        .managed_input
        .sources
        .get(&SOURCE)
        .is_none_or(|s| s.prefix.is_none()));
    assert!(send(&mut app, b"\x1b[103;5:1u"));
    assert_eq!(app.state.mode, Mode::Navigator);
    app.state.mode = Mode::Terminal;
    assert!(send(&mut app, b"\x1b[103;5:2u"));
    assert!(send(&mut app, b"\x1b[103;5:3u"));
    app.state.keybinds.goto = ActionKeybinds::default();
    assert!(send(&mut app, b"\0"));
    assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
    app.state.keybinds.goto = ActionKeybinds::direct("f");
    app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
    assert!(!send(&mut app, b"f"));
    assert_eq!(app.state.mode, Mode::Terminal);
    assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
    app.state.managed_view.presentation.connect_dialog = None;
    app.state.mode = Mode::Navigator;
    let sequence = app.state.managed_view.presentation.selection_sequence;
    assert!(!send(&mut app, b"f"));
    assert_eq!(
        app.state.managed_view.presentation.selection_sequence,
        sequence
    );
}

#[test]
fn blur_selection_generation_config_and_teardown_cancel_without_replay() {
    for change in 0..7 {
        let mut app = configured();
        assert!(send(&mut app, b"\x1b[32;5:1u"));
        match change {
            0 => {
                assert!(!send(&mut app, b"\x1b[O"));
            }
            1 => {
                app.state.managed_view.presentation.selection_sequence += 1;
            }
            2 => {
                let SelectedContent::Managed(selected) =
                    &mut app.state.managed_view.presentation.content
                else {
                    panic!("managed")
                };
                selected.target.generation += 1;
            }
            3 => {
                app.state.prefix_code = KeyCode::Char('b');
            }
            4 => {
                app.state.keybinds.goto = ActionKeybinds::prefix("g");
            }
            5 => {
                app.cancel_managed_input_source(SOURCE);
            }
            6 => {
                app.state.managed_view.presentation.content = SelectedContent::Native;
            }
            _ => unreachable!(),
        }
        send(&mut app, b"f");
        assert_ne!(app.state.mode, Mode::Navigator);
        assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
        assert_eq!(
            app.managed_input.sources[&SOURCE].keys[&KeyCode::Char(' ')],
            None
        );
        assert!(send(&mut app, b"\x1b[32;5:3u"));
    }
}

#[test]
fn candidate_is_source_owned_and_record_and_byte_bounded() {
    for byte_bound in [false, true] {
        let mut app = configured();
        assert!(send(&mut app, b"\x1b[32;5:1u"));
        let other = raw(b"f");
        assert!(!app.route_managed_input(SOURCE + 1, &other.event, other.bytes.as_deref()));
        assert_eq!(pending(&app).events.len(), 1);
        let repeat = raw(b"\x1b[32;5:2u");
        if byte_bound {
            assert!(app.route_managed_input(
                SOURCE,
                &repeat.event,
                Some(&vec![b'x'; MAX_PREFIX_BYTES])
            ));
        } else {
            for _ in 1..MAX_PREFIX_EVENTS {
                send(&mut app, b"\x1b[32;5:2u");
            }
            assert_eq!(pending(&app).events.len(), MAX_PREFIX_EVENTS);
            send(&mut app, b"\x1b[32;5:2u");
        }
        assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_ref()
            .unwrap()
            .contains("buffer limit"));
        app.state.managed_view.presentation.content = SelectedContent::Native;
        assert!(send(&mut app, b"\x1b[32;5:3u"));
    }
}

fn native_pending() -> App {
    use crate::api::schema::AttachmentOperationRef;
    use crate::app::managed_view::PendingFocus;

    let mut app = configured();
    let SelectedContent::Managed(selected) = app.state.managed_view.presentation.content.clone()
    else {
        panic!("managed fixture")
    };
    let presentation = &mut app.state.managed_view.presentation;
    presentation.content = SelectedContent::Native;
    presentation.pending_focus = Some(PendingFocus {
        operation: AttachmentOperationRef {
            target: selected.target.clone(),
            operation_id: "blocked-focus".into(),
        },
        selected,
        sequence: presentation.selection_sequence,
        focus: None,
    });
    app
}

fn route(app: &mut App, bytes: &[u8]) {
    let mut framer = RawInputFramer::default();
    let mut events = framer.push_preserving(bytes);
    events.extend(framer.flush_preserving());
    app.route_client_envelopes_from(SOURCE, events, false);
}

#[test]
fn native_pending_focus_allows_only_configured_goto_before_the_keyboard_gate() {
    for mode in [Mode::Terminal, Mode::Navigate] {
        for direct in [false, true] {
            let mut app = native_pending();
            app.state.mode = mode;
            if direct {
                app.state.keybinds.goto = ActionKeybinds::direct("ctrl+g");
            }
            let sequence = app.state.managed_view.presentation.selection_sequence;
            route(&mut app, b"ordinary\x1b[200~\0f\x1b[201~");
            assert_eq!(app.state.mode, mode);
            assert!(app.state.managed_view.presentation.pending_focus.is_some());
            if direct {
                route(&mut app, b"\x1b[103;5:1u");
            } else {
                route(&mut app, b"\x1b[32;5:1u");
                assert!(pending(&app).target.is_none());
                route(&mut app, b"\x1b[32;5:2u\x1b[32;5:3u");
                assert_eq!(pending(&app).events.len(), 3);
                route(&mut app, b"\x1b[102;1:1u");
            }
            assert_eq!(app.state.mode, Mode::Navigator);
            assert_eq!(
                app.state.managed_view.presentation.content,
                SelectedContent::Native
            );
            assert!(app.state.managed_view.presentation.pending_focus.is_none());
            assert_eq!(
                app.state.managed_view.presentation.selection_sequence,
                sequence + 1
            );
            app.state.mode = mode;
            route(
                &mut app,
                if direct {
                    b"\x1b[103;5:2u\x1b[103;5:3u"
                } else {
                    b"\x1b[32;5:2u\x1b[32;5:3u\x1b[102;1:2u\x1b[102;1:3u"
                },
            );
            assert_eq!(app.state.mode, mode);
        }
    }
}

#[test]
fn native_pending_prefix_fallback_is_discarded_without_native_dispatch_or_replay() {
    use crate::app::test_support::legacy_control_snapshot;

    for bytes in [
        b"\0c".as_slice(),
        b"\0\0f",
        b"\0\x1b[200~f\x02c\x1b[201~",
        b"\x1b[32;5:1u\x1b[32;5:3u\x1b[99;1:1u",
    ] {
        let mut app = native_pending();
        let native = legacy_control_snapshot(&app);
        let sequence = app.state.managed_view.presentation.selection_sequence;
        route(&mut app, bytes);
        assert_eq!(app.state.mode, Mode::Terminal);
        assert_eq!(legacy_control_snapshot(&app), native);
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Native
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        assert_eq!(
            app.state.managed_view.presentation.selection_sequence,
            sequence
        );
        assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
        route(&mut app, b"\0f");
        assert_eq!(app.state.mode, Mode::Navigator);
    }
}

#[test]
fn native_pending_goto_requires_original_bytes_and_does_not_preempt_dialog_text() {
    for direct in [false, true] {
        let mut app = native_pending();
        let key = if direct {
            app.state.keybinds.goto = ActionKeybinds::direct("f");
            TerminalKey::new(KeyCode::Char('f'), KeyModifiers::empty())
        } else {
            TerminalKey::new(KeyCode::Char(' '), KeyModifiers::CONTROL)
        };
        app.route_client_envelopes_from(
            SOURCE,
            vec![RawInputEnvelope {
                event: RawInputEvent::Key(key),
                bytes: None,
            }],
            false,
        );
        assert_eq!(app.state.mode, Mode::Terminal);
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        assert!(app
            .managed_input
            .sources
            .get(&SOURCE)
            .is_none_or(|s| s.prefix.is_none()));
        app.state.keybinds.goto = ActionKeybinds::direct("f");
        app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
        route(&mut app, b"f");
        assert_eq!(app.state.mode, Mode::Terminal);
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        assert_eq!(
            app.state
                .managed_view
                .presentation
                .connect_dialog
                .as_ref()
                .unwrap()
                .host,
            "f"
        );
    }
}
