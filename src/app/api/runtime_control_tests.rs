use crate::api::schema::{Method, Request, RuntimeFocusWorkspaceParams};
use crate::app::test_support::{app_from_state, legacy_control_snapshot};
use crate::app::{App, AppState};
use serde_json::{json, Value};

fn call(app: &mut App, method: Method) -> Value {
    serde_json::from_str(&app.handle_api_request(Request {
        id: "runtime-control".into(),
        method,
    }))
    .unwrap()
}

fn describe(app: &mut App) -> Value {
    call(app, Method::RuntimeDescribe(Default::default()))["result"]["runtime"].clone()
}

fn focus(app: &mut App, incarnation: &str, workspace_id: &str) -> Value {
    call(
        app,
        Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
            expected_incarnation: incarnation.into(),
            workspace_id: workspace_id.into(),
        }),
    )
}

fn inventory_state() -> AppState {
    let mut state = AppState::test_with_adversarial_identity_state();
    state
        .workspaces
        .push(crate::workspace::Workspace::test_new("other"));
    state.ensure_test_terminals();
    for ws in &mut state.workspaces {
        for tab in &mut ws.tabs {
            for pane in tab.panes.values_mut() {
                pane.seen = false;
            }
        }
    }
    state.session_dirty = false;
    state.assert_invariants_for_test();
    state
}

#[tokio::test]
async fn checked_pane_focus_uses_owned_runtime_and_exact_ancestry_without_rejection_mutation() {
    use crate::api::schema::{RuntimeFocusParams, RuntimeFocusTarget};
    use crate::terminal::TerminalRuntime;

    let mut app = app_from_state(inventory_state());
    let pane = app.state.workspaces[1].tabs[0].root_pane;
    let terminal = app.state.terminal_id_for_pane(1, pane).unwrap();
    let (runtime, mut input) = TerminalRuntime::test_with_channel(80, 24);
    let generation = runtime.runtime_generation().to_owned();
    app.terminal_runtimes.insert(terminal.clone(), runtime);
    let inventory = describe(&mut app);
    assert_eq!(inventory["runtime_navigation"], json!({"version":1}));
    let entry = &inventory["workspaces"][1]["tabs"][0]["panes"][0];
    assert_eq!(entry["runtime_generation"], generation);
    let target = RuntimeFocusTarget::Pane {
        workspace_id: app.state.workspaces[1].id.clone(),
        tab_id: app.public_tab_id(1, 0).unwrap(),
        pane_id: app.public_pane_id(1, pane).unwrap(),
        terminal_id: terminal.to_string(),
        expected_runtime_generation: generation,
    };
    let owner = app.state.runtime_incarnation.clone();
    for case in 0..7 {
        let mut rejected = target.clone();
        let mut expected_incarnation = owner.clone();
        let RuntimeFocusTarget::Pane {
            workspace_id,
            tab_id,
            pane_id,
            terminal_id,
            expected_runtime_generation,
        } = &mut rejected
        else {
            unreachable!()
        };
        match case {
            0 => expected_incarnation = "old-owner".into(),
            1 => *workspace_id = app.state.workspaces[0].id.clone(),
            2 => *tab_id = app.public_tab_id(0, 0).unwrap(),
            3 => *pane_id = "focused".into(),
            4 => *terminal_id = "focused".into(),
            5 => *expected_runtime_generation = "stale-generation".into(),
            _ => expected_runtime_generation.clear(),
        }
        let before = legacy_control_snapshot(&app);
        let response = call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation,
                target: rejected,
            }),
        );
        assert!(response.get("error").is_some(), "{case}: {response}");
        assert_eq!(legacy_control_snapshot(&app), before);
        app.state.assert_invariants_for_test();
    }
    // Reordering workspace positions does not change the accepted exact target.
    app.state.workspaces.swap(0, 1);
    app.state.active = Some(1);
    app.state.selected = 1;
    let response = call(
        &mut app,
        Method::RuntimeFocus(RuntimeFocusParams {
            expected_incarnation: owner.clone(),
            target: target.clone(),
        }),
    );
    assert_eq!(
        response["result"],
        json!({"type":"runtime_focused", "incarnation":owner, "target":target})
    );
    assert_eq!(app.state.active, Some(0));
    assert_eq!(app.state.workspaces[0].focused_pane_id(), Some(pane));
    assert!(input.try_recv().is_err());
    app.state.assert_invariants_for_test();

    // Moving the same live terminal does not authorize focus at its new attachment.
    let other_pane = app.state.workspaces[1].tabs[0].root_pane;
    let other_terminal = app.state.terminal_id_for_pane(1, other_pane).unwrap();
    app.state.workspaces[0].tabs[0]
        .panes
        .get_mut(&pane)
        .unwrap()
        .attached_terminal_id = other_terminal.clone();
    app.state.workspaces[1].tabs[0]
        .panes
        .get_mut(&other_pane)
        .unwrap()
        .attached_terminal_id = terminal.clone();
    let before = legacy_control_snapshot(&app);
    assert_eq!(
        call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: owner.clone(),
                target: target.clone()
            })
        )["error"]["code"],
        "runtime_target_mismatch"
    );
    assert_eq!(legacy_control_snapshot(&app), before);
    app.state.workspaces[0].tabs[0]
        .panes
        .get_mut(&pane)
        .unwrap()
        .attached_terminal_id = terminal.clone();
    app.state.workspaces[1].tabs[0]
        .panes
        .get_mut(&other_pane)
        .unwrap()
        .attached_terminal_id = other_terminal;
    app.state.assert_invariants_for_test();

    let (replacement, _input) = TerminalRuntime::test_with_channel(80, 24);
    app.terminal_runtimes.insert(terminal.clone(), replacement);
    let before = legacy_control_snapshot(&app);
    assert_eq!(
        call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: owner.clone(),
                target: target.clone()
            })
        )["error"]["code"],
        "runtime_generation_mismatch"
    );
    assert_eq!(legacy_control_snapshot(&app), before);
    app.terminal_runtimes.remove(&terminal);
    assert_eq!(
        call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: owner,
                target
            })
        )["error"]["code"],
        "terminal_unavailable"
    );
    assert_eq!(legacy_control_snapshot(&app), before);
    app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn checked_focus_rejections_never_bootstrap_empty_runtime() {
    use crate::api::schema::{RuntimeFocusParams, RuntimeFocusTarget};
    let mut app = app_from_state(AppState::test_new());
    let owner = app.state.runtime_incarnation.clone();
    for target in [
        RuntimeFocusTarget::Workspace {
            workspace_id: "missing".into(),
        },
        RuntimeFocusTarget::Tab {
            workspace_id: "missing".into(),
            tab_id: "missing".into(),
        },
    ] {
        let response = call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: owner.clone(),
                target,
            }),
        );
        assert!(response.get("error").is_some());
        assert!(app.state.workspaces.is_empty());
        assert_eq!(app.terminal_runtimes.len(), 0);
    }
}

#[tokio::test]
async fn checked_tab_focus_rejects_removed_and_ambiguous_identities_atomically() {
    use crate::api::schema::{RuntimeFocusParams, RuntimeFocusTarget};

    let mut app = app_from_state(inventory_state());
    let workspace_id = app.state.workspaces[1].id.clone();
    let tab_id = app.public_tab_id(1, 0).unwrap();
    let owner = app.state.runtime_incarnation.clone();
    let target = RuntimeFocusTarget::Tab {
        workspace_id: workspace_id.clone(),
        tab_id: tab_id.clone(),
    };
    let response = call(
        &mut app,
        Method::RuntimeFocus(RuntimeFocusParams {
            expected_incarnation: owner.clone(),
            target: target.clone(),
        }),
    );
    assert_eq!(response["result"]["target"], json!(target));
    app.state.assert_invariants_for_test();

    let original = app.state.workspaces[0].id.clone();
    app.state.workspaces[0].id = workspace_id;
    let before = legacy_control_snapshot(&app);
    assert_eq!(
        call(
            &mut app,
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: owner.clone(),
                target: target.clone(),
            })
        )["error"]["code"],
        "workspace_id_ambiguous"
    );
    assert_eq!(legacy_control_snapshot(&app), before);
    app.state.workspaces[0].id = original;
    app.state.assert_invariants_for_test();

    let removed = app.state.workspaces.pop().unwrap();
    app.state.active = Some(0);
    app.state.selected = 0;
    app.state.assert_invariants_for_test();
    let before = legacy_control_snapshot(&app);
    let response = call(
        &mut app,
        Method::RuntimeFocus(RuntimeFocusParams {
            expected_incarnation: owner,
            target,
        }),
    );
    assert_eq!(response["error"]["code"], "workspace_not_found");
    assert_eq!(legacy_control_snapshot(&app), before);
    drop(removed);
    app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn runtime_describe_is_stable_atomic_neutral_and_uses_captured_session() {
    let mut state = inventory_state();
    state.runtime_session = "captured-session".into();
    let mut app = app_from_state(state);
    let before = legacy_control_snapshot(&app);
    let runtime = describe(&mut app);
    assert_eq!(runtime, describe(&mut app));
    assert_eq!(legacy_control_snapshot(&app), before);
    assert_eq!(runtime["session"], "captured-session");
    assert_eq!(runtime["runtime_control"], json!({"version":1}));
    assert!(!app.state.embedded_attachment_available);
    assert!(runtime.get("embedded_attachment").is_none());
    assert!(runtime.get("attachment_stream").is_none());
    assert_eq!(runtime["version"], crate::build_info::version());
    assert_eq!(runtime["protocol"], crate::protocol::PROTOCOL_VERSION);
    uuid::Uuid::parse_str(runtime["incarnation"].as_str().unwrap()).unwrap();
    assert_eq!(runtime["workspaces"].as_array().unwrap().len(), 2);
    assert_eq!(runtime["focused_workspace_id"], app.state.workspaces[0].id);
    for (entry, ws) in runtime["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&app.state.workspaces)
    {
        assert_eq!(entry["workspace_id"], ws.id);
        assert_eq!(entry["label"], ws.custom_name.as_deref().unwrap());
        for forbidden in ["agent_status", "panes", "terminal_contents", "number"] {
            assert!(entry.get(forbidden).is_none(), "{forbidden}");
        }
        assert_eq!(entry["tabs"].as_array().unwrap().len(), ws.tabs.len());
    }
    assert_eq!(app.terminal_runtimes.len(), 0);
    assert!(app.event_hub.events_after(0).is_empty());
    assert!(app.event_rx.try_recv().is_err());
    assert!(app.session_save_deadline.is_none());
    app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn attachment_stream_requires_headless_admission_and_platform_support() {
    let mut app = app_from_state(inventory_state());
    assert!(describe(&mut app).get("attachment_stream").is_none());
    assert!(describe(&mut app).get("attachment_control").is_none());
    assert!(describe(&mut app).get("attachment_input_fence").is_none());
    app.state.embedded_attachment_available = true;
    let runtime = describe(&mut app);
    #[cfg(unix)]
    assert_eq!(
        runtime.get("attachment_input_fence").is_some(),
        crate::platform::capabilities().attachment_stream
    );
    #[cfg(not(unix))]
    assert!(runtime.get("attachment_input_fence").is_none());
    if crate::platform::capabilities().attachment_stream {
        assert_eq!(runtime["attachment_stream"], json!({"version":1}));
        assert_eq!(runtime["attachment_control"], json!({"version":1}));
    } else {
        assert!(runtime.get("attachment_stream").is_none());
        assert!(runtime.get("attachment_control").is_none());
    }
    assert_eq!(runtime["embedded_attachment"], json!({"version":1}));
}

#[tokio::test]
async fn runtime_fresh_owner_with_reused_workspace_ids_rejects_old_incarnation() {
    let mut old = app_from_state(inventory_state());
    let runtime = describe(&mut old);
    let old_incarnation = runtime["incarnation"].as_str().unwrap();
    let workspace_id = runtime["workspaces"][0]["workspace_id"].as_str().unwrap();
    let mut replacement_state = inventory_state();
    replacement_state.workspaces[0].id = workspace_id.into();
    replacement_state.assert_invariants_for_test();
    let mut replacement = app_from_state(replacement_state);
    assert_ne!(describe(&mut replacement)["incarnation"], old_incarnation);
    let before = legacy_control_snapshot(&replacement);
    assert_eq!(
        focus(&mut replacement, old_incarnation, workspace_id)["error"]["code"],
        "runtime_incarnation_mismatch"
    );
    // Identity rejection takes precedence even over a nonexistent target.
    assert_eq!(
        focus(&mut replacement, old_incarnation, "absent")["error"]["code"],
        "runtime_incarnation_mismatch"
    );
    assert_eq!(legacy_control_snapshot(&replacement), before);
    replacement.state.assert_invariants_for_test();
}

#[tokio::test]
async fn runtime_focus_exact_id_after_reorder_uses_shared_focus_and_seen_semantics() {
    let mut app = app_from_state(inventory_state());
    let runtime = describe(&mut app);
    let incarnation = runtime["incarnation"].as_str().unwrap();
    let workspace_id = runtime["workspaces"][0]["workspace_id"].as_str().unwrap();
    app.state.workspaces.swap(0, 1);
    app.state.active = Some(0);
    app.state.selected = 0;
    app.state.assert_invariants_for_test();
    let response = focus(&mut app, incarnation, workspace_id);
    assert_eq!(
        response["result"],
        json!({"type":"runtime_workspace_focused", "incarnation":incarnation,
            "workspace_id":workspace_id})
    );
    assert_eq!(app.state.active, Some(1));
    assert_eq!(app.state.selected, 1);
    assert!(app.state.session_dirty);
    let ws = &app.state.workspaces[1];
    assert!(ws.tabs[ws.active_tab].panes.values().all(|p| p.seen));
    assert!(app.state.workspaces[0].tabs[0]
        .panes
        .values()
        .all(|p| !p.seen));
    assert_eq!(describe(&mut app)["focused_workspace_id"], workspace_id);
    assert_eq!(app.terminal_runtimes.len(), 0);
    app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn runtime_focus_removed_alias_and_ambiguous_ids_have_no_effects() {
    let mut app = app_from_state(inventory_state());
    let incarnation = app.state.runtime_incarnation.clone();
    let removed_id = app.state.workspaces.pop().unwrap().id;
    app.state.assert_invariants_for_test();
    let label = app.state.workspaces[0].custom_name.clone().unwrap();
    let exact = app.state.workspaces[0].id.clone();
    for target in [
        removed_id,
        label,
        "1".into(),
        "0".into(),
        format!(" {exact} "),
        exact.to_uppercase(),
        "".into(),
    ] {
        let before = legacy_control_snapshot(&app);
        assert_eq!(
            focus(&mut app, &incarnation, &target)["error"]["code"],
            "workspace_not_found"
        );
        assert_eq!(legacy_control_snapshot(&app), before);
        assert!(app.session_save_deadline.is_none());
        app.state.assert_invariants_for_test();
    }
    let mut duplicate = crate::workspace::Workspace::test_new("duplicate");
    duplicate.id = exact.clone();
    app.state.workspaces.push(duplicate);
    app.state.ensure_test_terminals();
    let before = legacy_control_snapshot(&app);
    assert_eq!(
        focus(&mut app, &incarnation, &exact)["error"]["code"],
        "workspace_id_ambiguous"
    );
    assert_eq!(legacy_control_snapshot(&app), before);
    // The duplicate is deliberately invalid input state; restore uniqueness before invariants.
    app.state.workspaces.pop();
    app.state.assert_invariants_for_test();
    assert_eq!(app.terminal_runtimes.len(), 0);
    assert!(app.event_hub.events_after(0).is_empty());
    assert!(app.event_rx.try_recv().is_err());
}

#[tokio::test]
async fn runtime_outer_dispatch_keeps_empty_resources_and_classifies_refresh() {
    let mut app = app_from_state(AppState::test_new());
    let incarnation = app.state.runtime_incarnation.clone();
    for (method, refresh, error) in [
        (Method::RuntimeDescribe(Default::default()), false, None),
        (
            Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
                expected_incarnation: incarnation,
                workspace_id: "missing".into(),
            }),
            true,
            Some("workspace_not_found"),
        ),
        (
            Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
                expected_incarnation: "stale".into(),
                workspace_id: "missing".into(),
            }),
            true,
            Some("runtime_incarnation_mismatch"),
        ),
    ] {
        let request = Request {
            id: "outer".into(),
            method,
        };
        assert!(crate::api::request_skips_default_workspace(&request));
        assert_eq!(crate::api::request_changes_ui(&request), refresh);
        let before = legacy_control_snapshot(&app);
        let (respond_to, response) = std::sync::mpsc::channel();
        assert_eq!(
            app.handle_api_request_message(crate::api::ApiRequestMessage {
                request,
                respond_to,
                response_write_complete: None,
            }),
            refresh
        );
        let response: Value = serde_json::from_str(&response.try_recv().unwrap()).unwrap();
        if let Some(error) = error {
            assert_eq!(response["error"]["code"], error);
        } else {
            assert_eq!(response["result"]["runtime"]["workspaces"], json!([]));
            assert!(response["result"]["runtime"]["focused_workspace_id"].is_null());
        }
        assert_eq!(legacy_control_snapshot(&app), before);
        assert!(app.state.workspaces.is_empty());
        assert!(app.state.terminals.is_empty());
        assert_eq!(app.terminal_runtimes.len(), 0);
        assert!(!app.state.session_dirty);
        assert!(app.session_save_deadline.is_none());
        app.state.assert_invariants_for_test();
    }
}

#[tokio::test]
async fn runtime_snapshot_omits_identity_and_new_state_with_restored_inventory_is_fresh() {
    // Pure-data ownership characterization, not an actual PTY handoff/import test.
    let old = app_from_state(inventory_state());
    let snapshot = crate::persist::capture(
        &old.state.workspaces,
        &old.state.terminals,
        &old.terminal_runtimes,
        old.state.active,
        old.state.selected,
        old.state.sidebar_width,
        old.state.collapsed_sidebar_sections.clone(),
        old.state.collapsed_space_keys.clone(),
    );
    let encoded = serde_json::to_string(&snapshot).unwrap();
    assert!(!encoded.contains(&old.state.runtime_incarnation));
    assert!(!encoded.contains("runtime_incarnation"));
    assert!(!encoded.contains("runtime_session"));
    let old_incarnation = old.state.runtime_incarnation.clone();
    let mut restored = AppState::test_new();
    assert_eq!(
        restored.runtime_session,
        crate::session::DEFAULT_SESSION_NAME
    );
    restored.workspaces = old.state.workspaces;
    restored.active = old.state.active;
    restored.selected = old.state.selected;
    restored.ensure_test_terminals();
    restored.assert_invariants_for_test();
    let mut restored = app_from_state(restored);
    assert_ne!(describe(&mut restored)["incarnation"], old_incarnation);
}
