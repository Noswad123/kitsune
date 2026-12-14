use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Compatibility contract for neutral runtime discovery and checked workspace focus.
pub const RUNTIME_CONTROL_VERSION: u32 = 1;
pub const RUNTIME_NAVIGATION_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeNavigationDescriptor {
    pub version: u32,
}

/// Compatibility contract for owner-checked embedded admission.
pub const EMBEDDED_ATTACHMENT_VERSION: u32 = 1;

pub const ATTACHMENT_STREAM_VERSION: u32 = 1;
pub const ATTACHMENT_CONTROL_VERSION: u32 = 1;
pub const ATTACHMENT_INPUT_FENCE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentInputFenceDescriptor {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentControlDescriptor {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AttachmentStreamDescriptor {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EmbeddedAttachmentDescriptor {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeControlDescriptor {
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeDescription {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_navigation: Option<RuntimeNavigationDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_input_fence: Option<AttachmentInputFenceDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_control: Option<AttachmentControlDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_stream: Option<AttachmentStreamDescriptor>,
    pub runtime_control: RuntimeControlDescriptor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_attachment: Option<EmbeddedAttachmentDescriptor>,
    pub incarnation: String,
    pub session: String,
    pub version: String,
    pub protocol: u32,
    pub focused_workspace_id: Option<String>,
    pub workspaces: Vec<RuntimeWorkspaceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeWorkspaceInfo {
    #[serde(default)]
    pub tabs: Vec<RuntimeTabInfo>,
    pub workspace_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[schemars(schema_with = "super::common::metadata_token_values_schema")]
    pub tokens: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<super::WorkspaceWorktreeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeFocusWorkspaceParams {
    pub expected_incarnation: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimeTabInfo {
    pub tab_id: String,
    pub label: String,
    pub panes: Vec<RuntimePaneInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuntimePaneInfo {
    pub pane_id: String,
    pub label: String,
    pub terminal_id: String,
    pub runtime_generation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeFocusParams {
    pub expected_incarnation: String,
    pub target: RuntimeFocusTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeFocusTarget {
    Workspace {
        workspace_id: String,
    },
    Tab {
        workspace_id: String,
        tab_id: String,
    },
    Pane {
        workspace_id: String,
        tab_id: String,
        pane_id: String,
        terminal_id: String,
        expected_runtime_generation: String,
    },
}

impl RuntimeFocusTarget {
    pub fn workspace_id(&self) -> &str {
        match self {
            Self::Workspace { workspace_id }
            | Self::Tab { workspace_id, .. }
            | Self::Pane { workspace_id, .. } => workspace_id,
        }
    }

    pub(crate) fn valid_tokens(&self) -> bool {
        let valid = |value: &str| {
            !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
        };
        valid(self.workspace_id())
            && match self {
                Self::Workspace { .. } => true,
                Self::Tab { tab_id, .. } => valid(tab_id),
                Self::Pane {
                    tab_id,
                    pane_id,
                    terminal_id,
                    expected_runtime_generation,
                    ..
                } => [tab_id, pane_id, terminal_id, expected_runtime_generation]
                    .into_iter()
                    .all(|v| valid(v)),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::schema::{EmptyParams, Method, Request, ResponseResult};
    use serde_json::json;

    #[test]
    fn resource_focus_is_strict_and_requires_pane_generation() {
        let valid = json!({"expected_incarnation":"owner", "target":{
            "kind":"pane", "workspace_id":"w1", "tab_id":"w1:t1", "pane_id":"w1:p1",
            "terminal_id":"terminal", "expected_runtime_generation":"generation"
        }});
        let params: RuntimeFocusParams = serde_json::from_value(valid.clone()).unwrap();
        assert_eq!(serde_json::to_value(params).unwrap(), valid);
        for field in [
            "workspace_id",
            "tab_id",
            "pane_id",
            "terminal_id",
            "expected_runtime_generation",
        ] {
            let mut invalid = valid.clone();
            invalid["target"].as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<RuntimeFocusParams>(invalid).is_err(),
                "{field}"
            );
        }
        let mut invalid = valid.clone();
        invalid["target"]["alias"] = json!("not permitted");
        assert!(serde_json::from_value::<RuntimeFocusParams>(invalid).is_err());
        let mut invalid = valid;
        invalid["ignored"] = json!(true);
        assert!(serde_json::from_value::<RuntimeFocusParams>(invalid).is_err());
        let old: RuntimeWorkspaceInfo =
            serde_json::from_value(json!({"workspace_id":"w1", "label":"old"})).unwrap();
        assert!(old.tabs.is_empty());
    }

    #[test]
    fn embedded_descriptor_is_optional_and_does_not_gate_runtime_control() {
        let old = json!({
            "runtime_control":{"version":1}, "incarnation":"owner", "session":"default",
            "version":"build", "protocol":18, "focused_workspace_id":null, "workspaces":[]
        });
        let runtime: RuntimeDescription = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(runtime.runtime_navigation, None);
        assert_eq!(runtime.embedded_attachment, None);
        assert_eq!(runtime.attachment_stream, None);
        assert_eq!(runtime.attachment_control, None);
        assert_eq!(runtime.attachment_input_fence, None);
        assert_eq!(serde_json::to_value(&runtime).unwrap(), old);
        for version in [EMBEDDED_ATTACHMENT_VERSION, 99] {
            let mut advertised = old.clone();
            advertised["embedded_attachment"] = json!({"version":version});
            let runtime: RuntimeDescription = serde_json::from_value(advertised.clone()).unwrap();
            assert_eq!(runtime.runtime_control.version, RUNTIME_CONTROL_VERSION);
            assert_eq!(
                runtime.embedded_attachment,
                Some(EmbeddedAttachmentDescriptor { version })
            );
            assert_eq!(serde_json::to_value(runtime).unwrap(), advertised);
        }
        let schema = serde_json::to_value(schemars::schema_for!(RuntimeDescription)).unwrap();
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("embedded_attachment")));
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("attachment_stream")));
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("attachment_control")));
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("attachment_input_fence")));
        let mut advertised = old;
        advertised["attachment_stream"] = json!({"version": ATTACHMENT_STREAM_VERSION});
        let runtime: RuntimeDescription = serde_json::from_value(advertised.clone()).unwrap();
        assert_eq!(
            runtime.attachment_stream,
            Some(AttachmentStreamDescriptor { version: 1 })
        );
        assert_eq!(serde_json::to_value(runtime).unwrap(), advertised);
        advertised["attachment_input_fence"] = json!({"version":ATTACHMENT_INPUT_FENCE_VERSION});
        let runtime: RuntimeDescription = serde_json::from_value(advertised.clone()).unwrap();
        assert_eq!(
            runtime.attachment_input_fence,
            Some(AttachmentInputFenceDescriptor { version: 1 })
        );
        assert_eq!(serde_json::to_value(runtime).unwrap(), advertised);
        advertised["attachment_control"] = json!({"version":ATTACHMENT_CONTROL_VERSION});
        let runtime: RuntimeDescription = serde_json::from_value(advertised.clone()).unwrap();
        assert_eq!(
            runtime.attachment_control,
            Some(AttachmentControlDescriptor { version: 1 })
        );
        assert_eq!(serde_json::to_value(runtime).unwrap(), advertised);
    }

    #[test]
    fn runtime_methods_and_responses_have_public_wire_names() {
        let describe = Request {
            id: "describe".into(),
            method: Method::RuntimeDescribe(EmptyParams::default()),
        };
        assert_eq!(
            serde_json::to_value(&describe).unwrap(),
            json!({
                "id":"describe", "method":"runtime.describe", "params":{}
            })
        );
        let focus = json!({"id":"focus", "method":"runtime.focus_workspace",
            "params":{"expected_incarnation":"opaque", "workspace_id":" 1 "}});
        let request: Request = serde_json::from_value(focus.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), focus);
        let runtime = RuntimeDescription {
            runtime_navigation: None,
            attachment_input_fence: None,
            attachment_control: None,
            attachment_stream: None,
            embedded_attachment: None,
            runtime_control: RuntimeControlDescriptor {
                version: RUNTIME_CONTROL_VERSION,
            },
            incarnation: "opaque".into(),
            session: "default".into(),
            version: "test-build".into(),
            protocol: crate::protocol::PROTOCOL_VERSION,
            focused_workspace_id: None,
            workspaces: Vec::new(),
        };
        let response = ResponseResult::RuntimeDescription {
            runtime: Box::new(runtime),
        };
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["type"], "runtime_description");
        assert!(encoded["runtime"]
            .as_object()
            .unwrap()
            .contains_key("focused_workspace_id"));
        assert_eq!(
            serde_json::from_value::<ResponseResult>(encoded).unwrap(),
            response
        );
        let focused = ResponseResult::RuntimeWorkspaceFocused {
            incarnation: "opaque".into(),
            workspace_id: "exact".into(),
        };
        assert_eq!(
            serde_json::to_value(focused).unwrap(),
            json!({
                "type":"runtime_workspace_focused", "incarnation":"opaque", "workspace_id":"exact"
            })
        );
    }

    #[test]
    fn runtime_focus_fence_and_target_are_required_in_serde_and_schema() {
        for params in [
            json!({}),
            json!({"workspace_id":"w1"}),
            json!({"expected_incarnation":"e"}),
        ] {
            assert!(serde_json::from_value::<Request>(json!({
                "id":"focus", "method":"runtime.focus_workspace", "params":params
            }))
            .is_err());
        }
        let schema =
            serde_json::to_value(schemars::schema_for!(RuntimeFocusWorkspaceParams)).unwrap();
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&json!("expected_incarnation")));
        assert!(required.contains(&json!("workspace_id")));
        let request_schema = serde_json::to_string(&schemars::schema_for!(Request)).unwrap();
        assert!(request_schema.contains("runtime.describe"));
        assert!(request_schema.contains("runtime.focus_workspace"));
        let response_schema =
            serde_json::to_string(&schemars::schema_for!(ResponseResult)).unwrap();
        assert!(response_schema.contains("runtime_description"));
        assert!(response_schema.contains("runtime_workspace_focused"));
        let inventory_schema =
            serde_json::to_string(&schemars::schema_for!(RuntimeWorkspaceInfo)).unwrap();
        assert!(!inventory_schema.contains("agent_status"));
    }
}
