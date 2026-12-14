use super::*;

fn configured(fixture: &Fixture) -> App {
    let mut app = connected(fixture);
    app.state.prefix_code = KeyCode::Char(' ');
    app.state.prefix_mods = KeyModifiers::CONTROL;
    app.state.keybinds.goto = ActionKeybinds::prefix("f");
    app
}

fn data(records: &[serde_json::Value]) -> Vec<Vec<u8>> {
    records
        .iter()
        .filter(|record| record["type"] == "input")
        .map(|record| {
            STANDARD
                .decode(record["data_base64"].as_str().unwrap())
                .unwrap()
        })
        .collect()
}

#[test]
fn non_goto_replays_original_envelopes_before_command_and_later_lifecycles() {
    for command in [b"c".as_slice(), b"\x1b[32;5:1u", b"\x1b[47;5:1u"] {
        let fixture = Fixture::new();
        let mut app = configured(&fixture);
        let native = legacy_control_snapshot(&app);
        let events = [
            b"\x1b[32;5:1u".as_slice(),
            b"\x1b[32;5:2u",
            b"\x1b[32;5:3u",
            command,
        ];
        for bytes in &events[..3] {
            route(&mut app, bytes);
        }
        assert!(fixture.records().is_empty());
        route(&mut app, command);
        assert!(!app.state.managed_view.presentation.outer_control);
        assert_eq!(app.state.mode, Mode::Terminal);
        assert_eq!(legacy_control_snapshot(&app), native);
        assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
        until(&mut app, |_| data(&fixture.records()).len() == events.len());
        drop(app);
        assert_eq!(data(&fixture.records()), events);
    }
}

#[test]
fn prefix_prefix_is_literal_and_disabled_bindings_never_buffer() {
    let fixture = Fixture::new();
    let mut app = configured(&fixture);
    route(&mut app, b"\0\0f");
    assert!(app.managed_input.sources[&SOURCE].prefix.is_none());
    app.state.keybinds.goto = ActionKeybinds::default();
    route(&mut app, b"\0f");
    until(&mut app, |_| data(&fixture.records()).len() == 5);
    drop(app);
    assert_eq!(
        data(&fixture.records()),
        [
            b"\0".to_vec(),
            b"\0".to_vec(),
            b"f".to_vec(),
            b"\0".to_vec(),
            b"f".to_vec()
        ]
    );
}

#[test]
fn paste_and_pointer_disambiguate_after_prefix_and_host_reports_stay_local() {
    let fixture = Fixture::new();
    let mut app = configured(&fixture);
    route(&mut app, b"\0");
    route(&mut app, b"\x1b]10;#112233\x07");
    assert!(fixture.records().is_empty());
    let text = "\0f\x02g\x1f\x1b[32;5:1u";
    route(&mut app, format!("\x1b[200~{text}\x1b[201~").as_bytes());
    route(&mut app, b"\0");
    // Content begins at (20, 4), so this becomes remote cell (1, 1).
    route(&mut app, b"\x1b[<0;21;5M");
    assert_eq!(app.state.mode, Mode::Terminal);
    until(&mut app, |_| fixture.records().len() == 4);
    drop(app);
    let records = fixture.records();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["type"], "input");
    assert_eq!(records[1]["type"], "paste");
    assert_eq!(
        STANDARD
            .decode(records[1]["data_base64"].as_str().unwrap())
            .unwrap(),
        text.as_bytes()
    );
    assert_eq!(
        data(&records),
        [b"\0".to_vec(), b"\0".to_vec(), b"\x1b[<0;1;1M".to_vec()]
    );
}

#[test]
fn goto_releases_remote_held_input_without_leaking_speculative_bytes() {
    let fixture = Fixture::new();
    let mut app = configured(&fixture);
    route(&mut app, b"\x1b[97;1:1u");
    // Establish a delivered held key; opening the modal may cancel queued
    // not-yet-started input rather than forwarding it during teardown.
    until(&mut app, |_| data(&fixture.records()).len() == 1);
    route(&mut app, b"\x1b[32;5:1u");
    route(&mut app, b"\x1b[32;5:3u");
    route(&mut app, b"\x1b[102;1:1u");
    assert_eq!(app.state.mode, Mode::Navigator);
    let sequence = app.state.managed_view.presentation.selection_sequence;
    app.state.mode = Mode::Terminal;
    route(&mut app, b"\x1b[102;1:2u\x1b[102;1:3u\x1b[97;1:3u");
    assert_eq!(
        app.state.managed_view.presentation.selection_sequence,
        sequence
    );
    until(&mut app, |_| {
        fixture
            .records()
            .iter()
            .any(|record| record["type"] == "release_input")
    });
    drop(app);
    let records = fixture.records();
    assert_eq!(data(&records), [b"\x1b[97;1:1u".to_vec()]);
    assert!(records
        .iter()
        .any(|record| record["type"] == "release_input"));
}

#[test]
fn invalidated_candidates_never_replay_to_a_changed_selection_or_configuration() {
    for change in 0..5 {
        let fixture = Fixture::new();
        let mut app = configured(&fixture);
        route(&mut app, b"\x1b[32;5:1u\x1b[32;5:3u");
        match change {
            0 => route(&mut app, b"\x1b[O"),
            1 => app.state.managed_view.presentation.selection_sequence += 1,
            2 => {
                let SelectedContent::Managed(selected) =
                    &mut app.state.managed_view.presentation.content
                else {
                    panic!("managed")
                };
                selected.target.generation += 1;
            }
            3 => app.state.keybinds.goto = ActionKeybinds::prefix("g"),
            4 => app.cancel_managed_input_source(SOURCE),
            _ => unreachable!(),
        }
        route(&mut app, b"f");
        assert_eq!(app.state.mode, Mode::Terminal);
        drop(app);
        let sent = data(&fixture.records());
        assert!(sent.iter().all(|bytes| bytes == b"f"));
    }
}

#[test]
fn native_pending_goto_supersedes_even_a_late_successful_remote_focus() {
    use crate::api::schema::{AttachmentFocusParams, AttachmentFocusState};
    use crate::app::managed_view::PendingFocus;

    for direct in [false, true] {
        let fixture = Fixture::new();
        // Hold the checked mutation until after the new navigator is open.
        let program = FAKE_SSH.replace("workspaces=[]", "workspaces=[dict(workspace_id='w1', label='one')]")
            .replace("if 'client-bridge' not in args:\n", r#"if 'focus-workspace' in args:
    import time
    open(os.path.join(root, 'focus-running'), 'w').close()
    while not os.path.exists(os.path.join(root, 'focus-release')):
        time.sleep(0.005)
    print(json.dumps(dict(id='cli:api:focus-workspace', result=dict(type='runtime_workspace_focused', incarnation='paste-owner', workspace_id=args[-1]))), flush=True)
    raise SystemExit(0)
if 'client-bridge' not in args:
"#);
        std::fs::write(fixture.0.join("fake-ssh"), program).unwrap();
        let mut app = configured(&fixture);
        let SelectedContent::Managed(selected) =
            app.state.managed_view.presentation.content.clone()
        else {
            panic!("managed fixture")
        };
        app.select_content(SOURCE, SelectedContent::Native);
        let operation = app
            .attachments
            .focus(AttachmentFocusParams {
                target: selected.target.clone(),
                expected_incarnation: "paste-owner".into(),
                workspace_id: "w1".into(),
            })
            .unwrap();
        let sequence = app.state.managed_view.presentation.selection_sequence;
        app.state.managed_view.presentation.pending_focus = Some(PendingFocus {
            operation: operation.clone(),
            selected,
            sequence,
            focus: None,
        });
        until(&mut app, |_| fixture.0.join("focus-running").exists());
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        if direct {
            app.state.keybinds.goto = ActionKeybinds::direct("ctrl+g");
            route(&mut app, b"\x1b[103;5:1u");
        } else {
            route(&mut app, b"\0f");
        }
        assert_eq!(app.state.mode, Mode::Navigator);
        assert!(app.state.managed_view.presentation.pending_focus.is_none());
        assert_eq!(
            app.state.managed_view.presentation.selection_sequence,
            sequence + 1
        );
        std::fs::write(fixture.0.join("focus-release"), "").unwrap();
        until(&mut app, |app| {
            app.attachments.focus_status(&operation).unwrap().state
                == AttachmentFocusState::Succeeded
        });
        app.prepare_managed_view(false);
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Native
        );
        assert_eq!(app.state.mode, Mode::Navigator);
        drop(app);
        assert!(data(&fixture.records()).is_empty());
    }
}
