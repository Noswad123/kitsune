use super::*;
use crate::api::schema::{
    Method, PaneRenameParams, Request, TerminalReference, ViewOpenParams, ViewOwnerParams,
    ViewReplaceParams,
};
use crate::app::{test_support::app_from_state, App};
use crate::terminal::{TerminalId, TerminalRuntime};
use crossterm::event::KeyModifiers;
use serde_json::Value;

struct Fixture {
    app: App,
    owner: ViewOwnerParams,
    frame: ViewReplaceParams,
    terminal: TerminalId,
    input: tokio::sync::mpsc::Receiver<bytes::Bytes>,
}

fn fixture(version: u64) -> Fixture {
    let mut state = AppState::test_with_adversarial_identity_state();
    state
        .workspaces
        .push(crate::workspace::Workspace::test_new("other"));
    state.workspaces[1].test_add_tab(Some("incidental focus"));
    state.workspaces[1].active_tab = 1;
    state.ensure_test_terminals();
    let pane = state.workspaces[1].tabs[0].root_pane;
    let terminal = state.terminal_id_for_pane(1, pane).unwrap();
    let (runtime, input) = TerminalRuntime::test_with_channel(80, 24);
    let target = TerminalReference {
        terminal_id: terminal.to_string(),
        runtime_generation: runtime.runtime_generation().into(),
    };
    let now = Instant::now();
    state
        .integration_views
        .reconfigure(vec!["coven".into()])
        .unwrap();
    let opened = state
        .integration_views
        .open(
            &ViewOpenParams {
                source: "coven".into(),
                version,
            },
            now,
        )
        .unwrap();
    let owner = ViewOwnerParams {
        source: "coven".into(),
        lease: opened.lease,
        epoch: opened.epoch,
    };
    let frame = ViewReplaceParams {
        source: owner.source.clone(),
        lease: owner.lease.clone(),
        epoch: owner.epoch.clone(),
        revision: 1,
        items: vec![IntegrationViewItem {
            id: "actual-agent-row".into(),
            label: "External agent".into(),
            detail: "Published by owner".into(),
            presentation: None,
            information: None,
            terminal_target: (version == 4).then_some(target),
        }],
    };
    state.integration_views.replace(&frame, now).unwrap();
    state
        .terminals
        .get_mut(&terminal)
        .unwrap()
        .set_manual_label("original".into());
    state.open_integration_inspector();
    let mut app = app_from_state(state);
    app.terminal_runtimes.insert(terminal.clone(), runtime);
    draw(&mut app);
    Fixture {
        app,
        owner,
        frame,
        terminal,
        input,
    }
}

fn draw(app: &mut App) {
    super::tests::draw(&mut app.state, Instant::now());
}

fn key(app: &mut App, code: KeyCode) {
    app.handle_integration_inspector_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn save(app: &mut App, label: &str) {
    app.state.name_input = label.into();
    app.handle_rename_key_via_api(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

#[tokio::test]
async fn target_binding_continuity_metadata_and_unrelated_revisions_allow_captured_pane_save() {
    use crate::api::schema::{IntegrationViewInformation, IntegrationViewPresentation};
    for update in ["revision", "age", "status", "label", "detail", "unrelated"] {
        let mut f = fixture(4);
        f.app.route_client_input(b"r".to_vec());
        assert_eq!(f.app.state.mode, Mode::RenamePane);
        for revision in 2..=4 {
            f.frame.revision = revision;
            match update {
                "age" => {
                    f.frame.items[0].information = Some(IntegrationViewInformation {
                        activity: vec![format!("Evidence age: {revision}s")],
                        ..Default::default()
                    })
                }
                "status" => {
                    f.frame.items[0].presentation = Some(IntegrationViewPresentation {
                        label: "updated status".into(),
                        status: Some(IntegrationViewStatus::Success),
                    })
                }
                "label" => f.frame.items[0].label = format!("Updated label {revision}"),
                "detail" => f.frame.items[0].detail = format!("Updated diagnostics {revision}"),
                "unrelated" => {
                    let mut other = f.frame.items[0].clone();
                    other.id = format!("other-{revision}");
                    other.terminal_target = None;
                    f.frame.items.push(other);
                }
                _ => {}
            }
            f.app
                .state
                .integration_views
                .replace(&f.frame, Instant::now())
                .unwrap();
        }
        f.app.state.active = Some(0);
        f.app.state.selected = 0;
        f.app
            .state
            .compute_integration_inspector(Rect::new(0, 0, 1, 1), Instant::now());
        f.app.state.name_input = "saved while metadata changed".into();
        f.app.route_client_input(vec![13]);
        assert_eq!(
            f.app.state.terminals[&f.terminal].manual_label.as_deref(),
            Some("saved while metadata changed"),
            "{update}"
        );
        assert_eq!(f.app.state.active, Some(0));
        assert!(f.input.try_recv().is_err());
        f.app.state.assert_invariants_for_test();
    }
}

#[tokio::test]
async fn target_binding_continuity_metadata_still_fences_open_until_current_frame_is_displayed() {
    for action in [KeyCode::Enter, KeyCode::Char('r')] {
        let mut f = fixture(4);
        f.frame.revision = 2;
        f.frame.items[0].detail = "Evidence age: 2s".into();
        f.app
            .state
            .integration_views
            .replace(&f.frame, Instant::now())
            .unwrap();
        key(&mut f.app, action);
        assert_eq!(f.app.state.mode, Mode::IntegrationInspector);
        assert_eq!(f.app.state.active, Some(0));
        assert!(f.app.state.integration_inspector.rename.is_none());
        draw(&mut f.app);
        key(&mut f.app, action);
        if action == KeyCode::Enter {
            assert_eq!(f.app.state.mode, Mode::Terminal);
            assert_eq!(f.app.state.active, Some(1));
        } else {
            assert_eq!(f.app.state.mode, Mode::RenamePane);
        }
        assert!(f.input.try_recv().is_err());
    }
}

#[tokio::test]
async fn target_binding_continuity_expired_owner_cannot_renew_or_reopen_into_draft() {
    let mut f = fixture(4);
    f.app.route_client_input(b"r".to_vec());
    assert!(f
        .app
        .state
        .integration_views
        .poll(&f.owner, Instant::now() + std::time::Duration::from_secs(6))
        .is_err());
    let opened = f
        .app
        .state
        .integration_views
        .open(
            &ViewOpenParams {
                source: f.owner.source.clone(),
                version: 4,
            },
            Instant::now(),
        )
        .unwrap();
    assert_ne!(opened.epoch, f.owner.epoch);
    f.frame.lease = opened.lease;
    f.frame.epoch = opened.epoch;
    f.app
        .state
        .integration_views
        .replace(&f.frame, Instant::now())
        .unwrap();
    f.app.state.name_input = "must not apply".into();
    f.app.route_client_input(vec![13]);
    assert_eq!(
        f.app.state.terminals[&f.terminal].manual_label.as_deref(),
        Some("original")
    );
    assert!(f.input.try_recv().is_err());
}

fn api_focus_other(
    f: &mut Fixture,
    terminal_focus: bool,
) -> (TerminalId, tokio::sync::mpsc::Receiver<bytes::Bytes>) {
    let pane = f.app.state.workspaces[0].tabs[0].root_pane;
    let terminal = f.app.state.terminal_id_for_pane(0, pane).unwrap();
    f.app
        .state
        .terminals
        .get_mut(&terminal)
        .unwrap()
        .set_manual_label("other original".into());
    let (runtime, input) = TerminalRuntime::test_with_channel(80, 24);
    let generation = runtime.runtime_generation().to_owned();
    f.app.terminal_runtimes.insert(terminal.clone(), runtime);
    let method = if terminal_focus {
        Method::TerminalFocus(crate::api::schema::TerminalFocusParams {
            terminal_id: terminal.to_string(),
            expected_runtime_generation: generation,
        })
    } else {
        Method::PaneFocus(crate::api::schema::PaneTarget {
            pane_id: f
                .app
                .navigation_target(&terminal.to_string())
                .unwrap()
                .pane_id
                .unwrap(),
        })
    };
    let response: Value = serde_json::from_str(&f.app.handle_api_request(Request {
        id: "abandon-targeted-rename".into(),
        method,
    }))
    .unwrap();
    assert!(response.get("result").is_some(), "{response}");
    assert_eq!(f.app.state.mode, Mode::Terminal);
    (terminal, input)
}

#[tokio::test]
async fn integration_rename_ownership_api_focus_then_ordinary_pane_save_only_changes_other_pane() {
    for terminal_focus in [false, true] {
        for revise_row in [false, true] {
            let mut f = fixture(4);
            f.app.route_client_input(b"r".to_vec());
            assert_eq!(f.app.state.mode, Mode::RenamePane);
            let (other, mut other_input) = api_focus_other(&mut f, terminal_focus);
            if revise_row {
                f.frame.revision += 1;
                f.frame.items[0].detail = "revised after modal abandonment".into();
                f.app
                    .state
                    .integration_views
                    .replace(&f.frame, Instant::now())
                    .unwrap();
            }
            f.app.route_client_input(vec![2, b'P']);
            assert_eq!(f.app.state.mode, Mode::RenamePane);
            assert!(f.app.state.rename_pane_target.is_some());
            assert_eq!(f.app.state.name_input, "other original");
            f.app.state.name_input = "other renamed".into();
            f.app.route_client_input(vec![13]);
            assert_eq!(
                f.app.state.terminals[&f.terminal].manual_label.as_deref(),
                Some("original")
            );
            assert_eq!(
                f.app.state.terminals[&other].manual_label.as_deref(),
                Some("other renamed")
            );
            assert_eq!(f.app.state.mode, Mode::Terminal);
            assert!(f.app.state.integration_inspector.rename.is_none());
            assert!(f.input.try_recv().is_err());
            assert!(other_input.try_recv().is_err());
            f.app.state.assert_invariants_for_test();
        }
    }
}

#[tokio::test]
async fn integration_rename_ownership_api_focus_then_ordinary_workspace_tab_cancel_stays_terminal()
{
    for terminal_focus in [false, true] {
        for (command, mode) in [(b'W', Mode::RenameWorkspace), (b'T', Mode::RenameTab)] {
            let mut f = fixture(4);
            f.app.route_client_input(b"r".to_vec());
            let (other, mut other_input) = api_focus_other(&mut f, terminal_focus);
            f.app.route_client_input(vec![2, command]);
            assert_eq!(f.app.state.mode, mode);
            f.app.route_client_input(vec![27]);
            assert_eq!(f.app.state.mode, Mode::Terminal);
            assert!(f.app.state.integration_inspector.rename.is_none());
            assert_eq!(
                f.app.state.terminals[&f.terminal].manual_label.as_deref(),
                Some("original")
            );
            assert_eq!(
                f.app.state.terminals[&other].manual_label.as_deref(),
                Some("other original")
            );
            assert!(f.input.try_recv().is_err());
            assert!(other_input.try_recv().is_err());
            f.app.state.assert_invariants_for_test();
        }
    }
}

#[tokio::test]
async fn integration_rename_ownership_save_and_cancel_reject_unowned_retained_draft() {
    for command in *b"PWT" {
        let mut f = fixture(4);
        f.app.route_client_input(b"r".to_vec());
        let draft = f.app.state.integration_inspector.rename.clone();
        let (other, mut other_input) = api_focus_other(&mut f, false);
        assert!(f.app.state.integration_inspector.rename.is_none());
        f.app.state.integration_inspector.rename = draft.clone();
        assert!(!f.app.save_integration_rename("not a rename modal".into()));
        assert!(f.app.state.integration_inspector.rename.is_some());
        f.app.route_client_input(vec![2, command]);
        assert!(f.app.state.integration_inspector.rename.is_none());
        // A retained foreign draft must not claim an ordinary modal's Save or Cancel.
        f.app.state.integration_inspector.rename = draft;
        assert!(!f.app.save_integration_rename("must not apply".into()));
        assert!(f.app.state.integration_inspector.rename.is_some());
        if command == b'P' {
            f.app.state.name_input = "other renamed".into();
            f.app.route_client_input(vec![13]);
        } else {
            f.app.route_client_input(vec![27]);
        }
        assert_eq!(f.app.state.mode, Mode::Terminal);
        assert!(f.app.state.integration_inspector.rename.is_none());
        assert_eq!(
            f.app.state.terminals[&f.terminal].manual_label.as_deref(),
            Some("original")
        );
        assert_eq!(
            f.app.state.terminals[&other].manual_label.as_deref(),
            Some(if command == b'P' {
                "other renamed"
            } else {
                "other original"
            })
        );
        assert!(f.input.try_recv().is_err());
        assert!(other_input.try_recv().is_err());
    }
    let mut f = fixture(4);
    f.app.route_client_input(b"r".to_vec());
    f.app.state.mode = Mode::Terminal;
    f.app
        .state
        .compute_integration_inspector(Rect::new(0, 0, 40, 24), Instant::now());
    assert!(f.app.state.integration_inspector.rename.is_none());
}

#[tokio::test]
async fn targeted_row_focuses_across_workspaces_and_rename_ignores_incidental_focus() {
    let mut f = fixture(4);
    assert_eq!(f.app.state.active, Some(0));
    key(&mut f.app, KeyCode::Char('r'));
    assert_eq!(f.app.state.mode, Mode::RenamePane);
    assert_eq!(f.app.state.active, Some(0));
    assert_eq!(f.app.state.name_input, "original");
    f.app
        .handle_rename_key_via_api(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    draw(&mut f.app);
    key(&mut f.app, KeyCode::Enter);
    assert_eq!(f.app.state.active, Some(1));
    assert_eq!(f.app.state.workspaces[1].active_tab, 0);
    assert_eq!(
        f.app.state.workspaces[1].focused_pane_id(),
        Some(f.app.state.workspaces[1].tabs[0].root_pane)
    );
    assert_eq!(f.app.state.mode, Mode::Terminal);
    assert!(f
        .app
        .state
        .integration_views
        .poll(&f.owner, Instant::now())
        .unwrap()
        .intents
        .is_empty());
    f.app.state.open_integration_inspector();
    draw(&mut f.app);
    key(&mut f.app, KeyCode::Char('r'));
    assert_eq!(f.app.state.mode, Mode::RenamePane);
    assert_eq!(f.app.state.name_input, "original");
    f.app.state.active = Some(0);
    f.app.state.selected = 0;
    // Leaving inspector invalidates captures, not the pinned modal draft.
    f.app
        .state
        .compute_integration_inspector(Rect::new(0, 0, 1, 1), Instant::now());
    f.app.state.session_dirty = false;
    save(&mut f.app, "renamed");
    assert_eq!(
        f.app.state.terminals[&f.terminal].manual_label.as_deref(),
        Some("renamed")
    );
    assert!(f.app.state.session_dirty);
    let snapshot = crate::persist::capture(
        &f.app.state.workspaces,
        &f.app.state.terminals,
        &f.app.terminal_runtimes,
        f.app.state.active,
        f.app.state.selected,
        f.app.state.sidebar_width,
        Default::default(),
        Default::default(),
    );
    let pane = f.app.state.workspaces[1].tabs[0].root_pane;
    assert_eq!(
        snapshot.workspaces[1].tabs[0].panes[&pane.raw()]
            .label
            .as_deref(),
        Some("renamed")
    );
    assert_eq!(f.app.state.active, Some(0));
    assert_eq!(f.app.state.mode, Mode::IntegrationInspector);
    assert!(f.input.try_recv().is_err());
    f.app.state.assert_invariants_for_test();
}

#[tokio::test]
async fn targeted_row_cancel_preserves_and_blank_save_clears_manual_label() {
    let mut f = fixture(4);
    key(&mut f.app, KeyCode::Char('r'));
    f.app.state.name_input.clear();
    f.app
        .handle_rename_key_via_api(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(
        f.app.state.terminals[&f.terminal].manual_label.as_deref(),
        Some("original")
    );
    assert!(f.app.state.integration_inspector.rename.is_none());
    draw(&mut f.app);
    key(&mut f.app, KeyCode::Char('r'));
    save(&mut f.app, "  ");
    assert!(f.app.state.terminals[&f.terminal].manual_label.is_none());
    assert!(f.input.try_recv().is_err());
}

#[tokio::test]
async fn targeted_row_stale_drafts_never_retarget_or_rename() {
    for failure in [
        "target",
        "target-returned",
        "row-readded",
        "target-readded",
        "source",
        "expired",
        "epoch",
        "closed",
        "runtime",
        "missing",
        "exited",
        "ambiguous",
        "swapped",
        "moved",
        "pane_closed",
    ] {
        let mut f = fixture(4);
        key(&mut f.app, KeyCode::Char('r'));
        assert_eq!(f.app.state.mode, Mode::RenamePane, "{failure}");
        match failure {
            "pane_closed" => {
                assert!(f.app.state.workspaces[1].close_tab(0));
            }
            "moved" => {
                let pane_id = f
                    .app
                    .navigation_target(&f.terminal.to_string())
                    .unwrap()
                    .pane_id
                    .unwrap();
                let response: Value = serde_json::from_str(&f.app.handle_api_request(Request {
                    id: "move".into(),
                    method: Method::PaneMove(crate::api::schema::PaneMoveParams {
                        pane_id,
                        destination: crate::api::schema::PaneMoveDestination::NewTab {
                            workspace_id: Some(f.app.state.workspaces[1].id.clone()),
                            label: None,
                        },
                        focus: false,
                    }),
                }))
                .unwrap();
                assert!(response.get("result").is_some(), "{response}");
                // Runtime still exists and the row is unchanged; the saved pane/tab is not.
                f.app.state.mode = Mode::RenamePane;
            }
            "target" => {
                f.frame.revision += 1;
                f.frame.items[0]
                    .terminal_target
                    .as_mut()
                    .unwrap()
                    .terminal_id = "other".into();
                f.app
                    .state
                    .integration_views
                    .replace(&f.frame, Instant::now())
                    .unwrap();
            }
            "target-returned" | "row-readded" | "target-readded" => {
                let rows = f.frame.items.clone();
                f.frame.revision = 2;
                match failure {
                    "target-returned" => {
                        f.frame.items[0]
                            .terminal_target
                            .as_mut()
                            .unwrap()
                            .terminal_id = "other".into()
                    }
                    "row-readded" => f.frame.items.clear(),
                    _ => f.frame.items[0].terminal_target = None,
                }
                f.app
                    .state
                    .integration_views
                    .replace(&f.frame, Instant::now())
                    .unwrap();
                f.frame.revision = 3;
                f.frame.items = rows;
                f.app
                    .state
                    .integration_views
                    .replace(&f.frame, Instant::now())
                    .unwrap();
            }
            "source" => {
                f.app.state.integration_inspector.source = Some("other".into());
            }
            "expired" => {
                f.app
                    .state
                    .integration_views
                    .expire(Instant::now() + std::time::Duration::from_secs(6));
            }
            "closed" | "epoch" => {
                f.app
                    .state
                    .integration_views
                    .close(&f.owner, Instant::now())
                    .unwrap();
                if failure == "epoch" {
                    let opened = f
                        .app
                        .state
                        .integration_views
                        .open(
                            &ViewOpenParams {
                                source: "coven".into(),
                                version: 4,
                            },
                            Instant::now(),
                        )
                        .unwrap();
                    f.frame.lease = opened.lease;
                    f.frame.epoch = opened.epoch;
                    f.app
                        .state
                        .integration_views
                        .replace(&f.frame, Instant::now())
                        .unwrap();
                }
            }
            "runtime" => {
                let (runtime, _) = TerminalRuntime::test_with_channel(80, 24);
                f.app.terminal_runtimes.insert(f.terminal.clone(), runtime);
            }
            "missing" => {
                f.app.terminal_runtimes.remove(&f.terminal);
            }
            "exited" => {
                let mut runtime = f.app.terminal_runtimes.remove(&f.terminal).unwrap();
                runtime.test_set_process_exited(true);
                f.app.terminal_runtimes.insert(f.terminal.clone(), runtime);
            }
            "ambiguous" | "swapped" => {
                let a = f.app.state.workspaces[0].tabs[0].root_pane;
                let b = f.app.state.workspaces[1].tabs[0].root_pane;
                let other = f.app.state.workspaces[0].tabs[0].panes[&a]
                    .attached_terminal_id
                    .clone();
                f.app.state.workspaces[0].tabs[0]
                    .panes
                    .get_mut(&a)
                    .unwrap()
                    .attached_terminal_id = f.terminal.clone();
                if failure == "swapped" {
                    f.app.state.workspaces[1].tabs[0]
                        .panes
                        .get_mut(&b)
                        .unwrap()
                        .attached_terminal_id = other;
                }
            }
            _ => unreachable!(),
        }
        f.app.state.session_dirty = false;
        save(&mut f.app, "must not apply");
        assert_eq!(
            f.app.state.terminals[&f.terminal].manual_label.as_deref(),
            Some("original"),
            "{failure}"
        );
        assert!(!f.app.state.session_dirty, "{failure}");
        assert!(f.input.try_recv().is_err(), "{failure}");
    }
}

#[tokio::test]
async fn targeted_row_actions_require_displayed_frame_and_live_exact_identity() {
    for failure in [
        "undisplayed",
        "generation",
        "missing",
        "exited",
        "detached",
        "ambiguous",
    ] {
        for action in [KeyCode::Enter, KeyCode::Char('r')] {
            let mut f = fixture(4);
            match failure {
                "undisplayed" => {
                    f.app.state.integration_inspector.displayed = None;
                }
                "generation" => {
                    f.frame.revision += 1;
                    f.frame.items[0]
                        .terminal_target
                        .as_mut()
                        .unwrap()
                        .runtime_generation = "wrong".into();
                    f.app
                        .state
                        .integration_views
                        .replace(&f.frame, Instant::now())
                        .unwrap();
                    draw(&mut f.app);
                }
                "missing" => {
                    f.app.terminal_runtimes.remove(&f.terminal);
                }
                "exited" => {
                    let mut runtime = f.app.terminal_runtimes.remove(&f.terminal).unwrap();
                    runtime.test_set_process_exited(true);
                    f.app.terminal_runtimes.insert(f.terminal.clone(), runtime);
                }
                "detached" => {
                    let pane = f.app.state.workspaces[1].tabs[0].root_pane;
                    f.app.state.workspaces[1].tabs[0]
                        .panes
                        .get_mut(&pane)
                        .unwrap()
                        .attached_terminal_id = TerminalId::alloc();
                }
                "ambiguous" => {
                    let pane = f.app.state.workspaces[0].tabs[0].root_pane;
                    f.app.state.workspaces[0].tabs[0]
                        .panes
                        .get_mut(&pane)
                        .unwrap()
                        .attached_terminal_id = f.terminal.clone();
                }
                _ => unreachable!(),
            }
            let focus = f.app.state.current_pane_focus_target();
            key(&mut f.app, action);
            assert_eq!(f.app.state.mode, Mode::IntegrationInspector, "{failure}");
            assert_eq!(f.app.state.current_pane_focus_target(), focus);
            assert!(f.app.state.integration_inspector.rename.is_none());
            assert!(f.input.try_recv().is_err());
        }
    }
}

#[tokio::test]
async fn old_and_targetless_rows_keep_diagnostic_selection_and_search_r_is_text() {
    for version in 1..=4 {
        let mut f = fixture(version);
        if version == 4 {
            f.frame.revision += 1;
            f.frame.items[0].terminal_target = None;
            f.app
                .state
                .integration_views
                .replace(&f.frame, Instant::now())
                .unwrap();
            draw(&mut f.app);
        }
        key(&mut f.app, KeyCode::Char('r'));
        assert_eq!(f.app.state.mode, Mode::IntegrationInspector);
        assert!(f.app.state.integration_inspector.rename.is_none());
        draw(&mut f.app);
        key(&mut f.app, KeyCode::Enter);
        assert_eq!(
            f.app
                .state
                .integration_views
                .poll(&f.owner, Instant::now())
                .unwrap()
                .intents
                .len(),
            1
        );
        key(&mut f.app, KeyCode::Char('/'));
        key(&mut f.app, KeyCode::Char('r'));
        assert_eq!(f.app.state.integration_inspector.query, "r");
        assert!(f.input.try_recv().is_err());
    }
}

#[tokio::test]
async fn guarded_pane_rename_checks_runtime_at_mutation_and_legacy_callers_remain_compatible() {
    for failure in ["none", "generation", "terminal", "missing", "exited"] {
        let mut f = fixture(4);
        let pane_id = f
            .app
            .navigation_target(&f.terminal.to_string())
            .unwrap()
            .pane_id
            .unwrap();
        let mut expected = f.frame.items[0].terminal_target.clone().unwrap();
        match failure {
            "generation" => expected.runtime_generation = "stale".into(),
            "terminal" => expected.terminal_id = "other".into(),
            "missing" => {
                f.app.terminal_runtimes.remove(&f.terminal);
            }
            "exited" => {
                let mut runtime = f.app.terminal_runtimes.remove(&f.terminal).unwrap();
                runtime.test_set_process_exited(true);
                f.app.terminal_runtimes.insert(f.terminal.clone(), runtime);
            }
            _ => {}
        }
        let params = PaneRenameParams {
            pane_id,
            label: Some("new label".into()),
            expected_terminal: Some(expected),
        };
        f.app.state.session_dirty = false;
        let response: Value = serde_json::from_str(&f.app.handle_api_request(Request {
            id: "rename".into(),
            method: Method::PaneRename(params.clone()),
        }))
        .unwrap();
        assert_eq!(
            response.get("result").is_some(),
            failure == "none",
            "{failure}: {response}"
        );
        assert_eq!(f.app.state.session_dirty, failure == "none");
        if failure != "none" {
            assert_eq!(
                f.app.state.terminals[&f.terminal].manual_label.as_deref(),
                Some("original")
            );
            let response: Value = serde_json::from_str(&f.app.handle_api_request(Request {
                id: "legacy".into(),
                method: Method::PaneRename(PaneRenameParams {
                    expected_terminal: None,
                    ..params
                }),
            }))
            .unwrap();
            assert!(response.get("result").is_some());
        }
        assert_eq!(
            f.app.state.terminals[&f.terminal].manual_label.as_deref(),
            Some("new label")
        );
        assert!(f.input.try_recv().is_err());
    }
}
