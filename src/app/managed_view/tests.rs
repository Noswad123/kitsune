use super::*;
use crate::app::test_support::app_from_state;
use crate::raw_input::{RawInputEnvelope, RawInputFramer};
use std::time::{Duration, Instant};

fn raw(app: &mut App, source: u64, bytes: &[u8]) {
    let mut framer = RawInputFramer::default();
    app.route_client_envelopes_from(source, framer.push_preserving(bytes), false);
}

fn mouse(app: &mut App, source: u64, x: u16, y: u16, kind: MouseEventKind) {
    app.route_client_envelopes_from(
        source,
        vec![RawInputEnvelope {
            event: RawInputEvent::Mouse(crossterm::event::MouseEvent {
                column: x,
                row: y,
                kind,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }),
            bytes: None,
        }],
        false,
    );
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    app.prepare_managed_view(false);
    let (buffer, _) = crate::server::render_stream::render_virtual_with_runtime_registry(
        &mut app.state,
        &app.terminal_runtimes,
        Rect::new(0, 0, width, height),
        true,
        Default::default(),
    );
    app.state.commit_integration_views_render();
    app.state.commit_managed_render();
    buffer
}

fn outer_control_app(mode: Mode) -> App {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.select_content(
        1,
        SelectedContent::Managed(ManagedAttachmentTarget {
            target: AttachmentTarget {
                attachment_id: "no-transport".into(),
                generation: 1,
            },
            runtime: RuntimeId::Remote {
                endpoint: "fixture".into(),
                session: "default".into(),
                incarnation: "owner".into(),
            },
        }),
    );
    app.state.mode = mode;
    app.state.managed_view.presentation.outer_control = true;
    app
}

fn navigator_catalog(host: &str, attachment: &str, hierarchy: bool) -> CatalogEntry {
    let info = AttachmentInfo {
        attachment_id: attachment.into(),
        generation: 7,
        phase: AttachmentPhase::Ready,
        status_revision: 1,
        target: host.into(),
        session: "session".into(),
        binary: "kitsune".into(),
        expected_incarnation: "owner".into(),
        discovered_incarnation: Some("owner".into()),
        requested_geometry: AttachmentGeometry { cols: 80, rows: 24 },
        observed_geometry: None,
        modes: Default::default(),
        cache_valid: true,
        first_cursor: None,
        last_cursor: None,
        error: None,
    };
    let mut runtime: RuntimeDescription = serde_json::from_value(serde_json::json!({
        "runtime_control":{"version":1}, "attachment_control":{"version":1},
        "attachment_input_fence":{"version":1}, "incarnation":"owner", "session":"session",
        "version":"fixture", "protocol":18, "focused_workspace_id":"w1",
        "workspaces":[{"workspace_id":"w1", "label":"workspace", "tabs":[
            {"tab_id":"t1", "label":"tab", "panes":[
                {"pane_id":"p1", "label":"shell", "terminal_id":"terminal", "runtime_generation":"generation"}
            ]}
        ]}]
    })).unwrap();
    runtime.runtime_navigation = hierarchy.then_some(RuntimeNavigationDescriptor { version: 1 });
    CatalogEntry {
        inventory: Some(AttachmentInventory {
            target: target(&info),
            revision: 1,
            runtime: Some(runtime),
            age_ms: Some(0),
            stale: false,
            refreshing: false,
            error: None,
        }),
        info,
    }
}

fn remote_pane_intent(app: &App) -> super::super::state::NavigatorTarget {
    app.state
        .navigator_rows_from(&app.terminal_runtimes)
        .into_iter()
        .find(|row| {
            matches!(
                row.target,
                super::super::state::NavigatorTarget::Remote {
                    focus: RuntimeFocusTarget::Pane { .. },
                    ..
                }
            )
        })
        .unwrap()
        .target
}

#[test]
fn explicit_remote_selection_reveals_names_but_refresh_respects_manual_folding() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.state.mode = Mode::Terminal;
    let mut entry = navigator_catalog("megatron", "remote", true);
    let runtime = entry.inventory.as_mut().unwrap().runtime.as_mut().unwrap();
    runtime.workspaces[0].label = "remote-name".into();
    let selected = ManagedAttachmentTarget {
        target: target(&entry.info),
        runtime: runtime_id(
            &entry.info,
            entry.inventory.as_ref().unwrap().runtime.as_ref().unwrap(),
        ),
    };
    app.state.managed_view.catalog = vec![entry, navigator_catalog("other", "other", true)];
    app.prepare_managed_view(false);
    assert!(app.state.machine_presentation.expanded.is_empty());

    app.select_content(2, SelectedContent::Managed(selected.clone()));
    assert!(app.state.machine_presentation.expanded.is_empty());
    app.state.embedded_app = true;
    app.select_content(1, SelectedContent::Managed(selected.clone()));
    assert!(app.state.machine_presentation.expanded.is_empty());
    app.state.embedded_app = false;

    app.select_content(1, SelectedContent::Managed(selected.clone()));
    assert_eq!(app.state.machine_presentation.expanded.len(), 1);
    assert!(app
        .state
        .machine_presentation
        .expanded
        .contains(&selected.runtime));
    let text = |buffer: Buffer| {
        buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };
    assert!(text(draw(&mut app, 120, 40)).contains("remote-name"));

    app.state
        .machine_presentation
        .expanded
        .remove(&selected.runtime);
    assert!(!text(draw(&mut app, 120, 40)).contains("remote-name"));
    assert!(!app
        .state
        .machine_presentation
        .expanded
        .contains(&selected.runtime));

    let displayed = DisplayedManaged {
        selected: selected.clone(),
        rect: Rect::new(26, 0, 94, 40),
        geometry: Some(AttachmentGeometry { cols: 94, rows: 40 }),
        sequence: app.state.managed_view.presentation.selection_sequence,
    };
    app.state.managed_view.presentation.displayed = Some(displayed.clone());
    let sequence = app.state.managed_view.presentation.selection_sequence;
    let focus = app.state.current_pane_focus_target();
    app.full_redraw_pending = false;
    app.select_content(1, SelectedContent::Managed(selected.clone()));
    assert!(app.full_redraw_pending);
    assert_eq!(
        app.state.managed_view.presentation.selection_sequence,
        sequence
    );
    assert_eq!(
        app.state.managed_view.presentation.displayed,
        Some(displayed)
    );
    assert_eq!(app.state.current_pane_focus_target(), focus);
    assert_eq!(app.state.machine_presentation.expanded.len(), 1);
    assert!(app
        .state
        .machine_presentation
        .expanded
        .contains(&selected.runtime));
    assert!(text(draw(&mut app, 120, 40)).contains("remote-name"));
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_remote_fences_reject_reconnect_replacement_and_moved_ancestry() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.managed_view.catalog = vec![navigator_catalog("host", "attachment", true)];
    app.state.open_navigator_from(&app.terminal_runtimes);
    let intent = remote_pane_intent(&app);
    assert!(valid_navigator_remote(&app.state.managed_view.catalog, &intent).is_some());
    let original = app.state.managed_view.catalog.clone();
    for mutation in [
        "attachment",
        "incarnation",
        "workspace",
        "tab",
        "pane",
        "terminal",
        "generation",
        "stale",
        "capability",
    ] {
        app.state.managed_view.catalog = original.clone();
        let entry = &mut app.state.managed_view.catalog[0];
        let inventory = entry.inventory.as_mut().unwrap();
        let runtime = inventory.runtime.as_mut().unwrap();
        match mutation {
            "attachment" => entry.info.generation += 1,
            "incarnation" => runtime.incarnation = "replacement".into(),
            "workspace" => runtime.workspaces[0].workspace_id = "moved".into(),
            "tab" => runtime.workspaces[0].tabs[0].tab_id = "moved".into(),
            "pane" => runtime.workspaces[0].tabs[0].panes[0].pane_id = "other".into(),
            "terminal" => runtime.workspaces[0].tabs[0].panes[0].terminal_id = "replacement".into(),
            "generation" => {
                runtime.workspaces[0].tabs[0].panes[0].runtime_generation =
                    Some("replacement".into())
            }
            "stale" => inventory.stale = true,
            "capability" => runtime.runtime_navigation = None,
            _ => unreachable!(),
        }
        assert!(
            valid_navigator_remote(&app.state.managed_view.catalog, &intent).is_none(),
            "{mutation}"
        );
        // Refresh never replaces the already displayed intent with a newly indexed target.
        assert_eq!(remote_pane_intent(&app), intent);
    }
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_mixed_remote_ids_search_expansion_and_legacy_are_namespaced() {
    use super::super::state::{NavigatorScope, NavigatorTarget};
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.managed_view.catalog = vec![
        navigator_catalog("alpha", "a", true),
        navigator_catalog("beta", "b", true),
        navigator_catalog("legacy", "c", false),
    ];
    app.state.open_navigator_from(&app.terminal_runtimes);
    let rows = app.state.navigator_rows_from(&app.terminal_runtimes);
    let panes: Vec<_> = rows
        .iter()
        .filter(|row| {
            matches!(
                row.target,
                NavigatorTarget::Remote {
                    focus: RuntimeFocusTarget::Pane { .. },
                    ..
                }
            )
        })
        .collect();
    assert_eq!(panes.len(), 2);
    assert_ne!(panes[0].target, panes[1].target);
    let legacy: Vec<_> = rows
        .iter()
        .filter(|row| row.search_text.contains("legacy"))
        .collect();
    assert_eq!(legacy.len(), 1);
    assert!(legacy[0].meta.contains("Workspace only"));
    app.state.navigator.selected = rows.iter().position(|row| matches!(&row.target, NavigatorTarget::Remote { attachment, focus: RuntimeFocusTarget::Workspace { .. }, .. } if attachment.attachment_id == "a")).unwrap();
    app.state
        .toggle_selected_navigator_workspace_from(&app.terminal_runtimes);
    let collapsed = app.state.navigator_rows_from(&app.terminal_runtimes);
    assert!(!collapsed.iter().any(|row| matches!(&row.target, NavigatorTarget::Remote { attachment, focus: RuntimeFocusTarget::Pane { .. }, .. } if attachment.attachment_id == "a")));
    assert!(collapsed.iter().any(|row| matches!(&row.target, NavigatorTarget::Remote { attachment, focus: RuntimeFocusTarget::Pane { .. }, .. } if attachment.attachment_id == "b")));
    app.state.navigator.query = "alpha session".into();
    let searched = app.state.navigator_rows_from(&app.terminal_runtimes);
    assert_eq!(
        searched
            .iter()
            .filter(|row| matches!(row.target, NavigatorTarget::Remote { .. }))
            .count(),
        3
    );
    app.state.navigator.query.clear();
    app.state.navigator.scope = NavigatorScope::Agents;
    assert!(app
        .state
        .navigator_rows_from(&app.terminal_runtimes)
        .iter()
        .all(|row| !matches!(row.target, NavigatorTarget::Remote { .. })));
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_remote_reorder_and_refresh_cannot_retarget_accept_before_redraw() {
    use super::super::state::NavigatorTarget;
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.managed_view.catalog = vec![
        navigator_catalog("alpha", "a", true),
        navigator_catalog("beta", "b", true),
    ];
    app.state.open_navigator_from(&app.terminal_runtimes);
    let intent = remote_pane_intent(&app);
    app.state.navigator.selected = app
        .state
        .navigator_rows_from(&app.terminal_runtimes)
        .iter()
        .position(|row| row.target == intent)
        .unwrap();
    app.state.managed_view.catalog.reverse();
    app.state.managed_view.catalog[1].info.generation += 1;
    assert!(app
        .state
        .accept_navigator_selection_from(&app.terminal_runtimes));
    assert_eq!(
        app.state.managed_view.request_navigate,
        Some(intent.clone())
    );
    app.process_managed_requests(app.state.managed_view.source);
    assert!(app.state.managed_view.presentation.pending_focus.is_none());
    assert_eq!(app.state.mode, Mode::Navigator);
    assert!(
        matches!(intent, NavigatorTarget::Remote { attachment, .. } if attachment.attachment_id == "a")
    );
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_mouse_accept_uses_frozen_row_after_catalog_reorder() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.state.managed_view.catalog = vec![
        navigator_catalog("alpha", "a", true),
        navigator_catalog("beta", "b", true),
    ];
    let workspace_count = app.state.workspaces.len();
    app.open_outer_navigator(1);
    let intent = remote_pane_intent(&app);
    app.state.navigator.selected = app
        .state
        .navigator_rows_from(&app.terminal_runtimes)
        .iter()
        .position(|row| row.target == intent)
        .unwrap();
    draw(&mut app, 120, 36);
    app.state
        .ensure_navigator_selection_visible_from(&app.terminal_runtimes);
    let rows = app.state.navigator_rows_from(&app.terminal_runtimes);
    let lines = crate::app::state::navigator_display_lines(&rows);
    let line =
        crate::app::state::navigator_display_index_of_row(&lines, app.state.navigator.selected)
            .unwrap();
    let body = app.state.navigator_body_rect();
    let y = body.y + (line - app.state.navigator.scroll) as u16;
    app.state.managed_view.catalog.reverse();
    // Acceptance after this refresh must fail, not select the newly indexed beta pane.
    app.state.managed_view.catalog[1].info.generation += 1;
    mouse(
        &mut app,
        1,
        body.x + 6,
        y,
        MouseEventKind::Down(MouseButton::Left),
    );
    assert!(app.state.managed_view.presentation.pending_focus.is_none());
    assert_eq!(app.state.mode, Mode::Navigator);
    assert_eq!(remote_pane_intent(&app), intent);
    assert_eq!(app.state.workspaces.len(), workspace_count);
    assert!(app.attachments.list().is_empty());
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_local_accept_from_managed_resolves_before_native_projection() {
    use super::super::state::NavigatorTarget;
    let mut app = outer_control_app(Mode::Terminal);
    app.open_outer_navigator(1);
    let rows = app.state.navigator_rows_from(&app.terminal_runtimes);
    let index = rows
        .iter()
        .position(|row| matches!(row.target, NavigatorTarget::Pane { .. }))
        .unwrap();
    let intent = rows[index].target.clone();
    let expected = app
        .state
        .resolve_navigator_local_target(&intent, &app.terminal_runtimes)
        .unwrap();
    let NavigatorTarget::Pane {
        ws_idx, pane_id, ..
    } = expected
    else {
        unreachable!()
    };
    let workspace_id = app.state.workspaces[ws_idx].id.clone();
    app.state.navigator.selected = index;
    app.state.workspaces.reverse();
    assert!(app
        .state
        .accept_navigator_selection_from(&app.terminal_runtimes));
    assert!(app.state.managed_active());
    app.process_managed_requests(1);
    assert_eq!(
        app.state.managed_view.presentation.content,
        SelectedContent::Native
    );
    let active = &app.state.workspaces[app.state.active.unwrap()];
    assert_eq!(active.id, workspace_id);
    assert_eq!(active.focused_pane_id(), Some(pane_id));
    assert_eq!(app.state.mode, Mode::Terminal);
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_cancel_preserves_surface_and_open_obsoletes_pending_selection() {
    let mut app = outer_control_app(Mode::Terminal);
    let previous = app.state.managed_view.presentation.content.clone();
    let SelectedContent::Managed(selected) = previous.clone() else {
        unreachable!()
    };
    let sequence = app.state.managed_view.presentation.selection_sequence;
    let runtime = selected.runtime.clone();
    app.state.managed_view.presentation.pending_focus = Some(PendingFocus {
        operation: AttachmentOperationRef {
            target: selected.target.clone(),
            operation_id: "obsolete".into(),
        },
        selected,
        sequence,
        focus: Some(RuntimeFocusTarget::Workspace {
            workspace_id: "w1".into(),
        }),
    });
    let queued_focus = WorkspaceIntent {
        target: machines::WorkspaceRef {
            runtime,
            workspace: "w1".into(),
        },
        generation: 1,
    };
    app.state.managed_view.request_focus = Some(queued_focus.clone());
    app.state.managed_view.presentation.remote_press = Some(queued_focus);
    app.state.managed_view.request_navigate =
        Some(super::super::state::NavigatorTarget::Workspace { ws_idx: 0 });
    app.state.managed_view.presentation.outer_control = false;
    app.open_outer_navigator(2);
    assert!(app.state.managed_view.presentation.pending_focus.is_some());
    assert!(app.state.managed_view.request_focus.is_some());
    assert!(app.state.managed_view.request_navigate.is_some());
    assert_eq!(
        app.state.managed_view.presentation.selection_sequence,
        sequence
    );
    assert_eq!(app.state.mode, Mode::Terminal);
    app.open_outer_navigator(1);
    assert!(app.state.managed_view.presentation.pending_focus.is_none());
    assert!(app.state.managed_view.presentation.remote_press.is_none());
    assert!(app.state.managed_view.request_focus.is_none());
    assert!(app.state.managed_view.request_navigate.is_none());
    assert_ne!(
        app.state.managed_view.presentation.selection_sequence,
        sequence
    );
    assert!(!app.state.managed_view.presentation.outer_control);
    super::super::input::handle_navigator_key(
        &mut app.state,
        &app.terminal_runtimes,
        crossterm::event::KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE),
    );
    assert_eq!(app.state.managed_view.presentation.content, previous);
    assert_eq!(app.state.mode, Mode::Terminal);
    app.state.assert_invariants_for_test();
}

#[test]
fn navigator_presentation_is_private_for_native_and_managed_clients() {
    let mut app = outer_control_app(Mode::Terminal);
    app.open_outer_navigator(1);
    app.state.navigator.query = "first-client".into();
    let first = app.capture_managed_client();
    app.project_managed_client(2, &ClientPresentation::default(), false);
    assert_ne!(app.state.mode, Mode::Navigator);
    assert!(app.state.navigator.snapshot.is_none());
    app.open_outer_navigator(2);
    app.state.navigator.query = "second-client".into();
    let second = app.capture_managed_client();
    app.project_managed_client(1, &first, false);
    assert_eq!(app.state.mode, Mode::Navigator);
    assert_eq!(app.state.navigator.query, "first-client");
    app.project_managed_client(2, &second, false);
    assert_eq!(app.state.mode, Mode::Navigator);
    assert_eq!(app.state.navigator.query, "second-client");
    app.state.assert_invariants_for_test();
}

#[test]
fn native_navigator_projection_restores_live_help_or_menu_base() {
    for first_mode in [Mode::KeybindHelp, Mode::GlobalMenu] {
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.project_managed_client(1, &ClientPresentation::default(), false);
        app.state.open_navigator_from(&app.terminal_runtimes);
        app.state.navigator.query = "first-private-query".into();
        app.state.navigator.selected = 1;
        app.state.mode = first_mode;
        app.state.keybind_help.query = "first-help-query".into();
        app.state.keybind_help.scroll = 7;
        app.state.keybind_help.search_focused = true;
        app.state.global_menu.highlighted = 2;
        let first = app.capture_managed_client();

        // An uncaptured Native profile retains the existing Native modal fallback.
        app.project_managed_client(2, &ClientPresentation::default(), false);
        assert_eq!(app.state.mode, first_mode);
        assert_eq!(app.state.keybind_help.query, "first-help-query");
        assert_eq!(app.state.global_menu.highlighted, 2);
        app.open_outer_navigator(2);
        app.state.navigator.query = "second-private-query".into();
        app.state.navigator.selected = 0;
        app.state.navigator.snapshot.as_mut().unwrap()[0].label = "second-private-row".into();
        app.state.keybind_help.query = "second-help-query".into();
        app.state.keybind_help.scroll = 3;
        app.state.keybind_help.search_focused = false;
        app.state.global_menu.highlighted = 1;
        let second = app.capture_managed_client();
        assert_ne!(
            first.dialogs.navigator.snapshot,
            second.dialogs.navigator.snapshot
        );

        for _ in 0..2 {
            app.project_managed_client(1, &first, false);
            assert_eq!(app.state.mode, first_mode);
            assert!(app.state.managed_view.native_navigator_base.is_none());
            assert_eq!(app.state.keybind_help.query, "first-help-query");
            assert_eq!(app.state.keybind_help.scroll, 7);
            assert!(app.state.keybind_help.search_focused);
            assert_eq!(app.state.global_menu.highlighted, 2);
            assert_eq!(app.state.navigator.query, "first-private-query");
            assert_eq!(app.state.navigator.selected, 1);
            assert_eq!(
                app.state.navigator.snapshot,
                first.dialogs.navigator.snapshot
            );
            assert_eq!(
                app.state.managed_view.presentation.content,
                SelectedContent::Native
            );

            app.project_managed_client(2, &second, false);
            assert_eq!(app.state.mode, Mode::Navigator);
            assert!(app.state.managed_view.native_navigator_base.is_some());
            assert_eq!(app.state.keybind_help.query, "second-help-query");
            assert_eq!(app.state.keybind_help.scroll, 3);
            assert!(!app.state.keybind_help.search_focused);
            assert_eq!(app.state.global_menu.highlighted, 1);
            assert_eq!(app.state.navigator.query, "second-private-query");
            assert_eq!(app.state.navigator.selected, 0);
            assert_eq!(
                app.state.navigator.snapshot,
                second.dialogs.navigator.snapshot
            );
            assert_eq!(
                app.state.managed_view.presentation.content,
                SelectedContent::Native
            );
        }
        app.state.assert_invariants_for_test();
    }
}

#[test]
fn ordinary_native_and_embedded_projection_preserves_current_shared_modes_and_dialogs() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.state.mode = Mode::KeybindHelp;
    app.state.keybind_help.query = "stale-help-query".into();
    app.state.global_menu.highlighted = 2;
    let stale_help = app.capture_managed_client();
    app.state.mode = Mode::Prefix;
    let stale_prefix = app.capture_managed_client();

    for mode in [Mode::Prefix, Mode::KeybindHelp, Mode::GlobalMenu] {
        app.state.mode = mode;
        app.state.keybind_help.query = "current-shared-query".into();
        app.state.keybind_help.scroll = 9;
        app.state.keybind_help.search_focused = true;
        app.state.global_menu.highlighted = 1;
        for (source, saved, embedded) in [
            (2, &stale_help, false),
            (3, &stale_prefix, true),
            (1, &stale_prefix, false),
        ] {
            app.project_managed_client(source, saved, embedded);
            assert_eq!(app.state.mode, mode);
            assert_eq!(app.state.keybind_help.query, "current-shared-query");
            assert_eq!(app.state.keybind_help.scroll, 9);
            assert!(app.state.keybind_help.search_focused);
            assert_eq!(app.state.global_menu.highlighted, 1);
            assert!(app.state.managed_view.native_navigator_base.is_none());
        }
    }
    app.state.assert_invariants_for_test();
}

#[test]
fn native_navigator_projection_uses_current_base_not_stale_native_modal_capture() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.state.mode = Mode::KeybindHelp;
    let first = app.capture_managed_client();
    app.project_managed_client(2, &ClientPresentation::default(), false);
    app.open_outer_navigator(2);
    let navigator = app.capture_managed_client();
    app.project_managed_client(1, &first, false);
    assert_eq!(app.state.mode, Mode::KeybindHelp);

    app.state.mode = Mode::Prefix;
    app.state.keybind_help.query = "current-base".into();
    app.project_managed_client(2, &navigator, false);
    assert_eq!(app.state.mode, Mode::Navigator);
    app.project_managed_client(1, &first, false);
    assert_eq!(app.state.mode, Mode::Prefix);
    assert_eq!(app.state.keybind_help.query, "current-base");
    app.state.assert_invariants_for_test();
}

#[test]
fn native_navigator_base_is_restored_before_embedded_or_managed_projection() {
    for embedded in [false, true] {
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.project_managed_client(1, &ClientPresentation::default(), false);
        app.state.mode = Mode::GlobalMenu;
        app.state.global_menu.highlighted = 2;
        app.state.keybind_help.query = "native-base".into();
        app.open_outer_navigator(1);
        app.state.global_menu.highlighted = 0;
        app.state.keybind_help.query = "navigator-dialog".into();
        let incoming = if embedded {
            ClientPresentation::default()
        } else {
            outer_control_app(Mode::Terminal).capture_managed_client()
        };
        app.project_managed_client(2, &incoming, embedded);
        assert!(app.state.managed_view.native_navigator_base.is_none());
        if embedded {
            assert_eq!(app.state.mode, Mode::GlobalMenu);
            assert_eq!(app.state.global_menu.highlighted, 2);
            assert_eq!(app.state.keybind_help.query, "native-base");
        } else {
            let base = app.state.managed_view.native_presentation.as_ref().unwrap();
            assert_eq!(base.mode, Mode::GlobalMenu);
            assert_eq!(base.dialogs.menu.highlighted, 2);
            assert_eq!(base.dialogs.help_query, "native-base");
        }
        app.project_managed_client(1, &ClientPresentation::default(), false);
        assert_eq!(app.state.mode, Mode::GlobalMenu);
        assert_eq!(app.state.global_menu.highlighted, 2);
        assert_eq!(app.state.keybind_help.query, "native-base");
        app.state.assert_invariants_for_test();
    }
}

#[test]
fn native_navigator_cancel_and_local_accept_do_not_resurrect_base_modal() {
    for accept in [false, true] {
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.project_managed_client(1, &ClientPresentation::default(), false);
        app.state.mode = Mode::KeybindHelp;
        app.open_outer_navigator(1);
        assert!(app.state.managed_view.native_navigator_base.is_some());
        if accept {
            assert!(app
                .state
                .accept_navigator_selection_from(&app.terminal_runtimes));
            app.process_managed_requests(1);
        } else {
            super::super::input::handle_navigator_key(
                &mut app.state,
                &app.terminal_runtimes,
                crossterm::event::KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE),
            );
        }
        assert_eq!(app.state.mode, Mode::Terminal);
        let closed = app.capture_managed_client();
        app.project_managed_client(1, &closed, false);
        assert_eq!(app.state.mode, Mode::Terminal);
        assert!(app.state.managed_view.native_navigator_base.is_none());
        app.state.assert_invariants_for_test();
    }
}

#[test]
fn navigator_blocks_remote_typing_until_a_new_displayed_geometry_fence() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    let mut entry = navigator_catalog("host", "attachment", true);
    let geometry = AttachmentGeometry { cols: 80, rows: 24 };
    entry.info.observed_geometry = Some(geometry);
    let selected = ManagedAttachmentTarget {
        target: target(&entry.info),
        runtime: runtime_id(
            &entry.info,
            entry.inventory.as_ref().unwrap().runtime.as_ref().unwrap(),
        ),
    };
    app.state.managed_view.catalog = vec![entry];
    app.select_content(1, SelectedContent::Managed(selected.clone()));
    app.state.managed_view.presentation.displayed = Some(DisplayedManaged {
        selected: selected.clone(),
        rect: Rect::new(0, 0, 80, 24),
        geometry: Some(geometry),
        sequence: app.state.managed_view.presentation.selection_sequence,
    });
    assert!(app.managed_input_context(1).unwrap().writable);
    app.open_outer_navigator(1);
    let context = app.managed_input_context(1).unwrap();
    assert!(context.outer_dialog_active);
    assert!(!context.writable);
    super::super::input::handle_navigator_key(
        &mut app.state,
        &app.terminal_runtimes,
        crossterm::event::KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE),
    );
    assert!(!app.managed_input_context(1).unwrap().writable);
    app.state.managed_view.presentation.displayed = Some(DisplayedManaged {
        selected,
        rect: Rect::new(0, 0, 80, 24),
        geometry: Some(geometry),
        sequence: app.state.managed_view.presentation.selection_sequence,
    });
    assert!(app.managed_input_context(1).unwrap().writable);
    app.state.assert_invariants_for_test();
}

#[test]
fn outer_control_allowlist_consumes_unmatched_pane_tab_and_custom_bindings() {
    for mode in [Mode::Terminal, Mode::Navigate] {
        let mut app = outer_control_app(mode);
        let config: crate::config::Config = toml::from_str(
            r#"
[[keys.command]]
key = "prefix+g"
command = "must-not-run"
type = "pane"
"#,
        )
        .unwrap();
        app.state.keybinds = config.keybinds();
        assert_eq!(app.state.keybinds.custom_commands.len(), 1);
        let before = crate::app::test_support::legacy_control_snapshot(&app);
        // New tab, split, indexed tab, custom command, unmatched key, zoom and prefix.
        for bytes in [b"c".as_slice(), b"v", b"1", b"g", b"~", b"z", b"\x02"] {
            let mut framer = RawInputFramer::default();
            let input = framer.push_preserving(bytes).remove(0);
            assert!(!app.route_managed_input(1, &input.event, input.bytes.as_deref()));
            assert!(app.handle_outer_dialog_input(1, &input.event));
            assert_eq!(
                before,
                crate::app::test_support::legacy_control_snapshot(&app)
            );
            raw(&mut app, 1, bytes);
            assert_eq!(
                before,
                crate::app::test_support::legacy_control_snapshot(&app)
            );
        }
        assert!(app.route_managed_outer_input(1, &RawInputEvent::Paste("cvg".into())));
        assert!(!app.route_managed_outer_input(2, &RawInputEvent::Paste("cvg".into())));
        app.state.assert_invariants_for_test();
    }
}

#[test]
fn outer_control_terminal_mode_dispatches_connect_help_and_safe_global() {
    let mut app = outer_control_app(Mode::Terminal);
    let sidebar = app.state.sidebar_collapsed;
    raw(&mut app, 1, b"b");
    assert_ne!(app.state.sidebar_collapsed, sidebar);
    assert_eq!(app.state.mode, Mode::Terminal);
    raw(&mut app, 1, b"C");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    assert!(
        app.state
            .managed_view
            .presentation
            .connect_dialog
            .as_ref()
            .unwrap()
            .input_released
    );
    app.state.managed_view.presentation.connect_dialog = None;
    raw(&mut app, 1, b"?");
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert!(app.state.managed_active());
}

#[test]
fn connect_dialog_passes_focus_reports_and_clears_pending_pointer() {
    for managed in [false, true] {
        let mut app = outer_control_app(Mode::Terminal);
        if !managed {
            app.select_content(1, SelectedContent::Native);
        }
        app.state.open_connect_dialog();
        app.state.managed_view.presentation.remote_press = Some(WorkspaceIntent {
            target: machines::WorkspaceRef {
                runtime: RuntimeId::Local,
                workspace: "pending".into(),
            },
            generation: 1,
        });
        let before = crate::app::test_support::legacy_control_snapshot(&app);
        for event in [
            RawInputEvent::OuterFocusGained,
            RawInputEvent::OuterFocusLost,
        ] {
            assert!(!app.handle_outer_dialog_input(1, &event));
            assert!(app.state.managed_view.presentation.connect_dialog.is_some());
        }
        assert!(app.state.managed_view.presentation.remote_press.is_none());
        assert_eq!(
            before,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
    }
}

#[test]
fn managed_global_menu_allows_disconnect_and_local_return() {
    let mut app = outer_control_app(Mode::GlobalMenu);
    for forbidden in ["settings", "what's new"] {
        assert!(!app.state.global_menu_labels().contains(&forbidden));
    }
    let disconnect = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "disconnect machine")
        .unwrap();
    app.state.global_menu.highlighted = disconnect;
    raw(&mut app, 1, b"\r");
    assert!(app.state.managed_active());
    assert!(!app.state.managed_view.request_disconnect);
    assert!(app.state.managed_view.presentation.notice.is_some());

    app.state.mode = Mode::GlobalMenu;
    let local = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "return to Local")
        .unwrap();
    app.state.global_menu.highlighted = local;
    raw(&mut app, 1, b"\r");
    assert!(!app.state.managed_active());
    assert_eq!(
        app.state.managed_view.presentation.content,
        SelectedContent::Native
    );
    app.state.assert_invariants_for_test();
}

#[test]
fn configured_prefix_and_launcher_open_client_owned_connect_dialog() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.mode = Mode::Terminal;
    draw(&mut app, 120, 36);
    raw(&mut app, 1, b"\x02C");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    raw(&mut app, 1, b"fixture");
    assert_eq!(
        app.state
            .managed_view
            .presentation
            .connect_dialog
            .as_ref()
            .unwrap()
            .host,
        "fixture"
    );
    assert!(app.handle_outer_dialog_input(
        1,
        &RawInputEvent::Key(crate::input::TerminalKey::from(
            crossterm::event::KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE)
        ))
    ));
    let launcher = app.state.global_launcher_rect();
    mouse(
        &mut app,
        1,
        launcher.x,
        launcher.y,
        MouseEventKind::Down(MouseButton::Left),
    );
    assert_eq!(app.state.mode, Mode::GlobalMenu);
    let index = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "connect machine")
        .unwrap();
    app.state.global_menu.highlighted = index;
    raw(&mut app, 1, b"\r");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    app.state.assert_invariants_for_test();
}

#[test]
fn native_promotion_preserves_modal_and_embedded_projection_never_manages() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.mode = Mode::RenameWorkspace;
    app.project_managed_client(1, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::RenameWorkspace);
    let selected = ManagedAttachmentTarget {
        target: AttachmentTarget {
            attachment_id: "connection".into(),
            generation: 8,
        },
        runtime: RuntimeId::Remote {
            endpoint: "host".into(),
            session: "default".into(),
            incarnation: "owner".into(),
        },
    };
    app.select_content(1, SelectedContent::Managed(selected.clone()));
    let managed = app.capture_managed_client();
    assert!(app.state.managed_active());
    assert_eq!(
        app.state.managed_view.presentation.native_mode,
        Some(Mode::RenameWorkspace)
    );
    let saved = app.state.save_sidebar_presentation();
    app.project_managed_client(2, &managed, true);
    draw(&mut app, 120, 36);
    assert!(!app.state.managed_active());
    assert!(app.managed_input_context(2).is_none());
    app.select_content(2, SelectedContent::Managed(selected));
    assert_eq!(
        app.state.managed_view.presentation.content,
        SelectedContent::Native
    );
    app.state.open_connect_dialog();
    assert!(app.state.managed_view.presentation.connect_dialog.is_none());
    app.state.restore_sidebar_presentation(saved);
    assert_eq!(app.state.managed_view.presentation.content, managed.content);
    app.project_managed_client(3, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::RenameWorkspace);
    assert!(!app.state.managed_active());
    app.state.mode = Mode::KeybindHelp;
    app.state.keybind_help.query = "native query".into();
    app.project_managed_client(1, &managed, false);
    app.state.keybind_help.query = "remote query".into();
    app.project_managed_client(3, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert_eq!(app.state.keybind_help.query, "native query");
    app.project_managed_client(4, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert_eq!(app.state.keybind_help.query, "native query");
    app.state.assert_invariants_for_test();
}

#[test]
fn isolated_vt_preserves_cells_and_denies_host_effects_without_pane_identity() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    let before = crate::app::test_support::legacy_control_snapshot(&app);
    let target = AttachmentTarget {
        attachment_id: "connection".into(),
        generation: 1,
    };
    app.consume_managed_frame(&target, &AttachmentFrame { cursor: 1, seq: 1, cols: 20, rows: 4, full: true,
        data_base64: STANDARD.encode(b"\x1b[38;2;1;2;3mR\x1b[38;5;42mI\x1b[1mB\x1b]52;c;SG9zdA==\x07\x1b]7;file://host/private\x07\x1b[6n"),
    }).unwrap();
    let terminal = &mut app.managed_terminals[0];
    assert_eq!(terminal.snapshot[(0, 0)].symbol(), "R");
    assert_eq!(
        terminal.snapshot[(0, 0)].fg,
        ratatui::style::Color::Rgb(1, 2, 3)
    );
    assert_eq!(
        terminal.snapshot[(1, 0)].fg,
        ratatui::style::Color::Indexed(42)
    );
    assert!(terminal.snapshot[(2, 0)]
        .modifier
        .contains(ratatui::style::Modifier::BOLD));
    assert!(terminal.parser.take_clipboard_writes().is_empty());
    assert!(terminal.parser.take_pwd_changes().is_empty());
    assert_eq!(
        before,
        crate::app::test_support::legacy_control_snapshot(&app)
    );
    app.state.assert_invariants_for_test();
}

#[cfg(unix)]
pub(super) mod live {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) struct Fixture(pub(crate) std::path::PathBuf);
    impl Fixture {
        pub(crate) fn new() -> Self {
            let root = std::path::PathBuf::from(
                std::env::var_os("TMPDIR")
                    .expect("validation must supply verified disk-backed TMPDIR"),
            );
            assert!(!root.starts_with("/tmp") && !root.starts_with("/dev/shm"));
            let fixture = Self(root.join(format!("managed-ui-{}", uuid::Uuid::new_v4().simple())));
            std::fs::create_dir(&fixture.0).unwrap();
            let program = fixture.0.join("fake-ssh");
            std::fs::write(&program, FAKE_SSH).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            fixture
        }
    }

    #[test]
    fn monolith_consumes_before_prepare_and_preserves_later_publications() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        let info = app
            .attachments
            .connect(AttachmentConnectParams {
                target: "private-fixture".into(),
                session: "default".into(),
                binary: "kitsune".into(),
                cols: 80,
                rows: 24,
            })
            .unwrap();
        let target = target(&info);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.attachments.poll();
            if app.consume_attachment_changes() {
                app.prepare_managed_view(false);
            }
            if app
                .state
                .machine_inventories
                .first()
                .is_some_and(|inventory| inventory.status == ConnectionStatus::Ready)
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.state.managed_active());
        assert!(!app.render_dirty.load(std::sync::atomic::Ordering::Acquire));
        // A publication after consumption must survive preparation of an older turn.
        app.consume_attachment_changes();
        app.attachments.close(&target).unwrap();
        app.prepare_managed_view(false);
        assert!(app.consume_attachment_changes());
        app.state.assert_invariants_for_test();
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // App is declared after this fixture, so Manager has joined all private children first.
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("managed UI fixture cleanup {}: {error}", self.0.display());
            }
        }
    }

    fn until(app: &mut App, mut condition: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.attachments.poll();
            app.prepare_managed_view(false);
            if condition(app) {
                return;
            }
            assert!(Instant::now() < deadline, "managed UI path timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn real_dialog_manager_inventory_qualified_click_vt_pixels_and_raw_input_chain() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        app.state.mode = Mode::Terminal;
        draw(&mut app, 120, 36);
        raw(&mut app, 1, b"\x02C");
        let dialog = app
            .state
            .managed_view
            .presentation
            .connect_dialog
            .as_mut()
            .unwrap();
        dialog.host = "private-fixture".into();
        assert_eq!(dialog.session, "default");
        assert_eq!(dialog.binary, "kitsune");
        raw(&mut app, 1, b"\r");
        assert!(app.state.managed_view.presentation.connect_dialog.is_none());
        assert_eq!(app.state.managed_view.catalog.len(), 1);
        assert!(app.state.machine_presentation.expanded.is_empty());
        until(&mut app, |app| {
            app.state
                .machine_inventories
                .first()
                .is_some_and(|inventory| inventory.status == ConnectionStatus::Ready)
        });
        let generation = app.state.machine_inventories[0].generation;
        draw(&mut app, 120, 36);
        let header = app.state.view.machine_geometry.rows.iter().find(|area| matches!(&area.row.kind, machines::RowKind::Header { runtime, .. } if *runtime != RuntimeId::Local)).unwrap().rect;
        mouse(
            &mut app,
            1,
            header.x,
            header.y,
            MouseEventKind::Down(MouseButton::Left),
        );
        draw(&mut app, 120, 36);
        let row = app.state.view.machine_geometry.rows.iter().find(|area| matches!(&area.row.kind, machines::RowKind::Workspace { intent, .. } if intent.target.runtime != RuntimeId::Local)).unwrap().rect;
        mouse(
            &mut app,
            1,
            row.x + 1,
            row.y,
            MouseEventKind::Down(MouseButton::Left),
        );
        mouse(
            &mut app,
            1,
            row.x + 1,
            row.y,
            MouseEventKind::Up(MouseButton::Left),
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        until(&mut app, |app| {
            app.state.managed_active() && app.state.managed_view.snapshot.is_some()
        });
        let native = crate::app::test_support::legacy_control_snapshot(&app);
        let buffer = draw(&mut app, 120, 36);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("REMOTE PIXELS"));
        assert!(app.state.view.pane_infos.is_empty());
        assert!(app.state.view.tab_hit_areas.is_empty());
        assert_eq!(app.state.machine_inventories[0].generation, generation);
        assert!(app.managed_input_context(1).unwrap().writable);
        assert!(app.managed_input_context(2).is_none());
        let displayed = app.state.managed_view.presentation.displayed.take();
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.presentation.displayed = displayed;
        app.state.managed_view.presentation.selection_sequence += 1;
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.presentation.selection_sequence -= 1;
        let inventory = app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap();
        inventory.stale = true;
        assert!(
            app.managed_input_context(1).unwrap().writable,
            "stale metadata does not revoke a known live control surface"
        );
        let runtime = app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap();
        let owner = std::mem::replace(&mut runtime.incarnation, "replacement".into());
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .incarnation = owner;
        raw(&mut app, 1, b"\x02x");
        until(&mut app, |_| {
            std::fs::read_to_string(fixture.0.join("input"))
                .is_ok_and(|records| records.contains("Ag==") && records.contains("eA=="))
        });
        raw(&mut app, 1, b"\x1f");
        assert!(app.state.managed_view.presentation.outer_control);
        raw(&mut app, 1, b"\x1f");
        assert!(!app.state.managed_view.presentation.outer_control);
        until(&mut app, |_| {
            std::fs::read_to_string(fixture.0.join("input"))
                .is_ok_and(|records| records.contains("Hw=="))
        });
        assert_eq!(
            native,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
        let selected = app.state.managed_view.presentation.content.clone();
        draw(&mut app, 30, 12);
        assert_eq!(app.state.managed_view.presentation.content, selected);
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn control_without_input_fence_is_unavailable_and_never_writes_hidden_local() {
        let fixture = Fixture::new();
        std::fs::write(fixture.0.join("no-fence"), "").unwrap();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        app.project_managed_client(1, &ClientPresentation::default(), false);
        let info = app
            .attachments
            .connect(AttachmentConnectParams {
                target: "private-fixture".into(),
                session: "default".into(),
                binary: "kitsune".into(),
                cols: 80,
                rows: 24,
            })
            .unwrap();
        until(&mut app, |app| {
            app.state.managed_view.catalog.first().is_some_and(|entry| {
                entry.info.cache_valid
                    && entry
                        .inventory
                        .as_ref()
                        .is_some_and(|inventory| inventory.runtime.is_some())
            })
        });
        let entry = &app.state.managed_view.catalog[0];
        let runtime = entry.inventory.as_ref().unwrap().runtime.as_ref().unwrap();
        assert_eq!(runtime.attachment_control.as_ref().unwrap().version, 1);
        assert!(runtime.attachment_input_fence.is_none());
        let selected = ManagedAttachmentTarget {
            target: target(&info),
            runtime: runtime_id(&info, runtime),
        };
        let intent = WorkspaceIntent {
            target: machines::WorkspaceRef {
                runtime: selected.runtime.clone(),
                workspace: "w-remote".into(),
            },
            generation: info.generation,
        };
        draw(&mut app, 120, 36);
        assert_eq!(
            app.state.managed_view.catalog[0].info.phase,
            AttachmentPhase::Ready
        );
        assert!(matches!(&app.state.machine_inventories[0].status,
            ConnectionStatus::Unavailable(message) if message.contains("attachment_input_fence version 1") && message.contains("upgrade and reconnect")));
        app.state.managed_view.request_focus = Some(intent.clone());
        app.process_managed_requests(1);
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Native
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_none());
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_ref()
            .unwrap()
            .contains("upgrade and reconnect"));

        // A restored/previous selection must stay remote and inert, never fall back to Local.
        app.select_content(1, SelectedContent::Managed(selected.clone()));
        let buffer = draw(&mut app, 120, 36);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("REMOTE PIXELS"));
        assert!(app
            .state
            .managed_view
            .presentation
            .displayed
            .as_ref()
            .unwrap()
            .geometry
            .is_some());
        assert!(!app.managed_input_context(1).unwrap().writable);
        let native = crate::app::test_support::legacy_control_snapshot(&app);
        app.state.managed_view.request_focus = Some(intent);
        app.process_managed_requests(1);
        raw(&mut app, 1, b"cvgz");
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Managed(selected)
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_none());
        assert!(!app.managed_input_context(1).unwrap().writable);
        assert!(app.state.view.pane_infos.is_empty());
        assert!(app.state.view.tab_hit_areas.is_empty());
        assert_eq!(
            native,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
        drop(app);
        assert!(!fixture.0.join("focus").exists());
        assert!(!fixture.0.join("input").exists());
    }

    const FAKE_SSH: &str = r#"#!/usr/bin/env python3
import base64, json, os, shlex, sys
root = os.path.dirname(__file__)
args = shlex.split(sys.argv[-1])
def emit(kind, **fields):
    print(json.dumps(dict(version=1, type=kind, **fields)), flush=True)
if 'client-bridge' not in args:
    if 'focus-workspace' in args:
        workspace = args[-1]
        with open(os.path.join(root, 'focus'), 'w') as out: out.write(workspace)
        print(json.dumps(dict(id='cli:api:focus-workspace', result=dict(type='runtime_workspace_focused', incarnation='ui-owner', workspace_id=workspace))), flush=True)
    else:
        path = os.path.join(root, 'focus')
        focused = open(path).read() if os.path.exists(path) else None
        runtime = dict(runtime_control=dict(version=1), embedded_attachment=dict(version=1), attachment_stream=dict(version=1), attachment_control=dict(version=1), incarnation='ui-owner', session='default', version='fixture', protocol=9999, focused_workspace_id=focused, workspaces=[dict(workspace_id='w-remote', label='Remote workspace')])
        if not os.path.exists(os.path.join(root, 'no-fence')):
            runtime['attachment_input_fence'] = dict(version=1)
        print(json.dumps(dict(id='cli:api:describe', result=dict(type='runtime_description', runtime=runtime))), flush=True)
    raise SystemExit(0)
def value(prefix): return next(a[len(prefix):] for a in args if a.startswith(prefix))
emit('ready', nonce=value('--nonce='), owner=value('--expected-incarnation='), session='default', encoding='terminal-ansi')
cols, rows, seq = int(value('--cols=')), int(value('--rows=')), 0
def frame(full):
    global seq
    seq += 1
    emit('frame', seq=seq, cols=cols, rows=rows, full=full, data_base64=base64.b64encode(b'\x1b[2J\x1b[HREMOTE PIXELS').decode())
frame(True)
for line in sys.stdin:
    message = json.loads(line)
    if message['type'] == 'ping': emit('pong')
    elif message['type'] == 'input_fence': emit('input_fence_ack', id=message['id'])
    elif message['type'] == 'input':
        with open(os.path.join(root, 'input'), 'a') as out: out.write(message['data_base64'] + '\n')
        frame(False)
    elif message['type'] == 'resize':
        cols, rows = message['cols'], message['rows']
        frame(True)
    elif message['type'] == 'detach':
        emit('closed', reason='detached')
        break
"#;
}
