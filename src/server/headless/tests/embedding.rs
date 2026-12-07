use super::*;
use crossterm::event::{KeyCode, MouseButton, MouseEvent};

#[test]
fn mobile_foreground_promotion_requires_own_successful_frame_before_workspace_click() {
    use crate::ui::sidebar::machines::MobileHit;
    let mut state = AppState::test_new();
    state.workspaces = ["first", "second"]
        .map(crate::workspace::Workspace::test_new)
        .into();
    state.ensure_test_terminals();
    state.active = Some(0);
    state.selected = 0;
    state.mode = app::Mode::Navigate;
    state.mouse_capture = true;
    let app = crate::app::test_support::app_from_state(state);
    let mut server = test_headless_server_with_app(app);
    let mut outputs = Vec::new();
    for (id, size) in [(1, (44, 20)), (2, (36, 10))] {
        let (writer, control, output) = test_client_writer();
        let mut client = test_app_client(None, id);
        client.terminal_size = size;
        client.writer = Some(writer);
        server.clients.insert(id, client);
        outputs.push((control, output));
    }
    server.promote_client_to_foreground(1);
    server.resize_shared_runtime_to_effective_size_before_input();
    server.render_and_stream();
    for (_, output) in &outputs {
        output.try_recv().expect("initial client frame");
    }
    let second = server.app.state.workspaces[1].id.clone();
    let old = server
        .app
        .state
        .displayed_machine_frame()
        .unwrap()
        .mobile
        .iter()
        .find_map(|(rect, hit)| {
            matches!(hit, MobileHit::Workspace(intent) if intent.target.workspace == second)
                .then_some(*rect)
        })
        .unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: old.x + 1,
        row: old.y,
        modifiers: KeyModifiers::NONE,
    };
    server.handle_client_input_events(2, vec![crate::raw_input::RawInputEvent::Mouse(click)]);
    assert_eq!(server.foreground_client_id, Some(2));
    assert_eq!(
        server.app.state.view.layout,
        crate::app::state::ViewLayout::Mobile
    );
    assert!(server.app.state.machine_presentation.displayed.is_none());
    assert_eq!(server.app.state.active, Some(0));
    // A failed enqueue cannot establish B's fence either.
    server.clients[&2]
        .writer
        .as_ref()
        .unwrap()
        .render
        .try_send(Vec::new())
        .unwrap();
    server.render_and_stream();
    assert!(server.app.state.machine_presentation.displayed.is_none());
    server.handle_client_input_events(2, vec![crate::raw_input::RawInputEvent::Mouse(click)]);
    assert_eq!(server.app.state.active, Some(0));
    outputs[1].1.try_recv().unwrap();
    server.render_and_stream();
    outputs[1].1.try_recv().expect("fresh owner frame");
    let frame = server.app.state.displayed_machine_frame().unwrap();
    assert_eq!(frame.surface, Rect::new(0, 0, 36, 10));
    let target = frame
        .mobile
        .iter()
        .find_map(|(rect, hit)| {
            matches!(hit, MobileHit::Workspace(intent) if intent.target.workspace == second)
                .then_some(*rect)
        })
        .unwrap();
    server.handle_client_input_events(
        2,
        vec![crate::raw_input::RawInputEvent::Mouse(MouseEvent {
            column: target.x + 1,
            row: target.y,
            ..click
        })],
    );
    assert_eq!(server.app.state.active, Some(1));
    server.app.state.assert_invariants_for_test();
}

#[test]
fn identical_machine_grid_requires_enqueued_frame_for_changed_identity_and_generation() {
    for change in ["workspace", "incarnation", "generation"] {
        let mut state = AppState::test_new();
        state.workspaces = vec![crate::workspace::Workspace::test_new("same label")];
        state.ensure_test_terminals();
        state.active = Some(0);
        state.mode = app::Mode::Terminal;
        state.mouse_capture = true;
        // Preparation owns the machine projection; seed its catalog, not the derived rows.
        state
            .managed_view
            .catalog
            .push(crate::app::managed_view::CatalogEntry {
                info: serde_json::from_value(serde_json::json!({
                    "attachment_id": "fixture", "generation": 7, "phase": "ready",
                    "status_revision": 1, "target": "same remote", "session": "default",
                    "binary": "kitsune", "expected_incarnation": "old",
                    "discovered_incarnation": "old",
                    "requested_geometry": {"cols": 80, "rows": 24},
                    "observed_geometry": {"cols": 80, "rows": 24},
                    "modes": {"mouse_capture": false, "kitty_report_all": false,
                        "prefix_input_source": false},
                    "cache_valid": true, "first_cursor": 1, "last_cursor": 1, "error": null
                }))
                .unwrap(),
                inventory: Some(
                    serde_json::from_value(serde_json::json!({
                        "target": {"attachment_id": "fixture", "generation": 7},
                        "revision": 1, "age_ms": 0, "stale": false, "refreshing": false,
                        "error": null,
                        "runtime": {"runtime_control": {"version": 1},
                            "attachment_control": {"version": 1}, "incarnation": "old",
                            "session": "session", "version": "fixture", "protocol": 1,
                            "focused_workspace_id": null, "workspaces": []}
                    }))
                    .unwrap(),
                ),
            });
        let app = crate::app::test_support::app_from_state(state);
        let mut server = test_headless_server_with_app(app);
        let (writer, _control, output) = test_client_writer();
        let mut client = test_app_client(None, 1);
        client.terminal_size = (106, 30);
        client.writer = Some(writer);
        server.clients.insert(1, client);
        server.promote_client_to_foreground(1);
        server.resize_shared_runtime_to_effective_size_before_input();
        server.render_and_stream();
        let baseline = read_server_frame(output.try_recv().unwrap());
        assert_eq!(server.app.state.machine_inventories.len(), 1);
        assert_eq!(server.app.state.machine_inventories[0].generation, 7);
        let displayed = server.app.state.machine_presentation.displayed.clone();
        server.render_and_stream();
        assert!(output.try_recv().is_err(), "unchanged grid should skip");
        assert_eq!(server.app.state.machine_presentation.displayed, displayed);
        match change {
            "workspace" => server.app.state.workspaces[0].id.push_str("-replacement"),
            "incarnation" => {
                server.app.state.managed_view.catalog[0]
                    .inventory
                    .as_mut()
                    .unwrap()
                    .runtime
                    .as_mut()
                    .unwrap()
                    .incarnation = "new".into();
            }
            _ => {
                let entry = &mut server.app.state.managed_view.catalog[0];
                entry.info.generation += 1;
                entry.inventory.as_mut().unwrap().target.generation += 1;
            }
        }
        server.clients[&1]
            .writer
            .as_ref()
            .unwrap()
            .render
            .try_send(Vec::new())
            .unwrap();
        server.render_and_stream();
        assert_ne!(server.app.state.machine_presentation.computed, displayed);
        assert_eq!(
            server.app.state.machine_presentation.displayed, displayed,
            "unsent semantics must not be adopted"
        );
        output.try_recv().unwrap();
        server.render_and_stream();
        // read_server_frame also requires a full baseline, not a weakened diff.
        let fresh = read_server_frame(
            output
                .try_recv()
                .expect("identity-only frame must be enqueued"),
        );
        assert_eq!(fresh.cells, baseline.cells);
        assert_eq!(fresh.cursor, baseline.cursor);
        assert_eq!(fresh.hyperlinks, baseline.hyperlinks);
        assert_eq!(
            server.app.state.machine_presentation.displayed,
            server.app.state.machine_presentation.computed
        );
        assert_ne!(server.app.state.machine_presentation.displayed, displayed);
        let committed = server.app.state.machine_presentation.displayed.clone();
        server.render_and_stream();
        assert!(
            output.try_recv().is_err(),
            "unchanged committed semantics should skip again"
        );
        assert_eq!(server.app.state.machine_presentation.displayed, committed);
    }
}

#[tokio::test]
async fn background_profiles_preserve_copy_search_but_foreground_geometry_invalidates_it() {
    let mut state = AppState::test_new();
    state.workspaces = vec![crate::workspace::Workspace::test_new("copy-search")];
    state.active = Some(0);
    state.ensure_test_terminals();
    let pane = state.workspaces[0].tabs[0].root_pane;
    let terminal_id = state.terminal_id_for_pane(0, pane).unwrap();
    let mut app = crate::app::test_support::app_from_state(state);
    app.terminal_runtimes.insert(
        terminal_id.clone(),
        crate::terminal::TerminalRuntime::test_with_screen_bytes(120, 40, b""),
    );
    let mut server = test_headless_server_with_app(app);
    let mut outputs = Vec::new();
    for (id, embedded_app) in [(1, false), (2, true)] {
        let (writer, control, output) = test_client_writer();
        let mut client = test_app_client(None, id);
        client.embedded_app = embedded_app;
        client.terminal_size = (120, 40);
        client.writer = Some(writer);
        server.clients.insert(id, client);
        outputs.push((control, output));
    }
    for foreground in [1, 2] {
        server.promote_client_to_foreground(foreground);
        server.resize_shared_runtime_to_effective_size();
        server
            .app
            .terminal_runtimes
            .get(&terminal_id)
            .unwrap()
            .test_process_pty_bytes(b"\x1b[2J\x1b[Halpha needle\r\nbeta needle");
        server
            .app
            .state
            .enter_copy_mode(&server.app.terminal_runtimes);
        for code in [KeyCode::Char('/')]
            .into_iter()
            .chain("needle".chars().map(KeyCode::Char))
            .chain([KeyCode::Enter])
        {
            server
                .app
                .handle_copy_mode_key(crate::input::TerminalKey::new(code, KeyModifiers::NONE));
        }
        let search = server.app.state.copy_mode.as_ref().unwrap().search.clone();
        assert_eq!(search.matches.len(), 2);
        assert!(search.current.is_some());
        let background = if foreground == 1 { 2 } else { 1 };
        for size in [(120, 40), (44, 12)] {
            server.clients.get_mut(&background).unwrap().terminal_size = size;
            server.render_and_stream();
            for (_, output) in &outputs {
                let _ = output.try_recv();
            }
            assert_eq!(server.app.state.copy_mode.as_ref().unwrap().search, search);
        }
        server.clients.get_mut(&foreground).unwrap().terminal_size = (100, 30);
        server.sync_foreground_client_state();
        server.resize_shared_runtime_to_effective_size();
        let changed = &server.app.state.copy_mode.as_ref().unwrap().search;
        assert_ne!(changed.geometry, search.geometry);
        assert!(changed.matches.is_empty());
        assert!(changed.current.is_none());
        for client in server.clients.values_mut() {
            client.terminal_size = (120, 40);
        }
    }
}

#[test]
fn client_render_projects_key_hints_help_and_diagnostics_without_changing_foreground_state() {
    let mut server = test_headless_server();
    server.app.state.workspaces = vec![crate::workspace::Workspace::test_new("keys")];
    server.app.state.active = Some(0);
    server.app.state.ensure_test_terminals();
    server.server_keybindings.prefix = (KeyCode::Char('a'), KeyModifiers::CONTROL);
    server.server_keybindings.keybinds.help = crate::config::ActionKeybinds::prefix("f7");
    let mut local = server.server_keybindings.clone();
    local.prefix = (KeyCode::Char('z'), KeyModifiers::CONTROL);
    local.keybinds.help = crate::config::ActionKeybinds::prefix("f8");
    server.server_config_diagnostic = Some("SERVER_BINDING_DIAGNOSTIC".into());
    server.server_config_diagnostic_without_keybindings = Some("SERVER_GENERAL_DIAGNOSTIC".into());
    server.app.state.config_diagnostic = server.server_config_diagnostic.clone();
    let mut outputs = Vec::new();
    for (id, embedded_app) in [(1, false), (2, true)] {
        let (writer, control, output) = test_client_writer();
        let mut client = test_app_client(None, id);
        client.embedded_app = embedded_app;
        client.terminal_size = (120, 40);
        client.keybindings = (!embedded_app).then(|| Box::new(local.clone()));
        client.writer = Some(writer);
        server.clients.insert(id, client);
        outputs.push((control, output));
    }
    for foreground in [1, 2] {
        server.promote_client_to_foreground(foreground);
        server.resize_shared_runtime_to_effective_size();
        for mode in [app::Mode::Prefix, app::Mode::KeybindHelp] {
            server.app.state.mode = mode;
            server.app.state.keybind_help.search_focused = true;
            let saved = app_keybindings(&server.app);
            let diagnostic = server.app.state.config_diagnostic.clone();
            server.render_and_stream();
            for (idx, (_, output)) in outputs.iter().enumerate() {
                let text = frame_text(&read_server_frame(output.try_recv().expect("client frame")));
                let (expected, other, expected_diagnostic) = if idx == 0 {
                    (
                        &local,
                        &server.server_keybindings,
                        "SERVER_GENERAL_DIAGNOSTIC",
                    )
                } else {
                    (
                        &server.server_keybindings,
                        &local,
                        "SERVER_BINDING_DIAGNOSTIC",
                    )
                };
                assert!(
                    text.contains(&crate::config::format_key_combo(expected.prefix)),
                    "{text}"
                );
                assert!(
                    !text.contains(&crate::config::format_key_combo(other.prefix)),
                    "{text}"
                );
                assert!(text.contains(expected_diagnostic), "{text}");
                if mode == app::Mode::KeybindHelp {
                    assert!(
                        text.contains(&expected.keybinds.help.label().unwrap()),
                        "{text}"
                    );
                    assert!(
                        !text.contains(&other.keybinds.help.label().unwrap()),
                        "{text}"
                    );
                } else {
                    assert!(
                        text.contains(&format!(
                            "{} keybinds",
                            expected.keybinds.help.prefix_rhs_label().unwrap()
                        )),
                        "{text}"
                    );
                }
            }
            let restored = app_keybindings(&server.app);
            assert_eq!(restored.prefix, saved.prefix);
            assert_eq!(restored.keybinds.help, saved.keybinds.help);
            assert_eq!(server.app.state.config_diagnostic, diagnostic);
            assert_eq!(server.app.state.mode, mode);
            assert_eq!(server.app.state.keybind_help.scroll, 0);
            assert!(server.app.state.keybind_help.query.is_empty());
            assert!(server.app.state.keybind_help.search_focused);
        }
    }
    // The embedded hints must agree with the keys actually used on promotion.
    server.promote_client_to_foreground(1);
    server.app.state.mode = app::Mode::Terminal;
    server.handle_client_input_events(
        2,
        vec![crate::raw_input::RawInputEvent::Key(
            crate::input::TerminalKey::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
        )],
    );
    assert_eq!(server.foreground_client_id, Some(2));
    assert_eq!(server.app.state.mode, app::Mode::Prefix);
    server.handle_client_input_events(
        2,
        vec![crate::raw_input::RawInputEvent::Key(
            crate::input::TerminalKey::new(KeyCode::F(7), KeyModifiers::NONE),
        )],
    );
    assert_eq!(server.app.state.mode, app::Mode::KeybindHelp);
}

#[test]
fn alternating_profiles_render_independently_and_preserve_shared_navigation() {
    for background_size in [(106, 30), (44, 6)] {
        let mut state = AppState::test_with_adversarial_identity_state();
        state.mode = app::Mode::Terminal;
        state
            .workspaces
            .push(crate::workspace::Workspace::test_new("shared-second"));
        state.ensure_test_terminals();
        let app = crate::app::test_support::app_from_state(state);
        let mut server = test_headless_server_with_app(app);
        let mut outputs = Vec::new();
        for (client_id, embedded_app) in [(1, false), (2, true)] {
            let (writer, control, render) = test_client_writer();
            assert!(server.handle_server_event(ServerEvent::ClientConnected {
                client_id,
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
            assert_eq!(server.clients[&client_id].embedded_app, embedded_app);
            outputs.push((control, render));
        }
        for foreground in [1, 2, 1, 2] {
            let background = if foreground == 1 { 2 } else { 1 };
            server.clients.get_mut(&foreground).unwrap().terminal_size = (106, 30);
            server.clients.get_mut(&background).unwrap().terminal_size = background_size;
            server.promote_client_to_foreground(foreground);
            server.resize_shared_runtime_to_effective_size_before_input();
            assert_eq!(server.app.state.embedded_app, foreground == 2);
            assert_eq!(
                server.app.state.view.sidebar_rect.width == 0,
                foreground == 2
            );

            // Navigation is session-owned, not captured by either presentation.
            let workspace = usize::from(foreground == 2);
            server.app.state.switch_workspace(workspace);
            let focused = server.app.state.workspaces[workspace].focused_pane_id();
            let active_tab = server.app.state.workspaces[workspace].active_tab;
            server.app.state.workspace_scroll = 0;
            server.app.state.mobile_switcher_scroll = 1000;
            server.render_and_stream();
            for (idx, (_, output)) in outputs.iter().enumerate() {
                let frame = read_server_frame(output.try_recv().expect("client frame"));
                let expected_size = if idx as u64 + 1 == foreground {
                    (106, 30)
                } else {
                    background_size
                };
                assert_eq!((frame.width, frame.height), expected_size);
                if expected_size.0 == 106 {
                    assert_eq!(frame_text(&frame).contains("Local"), idx == 0);
                }
            }
            assert_eq!(server.app.state.embedded_app, foreground == 2);
            assert_eq!(
                server.app.state.view.sidebar_rect.width == 0,
                foreground == 2
            );
            assert_eq!(server.app.state.mobile_switcher_scroll, 1000);
            assert!(!server.app.state.sidebar_collapsed);
            assert_eq!(server.app.state.active, Some(workspace));
            assert_eq!(
                server.app.state.workspaces[workspace].active_tab,
                active_tab
            );
            assert_eq!(
                server.app.state.workspaces[workspace].focused_pane_id(),
                focused
            );
            server.app.state.assert_invariants_for_test();
            let displayed = server.app.state.integration_views_displayed.clone();
            let computed = server.app.state.integration_views_computed.clone();
            let sections = server.app.state.sidebar_sections.clone();
            // Repeating background projection cannot steal the foreground fence.
            server.render_and_stream();
            for (_, output) in &outputs {
                let _ = output.try_recv();
            }
            assert_eq!(server.app.state.integration_views_displayed, displayed);
            assert_eq!(server.app.state.integration_views_computed, computed);
            assert_eq!(server.app.state.sidebar_sections, sections);
        }
        server.remove_client_and_resize_if_needed(2);
        assert_eq!(server.foreground_client_id, Some(1));
        assert!(!server.app.state.embedded_app);
        assert!(!server.app.state.sidebar_collapsed);
        server.remove_client_and_resize_if_needed(1);
        assert_eq!(server.foreground_client_id, None);
        assert!(!server.app.state.embedded_app);
    }
}

#[test]
fn embedded_registration_and_foreground_sync_force_server_bindings() {
    let mut server = test_headless_server();
    let mut local = server.server_keybindings.clone();
    local.prefix = (KeyCode::Char('z'), KeyModifiers::ALT);
    let server_prefix = server.server_keybindings.prefix;
    let (writer, _control, _render) = test_client_writer();
    server.handle_server_event(ServerEvent::ClientConnected {
        client_id: 1,
        cols: 80,
        rows: 24,
        cell_width_px: 0,
        cell_height_px: 0,
        render_encoding: RenderEncoding::SemanticFrame,
        keybindings: Some(Box::new(local.clone())),
        direct_attach_requested: false,
        embedded_app: true,
        writer,
    });
    assert!(server.clients[&1].keybindings.is_none());
    assert_eq!(
        (server.app.state.prefix_code, server.app.state.prefix_mods),
        server_prefix
    );
    // Also protect foreground installation for in-memory/test-created connections.
    server.clients.get_mut(&1).unwrap().keybindings = Some(Box::new(local));
    server.sync_foreground_client_state();
    assert_eq!(
        (server.app.state.prefix_code, server.app.state.prefix_mods),
        server_prefix
    );
    server.remove_client_and_resize_if_needed(1);
    assert!(!server.app.state.embedded_app);
    assert_eq!(
        (server.app.state.prefix_code, server.app.state.prefix_mods),
        server_prefix
    );
}

#[test]
fn embedded_sidebar_toggle_is_a_noop_through_live_input() {
    let mut server = test_headless_server();
    server.server_keybindings.keybinds.toggle_sidebar = crate::config::ActionKeybinds::prefix("g");
    let mut embedded = test_app_client(None, 1);
    embedded.embedded_app = true;
    server.clients.insert(1, embedded);
    server.promote_client_to_foreground(1);
    for collapsed in [false, true] {
        server.app.state.sidebar_collapsed = collapsed;
        server.app.state.mode = app::Mode::Navigate;
        server.handle_client_input_events(
            1,
            vec![crate::raw_input::RawInputEvent::Key(
                crate::input::TerminalKey::new(KeyCode::Char('g'), KeyModifiers::NONE),
            )],
        );
        assert_eq!(server.app.state.sidebar_collapsed, collapsed);
        assert_eq!(server.app.state.mode, app::Mode::Navigate);
    }
}

#[test]
fn embedded_mouse_at_column_zero_promotes_and_uses_own_geometry_before_dispatch() {
    for size in [(106, 30), (44, 12)] {
        let mut state = AppState::test_new();
        let mut workspace = crate::workspace::Workspace::test_new("mouse");
        let left = workspace.tabs[0].root_pane;
        let right = workspace.test_split(ratatui::layout::Direction::Horizontal);
        state.workspaces = vec![workspace];
        state.active = Some(0);
        state.selected = 0;
        state.mode = app::Mode::Terminal;
        state.mouse_capture = true;
        state.ensure_test_terminals();
        let app = crate::app::test_support::app_from_state(state);
        let mut server = test_headless_server_with_app(app);
        server.clients.insert(1, test_app_client(None, 1));
        let mut embedded = test_app_client(None, 2);
        embedded.embedded_app = true;
        embedded.terminal_size = size;
        server.clients.insert(2, embedded);
        server.promote_client_to_foreground(1);
        server.resize_shared_runtime_to_effective_size();
        assert_eq!(
            server.app.state.workspaces[0].focused_pane_id(),
            Some(right)
        );
        assert!(server.app.state.view.sidebar_rect.width > 0);
        server.handle_client_input_events(
            2,
            vec![crate::raw_input::RawInputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 5,
                modifiers: KeyModifiers::NONE,
            })],
        );
        assert_eq!(server.foreground_client_id, Some(2));
        assert!(server.app.state.embedded_app);
        assert_eq!(
            server.app.state.view.layout,
            crate::app::state::ViewLayout::Desktop
        );
        assert_eq!(server.app.state.view.terminal_area.x, 0);
        assert_eq!(server.app.state.workspaces[0].focused_pane_id(), Some(left));
        assert!(server.app.state.workspace_press.is_none());
        server.app.state.assert_invariants_for_test();
    }
}
