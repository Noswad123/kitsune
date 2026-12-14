use super::*;
use crate::api::schema::{
    Method, Request, RuntimeFocusParams, RuntimeFocusTarget, RuntimeFocusWorkspaceParams,
};
use crate::app::test_support::{app_from_state, legacy_control_snapshot};

#[tokio::test]
async fn runtime_control_empty_headless_dispatch_with_app_client_never_bootstraps() {
    let mut server = test_headless_server_with_app(app_from_state(AppState::test_new()));
    server.clients.insert(1, test_app_client(Some(true), 1));
    server.foreground_client_id = Some(1);
    server.sync_foreground_client_state();
    let incarnation = server.app.state.runtime_incarnation.clone();
    for (method, refresh, error) in [
        (Method::RuntimeDescribe(Default::default()), false, None),
        (
            Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
                expected_incarnation: incarnation.clone(),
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
        (
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: incarnation,
                target: RuntimeFocusTarget::Tab {
                    workspace_id: "missing".into(),
                    tab_id: "missing".into(),
                },
            }),
            true,
            Some("workspace_not_found"),
        ),
        (
            Method::RuntimeFocus(RuntimeFocusParams {
                expected_incarnation: "stale".into(),
                target: RuntimeFocusTarget::Workspace {
                    workspace_id: "missing".into(),
                },
            }),
            true,
            Some("runtime_incarnation_mismatch"),
        ),
    ] {
        let before = legacy_control_snapshot(&server.app);
        let (respond_to, response) = std::sync::mpsc::channel();
        assert_eq!(
            server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
                request: Request {
                    id: "empty-runtime".into(),
                    method
                },
                respond_to,
                response_write_complete: None,
            }),
            refresh
        );
        let response: serde_json::Value =
            serde_json::from_str(&response.try_recv().unwrap()).unwrap();
        if let Some(error) = error {
            assert_eq!(response["error"]["code"], error);
        } else {
            assert_eq!(response["result"]["type"], "runtime_description");
            assert_eq!(
                response["result"]["runtime"]["embedded_attachment"],
                serde_json::json!({"version":1})
            );
            assert_eq!(
                response["result"]["runtime"]["workspaces"],
                serde_json::json!([])
            );
            assert!(response["result"]["runtime"]["focused_workspace_id"].is_null());
        }
        assert_eq!(legacy_control_snapshot(&server.app), before);
        assert!(server.app.state.workspaces.is_empty());
        assert!(server.app.state.terminals.is_empty());
        assert_eq!(server.app.terminal_runtimes.len(), 0);
        assert!(!server.app.state.session_dirty);
        assert!(server.app.session_save_deadline.is_none());
        server.app.state.assert_invariants_for_test();
    }
}

#[tokio::test]
async fn runtime_control_headless_shutdown_guard_precedes_discovery_and_focus() {
    let mut server = test_headless_server_with_app(app_from_state(AppState::test_new()));
    server.shutting_down = true;
    for method in [
        Method::RuntimeDescribe(Default::default()),
        Method::RuntimeFocusWorkspace(RuntimeFocusWorkspaceParams {
            expected_incarnation: server.app.state.runtime_incarnation.clone(),
            workspace_id: "missing".into(),
        }),
        Method::RuntimeFocus(RuntimeFocusParams {
            expected_incarnation: server.app.state.runtime_incarnation.clone(),
            target: RuntimeFocusTarget::Workspace {
                workspace_id: "missing".into(),
            },
        }),
    ] {
        let before = legacy_control_snapshot(&server.app);
        let (respond_to, response) = std::sync::mpsc::channel();
        assert!(
            !server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
                request: Request {
                    id: "shutdown".into(),
                    method
                },
                respond_to,
                response_write_complete: None,
            })
        );
        let response: serde_json::Value =
            serde_json::from_str(&response.try_recv().unwrap()).unwrap();
        assert_eq!(response["error"]["code"], "server_unavailable");
        assert_eq!(legacy_control_snapshot(&server.app), before);
    }
}
