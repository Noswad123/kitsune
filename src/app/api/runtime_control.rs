use crate::api::schema::{
    AttachmentStreamDescriptor, EmbeddedAttachmentDescriptor, ResponseResult,
    RuntimeControlDescriptor, RuntimeDescription, RuntimeFocusWorkspaceParams,
    RuntimeWorkspaceInfo, WorkspaceWorktreeInfo, ATTACHMENT_STREAM_VERSION,
    EMBEDDED_ATTACHMENT_VERSION, RUNTIME_CONTROL_VERSION,
};
use crate::app::App;

use super::responses::{encode_error, encode_success};

impl App {
    pub(super) fn handle_runtime_describe(&self, id: String) -> String {
        let runtime = RuntimeDescription {
            #[cfg(unix)]
            attachment_input_fence: (self.state.embedded_attachment_available
                && crate::platform::capabilities().attachment_stream)
                .then_some(crate::api::schema::AttachmentInputFenceDescriptor {
                    version: crate::api::schema::ATTACHMENT_INPUT_FENCE_VERSION,
                }),
            #[cfg(not(unix))]
            attachment_input_fence: None,
            attachment_control: (self.state.embedded_attachment_available
                && crate::platform::capabilities().attachment_stream)
                .then_some(crate::api::schema::AttachmentControlDescriptor {
                    version: crate::api::schema::ATTACHMENT_CONTROL_VERSION,
                }),
            attachment_stream: (self.state.embedded_attachment_available
                && crate::platform::capabilities().attachment_stream)
                .then_some(AttachmentStreamDescriptor {
                    version: ATTACHMENT_STREAM_VERSION,
                }),
            embedded_attachment: self.state.embedded_attachment_available.then_some(
                EmbeddedAttachmentDescriptor {
                    version: EMBEDDED_ATTACHMENT_VERSION,
                },
            ),
            runtime_control: RuntimeControlDescriptor {
                version: RUNTIME_CONTROL_VERSION,
            },
            incarnation: self.state.runtime_incarnation.clone(),
            session: self.state.runtime_session.clone(),
            version: crate::build_info::version(),
            protocol: crate::protocol::PROTOCOL_VERSION,
            focused_workspace_id: self
                .state
                .active
                .and_then(|index| self.state.workspaces.get(index))
                .map(|ws| ws.id.clone()),
            workspaces: self
                .state
                .workspaces
                .iter()
                .map(|ws| RuntimeWorkspaceInfo {
                    workspace_id: ws.id.clone(),
                    label: ws.display_name_from(&self.state.terminals, &self.terminal_runtimes),
                    git_branch: ws
                        .verified_branch_from(&self.state.terminals, &self.terminal_runtimes),
                    tokens: ws.metadata_tokens.values(),
                    worktree: ws.worktree_space().map(|space| WorkspaceWorktreeInfo {
                        repo_key: space.key.clone(),
                        repo_name: space.label.clone(),
                        repo_root: space.repo_root.display().to_string(),
                        checkout_path: space.checkout_path.display().to_string(),
                        is_linked_worktree: space.is_linked_worktree,
                    }),
                })
                .collect(),
        };
        encode_success(
            id,
            ResponseResult::RuntimeDescription {
                runtime: Box::new(runtime),
            },
        )
    }

    pub(super) fn handle_runtime_focus_workspace(
        &mut self,
        id: String,
        params: RuntimeFocusWorkspaceParams,
    ) -> String {
        if params.expected_incarnation != self.state.runtime_incarnation {
            return encode_error(
                id,
                "runtime_incarnation_mismatch",
                "The runtime owner changed; refresh runtime.describe before selecting a workspace",
            );
        }
        let mut matches = self
            .state
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, ws)| ws.id == params.workspace_id);
        let Some((index, _)) = matches.next() else {
            return encode_error(id, "workspace_not_found", "Workspace ID not found");
        };
        if matches.next().is_some() {
            return encode_error(id, "workspace_id_ambiguous", "Workspace ID is not unique");
        }
        self.state.switch_workspace(index);
        encode_success(
            id,
            ResponseResult::RuntimeWorkspaceFocused {
                incarnation: self.state.runtime_incarnation.clone(),
                workspace_id: params.workspace_id,
            },
        )
    }
}
