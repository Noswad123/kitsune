use crate::api::schema::{
    AttachmentStreamDescriptor, EmbeddedAttachmentDescriptor, ResponseResult,
    RuntimeControlDescriptor, RuntimeDescription, RuntimeFocusParams, RuntimeFocusTarget,
    RuntimeFocusWorkspaceParams, RuntimeNavigationDescriptor, RuntimePaneInfo, RuntimeTabInfo,
    RuntimeWorkspaceInfo, WorkspaceWorktreeInfo, ATTACHMENT_STREAM_VERSION,
    EMBEDDED_ATTACHMENT_VERSION, RUNTIME_CONTROL_VERSION, RUNTIME_NAVIGATION_VERSION,
};
use crate::app::App;

use super::responses::{encode_error, encode_success};

impl App {
    pub(super) fn handle_runtime_describe(&self, id: String) -> String {
        let runtime = RuntimeDescription {
            runtime_navigation: Some(RuntimeNavigationDescriptor {
                version: RUNTIME_NAVIGATION_VERSION,
            }),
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
                .enumerate()
                .map(|(ws_idx, ws)| RuntimeWorkspaceInfo {
                    tabs: ws
                        .tabs
                        .iter()
                        .enumerate()
                        .filter_map(|(tab_idx, tab)| {
                            Some(RuntimeTabInfo {
                                tab_id: self.public_tab_id(ws_idx, tab_idx)?,
                                label: ws.tab_display_name(tab_idx)?,
                                panes: tab
                                    .layout
                                    .pane_ids()
                                    .into_iter()
                                    .filter_map(|pane| {
                                        let terminal_id = tab.terminal_id(pane)?;
                                        let terminal = self.state.terminals.get(terminal_id)?;
                                        let pane_id = self.public_pane_id(ws_idx, pane)?;
                                        Some(RuntimePaneInfo {
                                            label: terminal
                                                .manual_label
                                                .clone()
                                                .unwrap_or_else(|| pane_id.clone()),
                                            pane_id,
                                            terminal_id: terminal_id.to_string(),
                                            runtime_generation: self
                                                .terminal_runtimes
                                                .get(terminal_id)
                                                .filter(|runtime| !runtime.process_exited())
                                                .map(|runtime| {
                                                    runtime.runtime_generation().to_owned()
                                                }),
                                        })
                                    })
                                    .collect(),
                            })
                        })
                        .collect(),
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

    pub(super) fn handle_runtime_focus(
        &mut self,
        id: String,
        params: RuntimeFocusParams,
    ) -> String {
        if params.expected_incarnation != self.state.runtime_incarnation {
            return encode_error(
                id,
                "runtime_incarnation_mismatch",
                "The runtime owner changed",
            );
        }
        if !params.target.valid_tokens() {
            return encode_error(
                id,
                "invalid_target",
                "Focus requires exact bounded resource IDs and generation",
            );
        }
        // Resolve exact current identities without any name, positional or historical aliases.
        let mut workspaces = self
            .state
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, ws)| ws.id == params.target.workspace_id());
        let Some((ws_idx, ws)) = workspaces.next() else {
            return encode_error(id, "workspace_not_found", "Exact workspace not found");
        };
        if workspaces.next().is_some() {
            return encode_error(id, "workspace_id_ambiguous", "Workspace ID is not unique");
        }
        let tab_id = match &params.target {
            RuntimeFocusTarget::Workspace { .. } => None,
            RuntimeFocusTarget::Tab { tab_id, .. } | RuntimeFocusTarget::Pane { tab_id, .. } => {
                Some(tab_id)
            }
        };
        let mut tab_idx = None;
        if let Some(tab_id) = tab_id {
            for index in 0..ws.tabs.len() {
                if self.public_tab_id(ws_idx, index).as_ref() == Some(tab_id)
                    && tab_idx.replace(index).is_some()
                {
                    return encode_error(id, "tab_id_ambiguous", "Tab ID is not unique");
                }
            }
            if tab_idx.is_none() {
                return encode_error(
                    id,
                    "tab_not_found",
                    "Exact tab is no longer in the workspace",
                );
            }
        }
        let mut pane_target = None;
        if let RuntimeFocusTarget::Pane {
            pane_id,
            terminal_id,
            expected_runtime_generation,
            ..
        } = &params.target
        {
            let target = match self.navigation_target(terminal_id) {
                Ok(target) => target,
                Err(code) => {
                    return encode_error(id, code, "Exact terminal attachment is unavailable")
                }
            };
            let Some((owner_ws, owner_tab, pane)) = target.attachment else {
                return encode_error(id, "terminal_detached", "Terminal is not attached");
            };
            if owner_ws != ws_idx
                || Some(owner_tab) != tab_idx
                || target.pane_id.as_ref() != Some(pane_id)
                || ws
                    .tabs
                    .iter()
                    .flat_map(|tab| tab.layout.pane_ids())
                    .filter(|&p| self.public_pane_id(ws_idx, p).as_ref() == Some(pane_id))
                    .count()
                    != 1
            {
                return encode_error(
                    id,
                    "runtime_target_mismatch",
                    "Pane ancestry or attachment changed",
                );
            }
            let Some(runtime) = self.terminal_runtimes.get(&target.terminal_id) else {
                return encode_error(
                    id,
                    "terminal_unavailable",
                    "Terminal runtime is unavailable",
                );
            };
            if runtime.runtime_generation() != expected_runtime_generation.as_str() {
                return encode_error(
                    id,
                    "runtime_generation_mismatch",
                    "Terminal runtime was replaced",
                );
            }
            if runtime.process_exited() {
                return encode_error(id, "terminal_exited", "Terminal runtime has exited");
            }
            pane_target = Some(pane);
        }
        // No mutations before all owner, ancestry, attachment and runtime checks succeed.
        if let Some(pane) = pane_target {
            self.state.focus_pane_in_workspace(ws_idx, pane);
        } else if let Some(tab) = tab_idx {
            self.state.switch_workspace_tab(ws_idx, tab);
        } else {
            self.state.switch_workspace(ws_idx);
        }
        encode_success(
            id,
            ResponseResult::RuntimeFocused {
                incarnation: self.state.runtime_incarnation.clone(),
                target: params.target,
            },
        )
    }
}
