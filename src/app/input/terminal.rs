use bytes::Bytes;
use crossterm::event::KeyCode;
use regex::Regex;
use tracing::{debug, warn};

use crate::{
    app::{App, InputSourceId, Mode, TerminalInputTarget},
    input::TerminalKey,
};

struct PreparedPaneInput {
    ws_idx: usize,
    pane_id: crate::layout::PaneId,
    target: TerminalInputTarget,
    bytes: Bytes,
}

const DEFAULT_SMART_NAV_PASSTHROUGH_REGEX: &str =
    "(^|/)(g?view|l?n?vim?x?|fzf|hx|helix|lazygit)(diff)?$";

enum PreparedPopupInput {
    NotOpen,
    Consumed,
    Bytes {
        target: TerminalInputTarget,
        bytes: Bytes,
    },
}

fn is_modifier_only_key(code: &KeyCode) -> bool {
    matches!(code, KeyCode::Modifier(_))
}

impl App {
    #[cfg(test)]
    pub(crate) fn handle_terminal_key_headless(
        &mut self,
        key: TerminalKey,
    ) -> Option<TerminalInputTarget> {
        self.handle_terminal_key_headless_from(crate::app::LOCAL_INPUT_SOURCE, key)
    }

    pub(crate) fn handle_terminal_key_headless_from(
        &mut self,
        source_id: InputSourceId,
        key: TerminalKey,
    ) -> Option<TerminalInputTarget> {
        match self.prepare_popup_key_forward(key) {
            PreparedPopupInput::NotOpen => {}
            PreparedPopupInput::Consumed => return None,
            PreparedPopupInput::Bytes { target, bytes } => {
                if !self.can_track_terminal_input(source_id, &target, key) {
                    return None;
                }
                let Some(runtime) = self.popup_runtime() else {
                    self.close_popup_pane();
                    return None;
                };
                if runtime.try_send_bytes(bytes).is_ok() {
                    self.remember_terminal_input(source_id, &target);
                    return Some(target);
                }
                return None;
            }
        }

        let input = self.prepare_terminal_key_forward(source_id, key)?;
        if !self.can_track_terminal_input(source_id, &input.target, key) {
            return None;
        }
        let sent = self
            .lookup_runtime_sender(input.ws_idx, input.pane_id)
            .is_some_and(|runtime| runtime.try_send_bytes(input.bytes).is_ok());
        if sent {
            self.remember_terminal_input(source_id, &input.target);
            Some(input.target)
        } else {
            None
        }
    }

    fn prepare_terminal_key_forward(
        &mut self,
        source_id: InputSourceId,
        key: TerminalKey,
    ) -> Option<PreparedPaneInput> {
        let key_event = key.as_key_event();
        if self.try_copy_retained_selection(source_id, key) {
            return None;
        }

        self.state.clear_selection();
        self.selection_autoscroll_deadline = None;

        if let Some(action) = super::terminal_direct_non_indexed_navigation_action(&self.state, key)
        {
            if smart_pane_focus_action_direction(action).is_some()
                && self.focused_pane_foreground_matches_smart_nav_passthrough()
            {
                debug!(
                    code = ?key_event.code,
                    modifiers = ?key_event.modifiers,
                    kind = ?key_event.kind,
                    action = ?action,
                    "passing smart pane navigation key through to focused pane foreground process"
                );
            } else {
                debug!(
                    code = ?key_event.code,
                    modifiers = ?key_event.modifiers,
                    kind = ?key_event.kind,
                    action = ?action,
                    "intercepted terminal direct keybinding before forwarding to pane"
                );
                if action == super::navigate::NavigateAction::EditScrollback {
                    self.launch_focused_scrollback_editor();
                } else {
                    self.execute_tui_navigate_action(
                        action,
                        super::navigate::ActionContext::Direct,
                    );
                }
                return None;
            }
        }

        if let Some(binding) = super::navigate::command_for_key(
            &self.state,
            key,
            super::navigate::BindingDispatch::Direct,
        ) {
            debug!(
                code = ?key_event.code,
                modifiers = ?key_event.modifiers,
                kind = ?key_event.kind,
                command = %binding.label,
                "intercepted terminal direct custom command before forwarding to pane"
            );
            self.launch_custom_command(binding, super::navigate::ActionContext::Direct);
            return None;
        }

        if let Some(action) = super::terminal_direct_indexed_navigation_action(&self.state, key) {
            debug!(
                code = ?key_event.code,
                modifiers = ?key_event.modifiers,
                kind = ?key_event.kind,
                action = ?action,
                "intercepted terminal direct indexed keybinding before forwarding to pane"
            );
            self.execute_tui_navigate_action(action, super::navigate::ActionContext::Direct);
            return None;
        }

        if self.state.is_prefix_key(key) {
            self.state.mode = Mode::Prefix;
            return None;
        }

        if is_modifier_only_key(&key_event.code) {
            debug!(
                code = ?key_event.code,
                modifiers = ?key_event.modifiers,
                kind = ?key_event.kind,
                "dropping modifier-only terminal key event instead of forwarding it to pane"
            );
            return None;
        }

        let ws_idx = self.state.active?;
        let ws = self.state.workspaces.get(ws_idx)?;
        let pane_id = ws.focused_pane_id()?;
        let terminal_id = ws.terminal_id(pane_id)?.clone();
        let rt =
            self.state
                .runtime_for_pane_in_workspace(&self.terminal_runtimes, ws_idx, pane_id)?;

        // Intercept plain PageUp/PageDown presses for pane scrollback only
        // when the focused pane looks like a shell transcript. Normal-screen
        // pagers such as `less -X` keep the primary screen but enter
        // application cursor mode while they own special keys.
        // Modified page keys are pane shortcuts, and release events should not
        // produce a second host-scroll action.
        // Only intercept when we know the pane state; if input_state is unknown,
        // fail-open and forward the key to the pane.
        if matches!(key_event.code, KeyCode::PageUp | KeyCode::PageDown)
            && key_event.modifiers.is_empty()
        {
            if let Some(input_state) = rt.input_state() {
                if input_state.plain_page_keys_use_host_scrollback() {
                    if key_event.kind == crossterm::event::KeyEventKind::Release {
                        return None;
                    }
                    if matches!(
                        key_event.kind,
                        crossterm::event::KeyEventKind::Press
                            | crossterm::event::KeyEventKind::Repeat
                    ) {
                        let lines = self
                            .state
                            .pane_info_by_id(pane_id)
                            .map(|info| info.inner_rect.height as usize)
                            .unwrap_or(10)
                            .max(1);
                        if key_event.code == KeyCode::PageUp {
                            self.state
                                .scroll_pane_up(&self.terminal_runtimes, pane_id, lines);
                        } else {
                            self.state
                                .scroll_pane_down(&self.terminal_runtimes, pane_id, lines);
                        }
                        debug!(
                            code = ?key_event.code,
                            lines,
                            "intercepted page key for pane scrollback"
                        );
                        return None;
                    }
                }
            }
        }

        rt.scroll_reset();
        let protocol = rt.keyboard_protocol();
        let bytes = rt.encode_terminal_key(key);

        if matches!(key_event.code, KeyCode::Esc)
            || key_event
                .modifiers
                .contains(crossterm::event::KeyModifiers::ALT)
        {
            debug!(
                code = ?key_event.code,
                modifiers = ?key_event.modifiers,
                kind = ?key_event.kind,
                protocol = ?protocol,
                encoded = ?bytes,
                "forwarding potentially-ambiguous terminal key to pane"
            );
        }

        if bytes.is_empty() {
            if key.kind != crossterm::event::KeyEventKind::Release
                && !matches!(
                    key.code,
                    KeyCode::CapsLock
                        | KeyCode::ScrollLock
                        | KeyCode::NumLock
                        | KeyCode::PrintScreen
                        | KeyCode::Pause
                        | KeyCode::Menu
                        | KeyCode::KeypadBegin
                        | KeyCode::Media(_)
                        | KeyCode::Modifier(_)
                )
            {
                warn!(code = ?key_event.code, mods = ?key_event.modifiers, state = ?key_event.state, "key produced empty encoding");
            }
            return None;
        }

        Some(PreparedPaneInput {
            ws_idx,
            pane_id,
            target: TerminalInputTarget { terminal_id },
            bytes: Bytes::from(bytes),
        })
    }

    fn prepare_popup_key_forward(&mut self, key: TerminalKey) -> PreparedPopupInput {
        if self.state.popup_pane.is_none() {
            return PreparedPopupInput::NotOpen;
        }
        let Some(terminal_id) = self
            .state
            .popup_pane
            .as_ref()
            .map(|popup| popup.terminal_id.clone())
        else {
            return PreparedPopupInput::NotOpen;
        };
        let Some(rt) = self.terminal_runtimes.get(&terminal_id) else {
            self.close_popup_pane();
            return PreparedPopupInput::Consumed;
        };
        rt.scroll_reset();
        let bytes = rt.encode_terminal_key(key);
        self.state.mode = Mode::Terminal;
        if bytes.is_empty() {
            PreparedPopupInput::Consumed
        } else {
            PreparedPopupInput::Bytes {
                target: TerminalInputTarget { terminal_id },
                bytes: Bytes::from(bytes),
            }
        }
    }

    pub(crate) fn host_keyboard_report_all_requested(&self) -> bool {
        let runtime = if self.state.popup_pane.is_some() {
            self.popup_runtime()
        } else if self.state.mode == Mode::Terminal {
            self.state.active.and_then(|ws_idx| {
                self.state
                    .focused_runtime_in_workspace(&self.terminal_runtimes, ws_idx)
            })
        } else {
            None
        };

        runtime.is_some_and(|runtime| runtime.keyboard_protocol().reports_all_keys())
    }

    fn terminal_input_runtime(
        &self,
        target: &TerminalInputTarget,
    ) -> Option<&crate::terminal::TerminalRuntime> {
        if let Some(runtime) = self.terminal_runtimes.get(&target.terminal_id) {
            return Some(runtime);
        }
        #[cfg(test)]
        for (ws_idx, workspace) in self.state.workspaces.iter().enumerate() {
            for tab in &workspace.tabs {
                for (&pane_id, pane) in &tab.panes {
                    if pane.attached_terminal_id == target.terminal_id {
                        return self.state.runtime_for_pane_in_workspace(
                            &self.terminal_runtimes,
                            ws_idx,
                            pane_id,
                        );
                    }
                }
            }
        }
        None
    }

    pub(crate) fn forward_terminal_key_to_target_headless(
        &self,
        target: &TerminalInputTarget,
        key: TerminalKey,
    ) -> bool {
        let Some(runtime) = self.terminal_input_runtime(target) else {
            return false;
        };
        let bytes = runtime.encode_terminal_key(key);
        bytes.is_empty() || runtime.try_send_bytes(Bytes::from(bytes)).is_ok()
    }

    pub(crate) fn admit_terminal_source_key(
        &mut self,
        source: InputSourceId,
        key: TerminalKey,
    ) -> bool {
        let new_key = key.kind != crossterm::event::KeyEventKind::Release
            && !key.is_text_commit
            && !self.pressed_terminal_keys.contains_key(&(source, key.code))
            && !self.suppressed_repeat_keys.contains(&(source, key.code));
        let keys = self
            .pressed_terminal_keys
            .keys()
            .filter(|(id, _)| *id == source)
            .count()
            + self
                .suppressed_repeat_keys
                .iter()
                .filter(|id| id.0 == source && !self.pressed_terminal_keys.contains_key(*id))
                .count();
        if new_key && keys >= crate::app::MAX_SOURCE_TERMINAL_INPUT {
            self.terminal_input_obligations
                .entry(source)
                .or_default()
                .failed = true;
            warn!(
                source,
                "terminal source key limit exceeded; source requires reconnect"
            );
            return false;
        }
        !self
            .terminal_input_obligations
            .get(&source)
            .is_some_and(|input| input.failed)
    }

    fn can_track_terminal_input(
        &mut self,
        source: InputSourceId,
        target: &TerminalInputTarget,
        key: TerminalKey,
    ) -> bool {
        if !self.admit_terminal_source_key(source, key) {
            return false;
        }
        let input = self.terminal_input_obligations.entry(source).or_default();
        if !input.touched.contains(&target.terminal_id)
            && input.touched.len() >= crate::app::MAX_SOURCE_TERMINAL_INPUT
        {
            input.failed = true;
            warn!(
                source,
                "terminal input ownership limit exceeded; source requires reconnect"
            );
        }
        !input.failed
    }

    fn remember_terminal_input(&mut self, source: InputSourceId, target: &TerminalInputTarget) {
        let input = self.terminal_input_obligations.entry(source).or_default();
        if !input.touched.contains(&target.terminal_id)
            && input.touched.len() >= crate::app::MAX_SOURCE_TERMINAL_INPUT
        {
            input.failed = true;
            warn!(
                source,
                "terminal input tracking overflow; source requires reconnect"
            );
        } else {
            input.touched.insert(target.terminal_id.clone());
        }
    }

    pub(crate) fn forward_owned_terminal_key_headless(
        &mut self,
        source: InputSourceId,
        target: &TerminalInputTarget,
        key: TerminalKey,
    ) -> bool {
        if !self.can_track_terminal_input(source, target, key) {
            return false;
        }
        if self.forward_terminal_key_to_target_headless(target, key) {
            // Accepted keyups leave held ownership, but not this FIFO obligation.
            self.remember_terminal_input(source, target);
            true
        } else {
            false
        }
    }

    pub(crate) async fn forward_terminal_key_to_target(
        &self,
        target: &TerminalInputTarget,
        key: TerminalKey,
    ) -> bool {
        let Some(runtime) = self.terminal_input_runtime(target) else {
            return false;
        };
        let bytes = runtime.encode_terminal_key(key);
        bytes.is_empty() || runtime.send_bytes(Bytes::from(bytes)).await.is_ok()
    }

    fn pressed_keys_for_source(
        &self,
        source_id: crate::app::InputSourceId,
    ) -> Vec<((InputSourceId, KeyCode), crate::app::PressedTerminalKey)> {
        self.pressed_terminal_keys
            .iter()
            .filter(|((id, _), _)| *id == source_id)
            .map(|(id, pressed)| (*id, pressed.clone()))
            .collect()
    }

    pub(crate) fn release_input_source_headless(&mut self, source_id: crate::app::InputSourceId) {
        self.cancel_managed_input_source(source_id);
        self.pending_url_click_sources.remove(&source_id);
        for (id, pressed) in self.pressed_keys_for_source(source_id) {
            let release = pressed
                .key
                .with_kind(crossterm::event::KeyEventKind::Release);
            if self.forward_owned_terminal_key_headless(source_id, &pressed.target, release) {
                self.pressed_terminal_keys.remove(&id);
            }
        }
        self.suppressed_repeat_keys
            .retain(|(id, _)| *id != source_id);
    }

    #[cfg(unix)]
    pub(crate) fn begin_checked_input_release(
        &mut self,
        source_id: crate::app::InputSourceId,
        deadline: std::time::Instant,
    ) -> crate::server::headless::CheckedInputRelease {
        self.begin_checked_input_release_with(source_id, deadline, |runtime, bytes, deadline| {
            runtime.try_send_tracked_bytes(bytes, deadline)
        })
    }

    #[cfg(unix)]
    fn begin_checked_input_release_with(
        &mut self,
        source_id: InputSourceId,
        deadline: std::time::Instant,
        mut send: impl FnMut(
            &crate::terminal::TerminalRuntime,
            Bytes,
            std::time::Instant,
        ) -> Result<
            std::sync::mpsc::Receiver<std::io::Result<()>>,
            tokio::sync::mpsc::error::TrySendError<Bytes>,
        >,
    ) -> crate::server::headless::CheckedInputRelease {
        self.cancel_managed_input_source(source_id);
        self.pending_url_click_sources.remove(&source_id);
        let pressed: Vec<_> = self
            .pressed_keys_for_source(source_id)
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        self.pressed_terminal_keys
            .retain(|(id, _), _| *id != source_id);
        self.suppressed_repeat_keys
            .retain(|(id, _)| *id != source_id);
        let mut input = self
            .terminal_input_obligations
            .remove(&source_id)
            .unwrap_or_default();
        let mut batches: std::collections::HashMap<_, Vec<u8>> = input
            .touched
            .iter()
            .cloned()
            .map(|terminal| (terminal, Vec::new()))
            .collect();
        let mut failed = input.failed;
        for key in &pressed {
            if !input.touched.contains(&key.target.terminal_id)
                && input.touched.len() >= crate::app::MAX_SOURCE_TERMINAL_INPUT
            {
                failed = true;
                continue;
            }
            input.touched.insert(key.target.terminal_id.clone());
            let Some(runtime) = self.terminal_input_runtime(&key.target) else {
                failed = true;
                continue;
            };
            let release = key.key.with_kind(crossterm::event::KeyEventKind::Release);
            let bytes = runtime.encode_terminal_key(release);
            batches
                .entry(key.target.terminal_id.clone())
                .or_insert_with(Vec::new)
                .extend_from_slice(&bytes);
        }
        let mut receipts = Vec::new();
        for (terminal_id, bytes) in batches {
            let target = TerminalInputTarget { terminal_id };
            let Some(runtime) = self.terminal_input_runtime(&target) else {
                failed = true;
                continue;
            };
            // Empty batches are FIFO barriers, not immediate local success. They
            // cover accepted ordinary keyups even when no key remains held.
            match send(runtime, Bytes::from(bytes), deadline) {
                Ok(receipt) => receipts.push(receipt),
                // Full means not accepted. Fail closed, never replay a partial batch.
                Err(_) => failed = true,
            }
        }
        crate::server::headless::CheckedInputRelease {
            pressed,
            touched: input.touched,
            receipts,
            deadline,
            failed,
        }
    }

    pub(crate) async fn release_input_source(&mut self, source_id: crate::app::InputSourceId) {
        self.cancel_managed_input_source(source_id);
        self.pending_url_click_sources.remove(&source_id);
        for (id, pressed) in self.pressed_keys_for_source(source_id) {
            let release = pressed
                .key
                .with_kind(crossterm::event::KeyEventKind::Release);
            if !self.can_track_terminal_input(source_id, &pressed.target, release) {
                continue;
            }
            if self
                .forward_terminal_key_to_target(&pressed.target, release)
                .await
            {
                self.remember_terminal_input(source_id, &pressed.target);
                self.pressed_terminal_keys.remove(&id);
            }
        }
        self.suppressed_repeat_keys
            .retain(|(id, _)| *id != source_id);
    }

    pub(crate) fn suspend_inspector_terminal_keys_headless(&mut self) {
        let pressed: Vec<_> = self
            .pressed_terminal_keys
            .iter()
            .map(|(id, key)| (*id, key.clone()))
            .collect();
        for (id, pressed) in pressed {
            self.suppressed_repeat_keys.insert(id);
            let release = pressed
                .key
                .with_kind(crossterm::event::KeyEventKind::Release);
            if self.forward_owned_terminal_key_headless(id.0, &pressed.target, release) {
                self.pressed_terminal_keys.remove(&id);
            }
        }
    }

    pub(crate) async fn suspend_inspector_terminal_keys(&mut self) {
        let pressed: Vec<_> = self
            .pressed_terminal_keys
            .iter()
            .map(|(id, key)| (*id, key.clone()))
            .collect();
        for (id, pressed) in pressed {
            self.suppressed_repeat_keys.insert(id);
            let release = pressed
                .key
                .with_kind(crossterm::event::KeyEventKind::Release);
            if !self.can_track_terminal_input(id.0, &pressed.target, release) {
                continue;
            }
            if self
                .forward_terminal_key_to_target(&pressed.target, release)
                .await
            {
                self.remember_terminal_input(id.0, &pressed.target);
                self.pressed_terminal_keys.remove(&id);
            }
        }
    }

    pub(super) async fn handle_terminal_key(
        &mut self,
        key: TerminalKey,
    ) -> Option<TerminalInputTarget> {
        match self.prepare_popup_key_forward(key) {
            PreparedPopupInput::NotOpen => {}
            PreparedPopupInput::Consumed => return None,
            PreparedPopupInput::Bytes { target, bytes } => {
                let Some(runtime) = self.popup_runtime() else {
                    self.close_popup_pane();
                    return None;
                };
                return runtime.send_bytes(bytes).await.is_ok().then_some(target);
            }
        }

        let input = self.prepare_terminal_key_forward(crate::app::LOCAL_INPUT_SOURCE, key)?;
        let sent = if let Some(runtime) = self.lookup_runtime_sender(input.ws_idx, input.pane_id) {
            runtime.send_bytes(input.bytes).await.is_ok()
        } else {
            false
        };
        sent.then_some(input.target)
    }

    fn focused_pane_foreground_matches_smart_nav_passthrough(&self) -> bool {
        let Some(ws_idx) = self.state.active else {
            return false;
        };
        let Some(pane_id) = self
            .state
            .workspaces
            .get(ws_idx)
            .and_then(|workspace| workspace.focused_pane_id())
        else {
            return false;
        };
        let Some(runtime) = self.lookup_runtime_sender(ws_idx, pane_id) else {
            return false;
        };
        let Some(shell_pid) = runtime.child_pid() else {
            return false;
        };
        let Some(job) = crate::detect::foreground_job(shell_pid) else {
            return false;
        };
        foreground_processes_match_smart_nav_passthrough(&job.processes)
    }
}

fn smart_pane_focus_action_direction(
    action: super::navigate::NavigateAction,
) -> Option<crate::layout::NavDirection> {
    match action {
        super::navigate::NavigateAction::FocusPaneLeft => Some(crate::layout::NavDirection::Left),
        super::navigate::NavigateAction::FocusPaneDown => Some(crate::layout::NavDirection::Down),
        super::navigate::NavigateAction::FocusPaneUp => Some(crate::layout::NavDirection::Up),
        super::navigate::NavigateAction::FocusPaneRight => Some(crate::layout::NavDirection::Right),
        _ => None,
    }
}

fn foreground_processes_match_smart_nav_passthrough(
    processes: &[crate::platform::ForegroundProcess],
) -> bool {
    let pattern = std::env::var("KITSUNE_NAV_PASSTHROUGH")
        .unwrap_or_else(|_| DEFAULT_SMART_NAV_PASSTHROUGH_REGEX.to_string());
    let Ok(regex) = Regex::new(&pattern) else {
        warn!(
            pattern,
            "invalid KITSUNE_NAV_PASSTHROUGH regex; smart pane navigation passthrough disabled"
        );
        return false;
    };
    processes.iter().any(|process| {
        [Some(process.name.as_str()), process.argv0.as_deref()]
            .into_iter()
            .flatten()
            .any(|name| regex.is_match(name))
    })
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
    use ratatui::layout::Rect;

    use super::super::{app_for_mouse_test, mouse, numbered_lines_bytes};
    #[cfg(unix)]
    use super::super::{unique_temp_path, wait_for_file};
    use super::*;
    use crate::{config::Config, events::AppEvent, workspace::Workspace};

    #[cfg(unix)]
    fn ownership_app(
        capacity: usize,
    ) -> (App, tokio::sync::mpsc::Receiver<Bytes>, TerminalInputTarget) {
        let mut app = crate::app::test_support::app_from_state(crate::app::AppState::test_new());
        let mut workspace = Workspace::test_new("ownership");
        let pane = workspace.tabs[0].root_pane;
        let target = TerminalInputTarget {
            terminal_id: workspace.terminal_id(pane).unwrap().clone(),
        };
        let (runtime, input) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                80,
                24,
                0,
                b"\x1b[>15u",
                capacity,
            );
        workspace.insert_test_runtime(pane, runtime);
        app.state.workspaces = vec![workspace];
        app.state.active = Some(0);
        app.state.mode = Mode::Terminal;
        (app, input, target)
    }

    #[cfg(unix)]
    fn route_owned_key(app: &mut App, source: InputSourceId, kind: KeyEventKind) {
        app.route_client_events_from(
            source,
            vec![crate::raw_input::RawInputEvent::Key(
                TerminalKey::new(KeyCode::Char('a'), KeyModifiers::NONE).with_kind(kind),
            )],
            false,
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_shutdown_does_not_block_legacy_enter_in_another_pane_or_dialog() {
        for shutdown_path in ["detached", "popup", "worktree", "already_absent"] {
            let (mut app, mut old_input, target) = ownership_app(8);
            let pane = app.state.workspaces[0].tabs[0].root_pane;
            let runtime = app.state.workspaces[0].test_runtimes.remove(&pane).unwrap();
            runtime.test_process_pty_bytes(b"\x1b[<u");
            app.terminal_runtimes
                .insert(target.terminal_id.clone(), runtime);
            let mut framer = crate::raw_input::RawInputFramer::default();
            for source in [42, 43] {
                app.route_client_envelopes_from(source, framer.push_preserving(b"\r"), false);
                assert_eq!(old_input.try_recv().unwrap(), Bytes::from_static(b"\r"));
                assert!(app
                    .pressed_terminal_keys
                    .contains_key(&(source, KeyCode::Enter)));
            }

            let mut other = Workspace::test_new("other");
            let other_pane = other.tabs[0].root_pane;
            let other_target = TerminalInputTarget {
                terminal_id: other.terminal_id(other_pane).unwrap().clone(),
            };
            let (runtime, mut input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
            other.insert_test_runtime(other_pane, runtime);
            app.state.workspaces.push(other);
            app.state.active = Some(1);
            route_owned_key(&mut app, 44, KeyEventKind::Press);
            assert_eq!(input.try_recv().unwrap(), Bytes::from_static(b"a"));

            match shutdown_path {
                "popup" => {
                    app.state.popup_pane = Some(crate::app::state::PopupPaneState {
                        pane_id: pane,
                        terminal_id: target.terminal_id.clone(),
                        width: None,
                        height: None,
                    });
                    assert!(app.close_popup_pane());
                }
                "worktree" => app.shutdown_workspace_terminal_runtimes_for_worktree_remove(0),
                _ => {
                    if shutdown_path == "already_absent" {
                        app.terminal_runtimes.remove(&target.terminal_id);
                    }
                    app.state
                        .terminal_runtime_shutdowns
                        .push(target.terminal_id.clone());
                    app.shutdown_detached_terminal_runtimes();
                }
            }
            assert!(app.terminal_runtimes.get(&target.terminal_id).is_none());

            // Neither late repeats nor keyups may be retargeted to the surviving pane.
            for (source, kind) in [(42, KeyEventKind::Repeat), (43, KeyEventKind::Release)] {
                app.route_client_events_from(
                    source,
                    vec![crate::raw_input::RawInputEvent::Key(
                        TerminalKey::new(KeyCode::Enter, KeyModifiers::NONE).with_kind(kind),
                    )],
                    false,
                );
                assert!(input.try_recv().is_err());
            }
            app.route_client_envelopes_from(42, framer.push_preserving(b"\r"), false);
            assert_eq!(
                input.try_recv().expect(shutdown_path),
                Bytes::from_static(b"\r"),
                "a destroyed owner must not block a fresh Enter"
            );
            assert_eq!(
                app.pressed_terminal_keys[&(42, KeyCode::Enter)].target,
                other_target
            );
            assert_eq!(
                app.pressed_terminal_keys[&(44, KeyCode::Char('a'))].target,
                other_target
            );

            app.state.selected = 1;
            app.state.mode = Mode::RenameWorkspace;
            app.state.name_input = "renamed".into();
            app.route_client_envelopes_from(43, framer.push_preserving(b"\r"), false);
            assert_eq!(
                app.state.workspaces[1].custom_name.as_deref(),
                Some("renamed")
            );
            assert!(!app
                .pressed_terminal_keys
                .contains_key(&(43, KeyCode::Enter)));
            assert!(
                input.try_recv().is_err(),
                "dialog Enter must remain private"
            );

            // Explicit destruction retires this ID without claiming FIFO delivery.
            assert!(!app.terminal_input_obligations[&43]
                .touched
                .contains(&target.terminal_id));
            let now = std::time::Instant::now();
            let mut release = app.begin_checked_input_release_with(
                43,
                now + std::time::Duration::from_secs(2),
                |_, _, _| panic!("destroyed terminal must not fabricate a delivery receipt"),
            );
            assert!(release.pressed.is_empty());
            assert!(release.touched.is_empty());
            assert!(release.receipts.is_empty());
            assert!(!release.failed);
            assert_eq!(release.poll(now), Some(true));
        }
    }

    #[tokio::test]
    async fn standalone_terminal_shutdown_suppresses_repeat_but_accepts_fresh_enter() {
        let mut app = crate::app::test_support::app_from_state(crate::app::AppState::test_new());
        let workspace = Workspace::test_new("old");
        let terminal_id = workspace
            .terminal_id(workspace.tabs[0].root_pane)
            .unwrap()
            .clone();
        let (runtime, mut old_input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.terminal_runtimes.insert(terminal_id.clone(), runtime);
        app.state.workspaces = vec![workspace];
        app.state.active = Some(0);
        app.state.mode = Mode::Terminal;
        let enter = TerminalKey::new(KeyCode::Enter, KeyModifiers::NONE);
        app.handle_raw_input_event(crate::raw_input::RawInputEvent::Key(enter))
            .await;
        assert_eq!(old_input.try_recv().unwrap(), Bytes::from_static(b"\r"));

        let other = Workspace::test_new("other");
        let other_terminal = other.terminal_id(other.tabs[0].root_pane).unwrap().clone();
        let (runtime, mut input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        app.terminal_runtimes
            .insert(other_terminal.clone(), runtime);
        app.state.workspaces.push(other);
        app.state.active = Some(1);
        app.state.terminal_runtime_shutdowns.push(terminal_id);
        app.shutdown_detached_terminal_runtimes();

        app.handle_raw_input_event(crate::raw_input::RawInputEvent::Key(
            enter.with_kind(KeyEventKind::Repeat),
        ))
        .await;
        assert!(input.try_recv().is_err());
        app.handle_raw_input_event(crate::raw_input::RawInputEvent::Key(enter))
            .await;
        assert_eq!(input.try_recv().unwrap(), Bytes::from_static(b"\r"));
        assert_eq!(
            app.pressed_terminal_keys[&(crate::app::LOCAL_INPUT_SOURCE, KeyCode::Enter)]
                .target
                .terminal_id,
            other_terminal
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_shutdown_retires_three_of_five_targets_but_waits_for_both_survivors() {
        let mut app = crate::app::test_support::app_from_state(crate::app::AppState::test_new());
        let source = 42;
        let mut targets = Vec::new();
        let mut inputs = Vec::new();
        for index in 0..5 {
            let workspace = Workspace::test_new(&format!("target-{index}"));
            let target = TerminalInputTarget {
                terminal_id: workspace
                    .terminal_id(workspace.tabs[0].root_pane)
                    .unwrap()
                    .clone(),
            };
            let (runtime, input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
            app.terminal_runtimes
                .insert(target.terminal_id.clone(), runtime);
            app.remember_terminal_input(source, &target);
            app.state.workspaces.push(workspace);
            targets.push(target);
            inputs.push(input);
        }
        app.state.active = Some(0);
        app.state.ensure_test_terminals();
        app.state.assert_invariants_for_test();
        for target in &targets[..3] {
            app.shutdown_terminal_runtime(&target.terminal_id);
        }
        let surviving: std::collections::HashSet<_> = targets[3..]
            .iter()
            .map(|target| target.terminal_id.clone())
            .collect();
        assert_eq!(app.terminal_input_obligations[&source].touched, surviving);
        let now = std::time::Instant::now();
        let mut writers = Vec::new();
        let mut release = app.begin_checked_input_release_with(
            source,
            now + std::time::Duration::from_secs(2),
            |_, bytes, _| {
                assert!(bytes.is_empty(), "only surviving FIFO barriers remain");
                let (written, receipt) = std::sync::mpsc::channel();
                writers.push(written);
                Ok(receipt)
            },
        );
        assert_eq!(release.touched, surviving);
        assert_eq!(writers.len(), 2);
        assert!(!release.failed);
        assert_eq!(release.poll(now), None);
        writers[0].send(Ok(())).unwrap();
        assert_eq!(release.poll(now), None);
        writers[1].send(Ok(())).unwrap();
        assert_eq!(release.poll(now), Some(true));
        app.state.assert_invariants_for_test();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_shutdown_retires_destroyed_id_for_every_source_without_clearing_failure() {
        let state = crate::app::AppState::test_with_adversarial_identity_state();
        state.assert_invariants_for_test();
        let mut ids: Vec<_> = state.terminals.keys().cloned().collect();
        ids.sort_by_key(ToString::to_string);
        assert!(ids.len() >= 2);
        let destroyed = TerminalInputTarget {
            terminal_id: ids[0].clone(),
        };
        let live = TerminalInputTarget {
            terminal_id: ids[1].clone(),
        };
        let mut app = crate::app::test_support::app_from_state(state);
        for source in [42, 43, 44] {
            app.remember_terminal_input(source, &destroyed);
            if source != 44 {
                app.remember_terminal_input(source, &live);
            }
            app.terminal_input_obligations
                .get_mut(&source)
                .unwrap()
                .failed = source != 42;
        }
        app.shutdown_terminal_runtime(&destroyed.terminal_id);
        for source in [42, 43, 44] {
            let input = &app.terminal_input_obligations[&source];
            assert!(!input.touched.contains(&destroyed.terminal_id));
            assert_eq!(input.touched.contains(&live.terminal_id), source != 44);
            assert_eq!(input.touched.len(), usize::from(source != 44));
            assert_eq!(input.failed, source != 42);
        }
        assert!(
            app.admit_terminal_source_key(42, TerminalKey::new(KeyCode::Enter, KeyModifiers::NONE))
        );
        assert!(!app
            .admit_terminal_source_key(43, TerminalKey::new(KeyCode::Enter, KeyModifiers::NONE)));
        let now = std::time::Instant::now();
        let mut release = app.begin_checked_input_release_with(
            44,
            now + std::time::Duration::from_secs(2),
            |_, _, _| panic!("retired terminal must not fabricate a receipt"),
        );
        assert!(release.touched.is_empty());
        assert!(release.failed);
        assert_eq!(release.poll(now), Some(false));
        app.state.assert_invariants_for_test();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_runtime_without_authoritative_shutdown_still_fails_checked_release() {
        let (mut app, input, target) = ownership_app(8);
        let pane = app.state.workspaces[0].tabs[0].root_pane;
        let runtime = app.state.workspaces[0].test_runtimes.remove(&pane).unwrap();
        app.terminal_runtimes
            .insert(target.terminal_id.clone(), runtime);
        app.remember_terminal_input(42, &target);
        app.terminal_runtimes.remove(&target.terminal_id);
        assert!(app.terminal_input_obligations[&42]
            .touched
            .contains(&target.terminal_id));
        let now = std::time::Instant::now();
        let mut release = app.begin_checked_input_release_with(
            42,
            now + std::time::Duration::from_secs(2),
            |_, _, _| panic!("missing runtime cannot provide a receipt"),
        );
        assert!(release.touched.contains(&target.terminal_id));
        assert!(release.failed);
        assert_eq!(release.poll(now), Some(false));
        drop(input);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_shutdown_does_not_ack_or_rewrite_an_in_flight_checked_release() {
        for outcome in [
            "written",
            "error",
            "disconnected",
            "timeout",
            "sticky_failure",
        ] {
            let (mut app, mut input, target) = ownership_app(8);
            let pane = app.state.workspaces[0].tabs[0].root_pane;
            let runtime = app.state.workspaces[0].test_runtimes.remove(&pane).unwrap();
            app.terminal_runtimes
                .insert(target.terminal_id.clone(), runtime);
            route_owned_key(&mut app, 42, KeyEventKind::Press);
            input.try_recv().unwrap();
            app.terminal_input_obligations.get_mut(&42).unwrap().failed =
                outcome == "sticky_failure";
            let now = std::time::Instant::now();
            let deadline = now + std::time::Duration::from_secs(2);
            let (written, receipt) = std::sync::mpsc::channel();
            let mut receipt = Some(receipt);
            let mut release = app.begin_checked_input_release_with(42, deadline, |_, bytes, _| {
                assert_eq!(bytes, Bytes::from_static(b"\x1b[97;1:3u"));
                Ok(receipt.take().unwrap())
            });
            assert!(!app.terminal_input_obligations.contains_key(&42));
            app.shutdown_terminal_runtime(&target.terminal_id);
            assert_eq!(release.pressed.len(), 1);
            assert_eq!(release.pressed[0].target, target);
            assert_eq!(release.touched.len(), 1);
            assert!(release.touched.contains(&target.terminal_id));
            assert_eq!(release.receipts.len(), 1);
            assert_eq!(release.failed, outcome == "sticky_failure");
            assert_eq!(release.poll(now), None, "{outcome}: shutdown is not an ACK");
            match outcome {
                "written" | "sticky_failure" => written.send(Ok(())).unwrap(),
                "error" => written
                    .send(Err(std::io::Error::other("write failed")))
                    .unwrap(),
                "disconnected" => drop(written),
                "timeout" => {
                    assert_eq!(release.poll(deadline), Some(false));
                    continue;
                }
                _ => unreachable!(),
            }
            assert_eq!(release.poll(now), Some(outcome == "written"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_previous_owner_still_blocks_new_press_until_release_is_accepted() {
        let (mut app, mut old_input, target) = ownership_app(1);
        route_owned_key(&mut app, 42, KeyEventKind::Press);
        let mut other = Workspace::test_new("other");
        let pane = other.tabs[0].root_pane;
        let (runtime, mut input) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
        other.insert_test_runtime(pane, runtime);
        app.state.workspaces.push(other);
        app.state.active = Some(1);

        route_owned_key(&mut app, 42, KeyEventKind::Press);
        assert_eq!(
            app.pressed_terminal_keys[&(42, KeyCode::Char('a'))].target,
            target
        );
        assert!(input.try_recv().is_err());
        assert_eq!(
            old_input.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[97;1:1u")
        );

        route_owned_key(&mut app, 42, KeyEventKind::Press);
        assert_eq!(
            old_input.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[97;1:3u")
        );
        assert_eq!(input.try_recv().unwrap(), Bytes::from_static(b"a"));
        assert_ne!(
            app.pressed_terminal_keys[&(42, KeyCode::Char('a'))].target,
            target
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_repeat_and_keyup_preserve_press_until_checked_release_fails_explicitly() {
        let (mut app, mut input, target) = ownership_app(1);
        let source = 42;
        route_owned_key(&mut app, source, KeyEventKind::Press);
        route_owned_key(&mut app, source, KeyEventKind::Repeat);
        assert_eq!(
            app.pressed_terminal_keys[&(source, KeyCode::Char('a'))].target,
            target
        );
        route_owned_key(&mut app, source, KeyEventKind::Release);
        assert_eq!(
            app.pressed_terminal_keys.len(),
            1,
            "Full keyup must not erase ownership"
        );
        let now = std::time::Instant::now();
        let mut batches = Vec::new();
        let mut release = app.begin_checked_input_release_with(
            source,
            now + std::time::Duration::from_secs(2),
            |_, bytes, _| {
                batches.push(bytes.clone());
                Err(tokio::sync::mpsc::error::TrySendError::Full(bytes))
            },
        );
        assert_eq!(batches, vec![Bytes::from_static(b"\x1b[97;1:3u")]);
        assert_eq!(release.pressed.len(), 1);
        assert_eq!(release.touched.len(), 1);
        assert_eq!(
            release.poll(now),
            Some(false),
            "zero accepted receipts must not ACK"
        );
        assert!(
            app.pressed_terminal_keys.is_empty(),
            "ownership transferred to explicit obligation"
        );
        assert!(!app.terminal_input_obligations.contains_key(&source));
        input.try_recv().unwrap();
        assert!(
            input.try_recv().is_err(),
            "rejected keyups were never accepted"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn accepted_stalled_keyup_keeps_original_terminal_barrier_without_synthetic_replay() {
        let (mut app, mut input, target) = ownership_app(2);
        let source = 42;
        route_owned_key(&mut app, source, KeyEventKind::Press);
        app.state.workspaces.push(Workspace::test_new("other"));
        app.state.active = Some(1);
        route_owned_key(&mut app, source, KeyEventKind::Release);
        assert!(app.pressed_terminal_keys.is_empty());
        assert!(app.terminal_input_obligations[&source]
            .touched
            .contains(&target.terminal_id));
        let (written, receipt) = std::sync::mpsc::channel();
        let mut receipt = Some(receipt);
        let now = std::time::Instant::now();
        let mut batches = Vec::new();
        let mut release = app.begin_checked_input_release_with(
            source,
            now + std::time::Duration::from_secs(2),
            |_, bytes, _| {
                batches.push(bytes);
                Ok(receipt.take().unwrap())
            },
        );
        assert_eq!(
            batches,
            vec![Bytes::new()],
            "accepted keyup needs only FIFO barrier, never replay"
        );
        assert!(release.pressed.is_empty());
        assert_eq!(release.touched.len(), 1);
        assert_eq!(
            release.poll(now),
            None,
            "empty barrier cannot mean local completion"
        );
        assert_eq!(
            input.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[97;1:1u")
        );
        assert_eq!(
            input.try_recv().unwrap(),
            Bytes::from_static(b"\x1b[97;1:3u")
        );
        assert!(input.try_recv().is_err());
        written.send(Ok(())).unwrap();
        assert_eq!(release.poll(now), Some(true));
        assert!(!app.terminal_input_obligations.contains_key(&source));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_enter_setup_and_enhanced_press_paste_preserve_every_unreleased_owner() {
        for press in [b"\x1b[106u".as_slice(), b"\x1b[106;1:1u"] {
            for balanced_setup in [false, true] {
                let (mut app, mut input, target) = ownership_app(8);
                let source = 42;
                let mut framer = crate::raw_input::RawInputFramer::default();
                app.terminal_input_runtime(&target)
                    .unwrap()
                    .test_process_pty_bytes(b"\x1b[<u");
                assert!(!app
                    .terminal_input_runtime(&target)
                    .unwrap()
                    .keyboard_protocol()
                    .reports_event_types());
                app.route_client_envelopes_from(source, framer.push_preserving(b"\r"), false);
                assert_eq!(input.try_recv().unwrap(), Bytes::from_static(b"\r"));
                assert!(app
                    .pressed_terminal_keys
                    .contains_key(&(source, KeyCode::Enter)));
                if balanced_setup {
                    app.route_client_envelopes_from(
                        source,
                        framer.push_preserving(b"\x1b[13;1:3u"),
                        false,
                    );
                    assert!(app.pressed_terminal_keys.is_empty());
                    assert!(
                        input.try_recv().is_err(),
                        "legacy release must not inject bytes"
                    );
                    app.route_client_events_from(
                        source,
                        vec![crate::raw_input::RawInputEvent::Paste(
                            "fixture-enhanced\n".into(),
                        )],
                        false,
                    );
                    assert_eq!(
                        input.try_recv().unwrap(),
                        Bytes::from_static(b"fixture-enhanced\n")
                    );
                    assert!(
                        app.pressed_terminal_keys.is_empty(),
                        "paste newline must not own Enter"
                    );
                }
                app.terminal_input_runtime(&target)
                    .unwrap()
                    .test_process_pty_bytes(b"\x1b[>15u\x1b[?2004h");
                let envelopes = framer.push_preserving(press);
                assert!(
                    matches!(&envelopes[..], [crate::raw_input::RawInputEnvelope {
                    event: crate::raw_input::RawInputEvent::Key(key), ..
                }] if !key.is_text_commit && key.code == KeyCode::Char('j') && key.kind == KeyEventKind::Press)
                );
                app.route_client_envelopes_from(source, envelopes, false);
                app.route_client_events_from(
                    source,
                    vec![crate::raw_input::RawInputEvent::Paste(
                        "literal ctrl+/".into(),
                    )],
                    false,
                );
                assert_eq!(
                    input.try_recv().unwrap(),
                    Bytes::from_static(b"\x1b[106;1:1u")
                );
                assert_eq!(
                    input.try_recv().unwrap(),
                    Bytes::from_static(b"\x1b[200~literal ctrl+/\x1b[201~")
                );
                assert_eq!(
                    app.pressed_terminal_keys.len(),
                    if balanced_setup { 1 } else { 2 }
                );
                let now = std::time::Instant::now();
                let mut batches = Vec::new();
                let mut release = app.begin_checked_input_release_with(
                    source,
                    now + std::time::Duration::from_secs(2),
                    |_, bytes, _| {
                        batches.push(bytes);
                        let (tx, rx) = std::sync::mpsc::channel();
                        tx.send(Ok(())).unwrap();
                        Ok(rx)
                    },
                );
                assert_eq!(batches.len(), 1);
                assert_eq!(release.pressed.len(), if balanced_setup { 1 } else { 2 });
                let events = framer.push(&batches[0]);
                let mut keys = Vec::new();
                for event in events {
                    let crate::raw_input::RawInputEvent::Key(key) = event else {
                        panic!("non-key in release batch: {batches:02x?}");
                    };
                    assert_eq!(key.kind, KeyEventKind::Release);
                    keys.push(key.code);
                }
                assert_eq!(
                    keys.iter()
                        .filter(|code| **code == KeyCode::Char('j'))
                        .count(),
                    1
                );
                assert_eq!(
                    keys.iter().filter(|code| **code == KeyCode::Enter).count(),
                    usize::from(!balanced_setup)
                );
                assert_eq!(
                    keys.len(),
                    if balanced_setup { 1 } else { 2 },
                    "release batch: {batches:02x?}"
                );
                if balanced_setup {
                    assert_eq!(batches[0], Bytes::from_static(b"\x1b[106;1:3u"));
                }
                assert_eq!(release.poll(now), Some(true));
                assert!(app.pressed_terminal_keys.is_empty());
                assert!(
                    input.try_recv().is_err(),
                    "only the tracked batch may send release bytes"
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_keeps_rejected_releases_and_remembers_accepted_releases_for_fence() {
        for inspector in [false, true] {
            let (mut app, mut input, target) = ownership_app(1);
            let source = 42;
            route_owned_key(&mut app, source, KeyEventKind::Press);
            if inspector {
                app.suspend_inspector_terminal_keys_headless();
            } else {
                app.release_input_source_headless(source);
            }
            assert_eq!(
                app.pressed_terminal_keys.len(),
                1,
                "cleanup Full must retain key"
            );
            input.try_recv().unwrap();
            if inspector {
                app.suspend_inspector_terminal_keys_headless();
            } else {
                app.release_input_source_headless(source);
            }
            assert!(app.pressed_terminal_keys.is_empty());
            assert!(app.terminal_input_obligations[&source]
                .touched
                .contains(&target.terminal_id));
            assert_eq!(
                input.try_recv().unwrap(),
                Bytes::from_static(b"\x1b[97;1:3u")
            );
            if inspector {
                app.suspend_inspector_terminal_keys_headless();
            } else {
                app.release_input_source_headless(source);
            }
            assert!(
                input.try_recv().is_err(),
                "accepted cleanup keyup must not be duplicated"
            );
            let (written, receipt) = std::sync::mpsc::channel();
            let mut receipt = Some(receipt);
            let now = std::time::Instant::now();
            let mut release = app.begin_checked_input_release_with(
                source,
                now + std::time::Duration::from_secs(2),
                |_, bytes, _| {
                    assert!(bytes.is_empty());
                    Ok(receipt.take().unwrap())
                },
            );
            assert_eq!(release.poll(now), None);
            written.send(Ok(())).unwrap();
            assert_eq!(release.poll(now), Some(true));
            assert!(app
                .suppressed_repeat_keys
                .iter()
                .all(|(id, _)| *id != source));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn async_cleanup_helpers_also_retain_failed_keyups() {
        for inspector in [false, true] {
            let (mut app, mut input, target) = ownership_app(1);
            let source = 42;
            route_owned_key(&mut app, source, KeyEventKind::Press);
            input.close();
            if inspector {
                app.suspend_inspector_terminal_keys().await;
            } else {
                app.release_input_source(source).await;
            }
            assert_eq!(app.pressed_terminal_keys.len(), 1);
            assert_eq!(
                app.pressed_terminal_keys[&(source, KeyCode::Char('a'))].target,
                target
            );
            assert!(app.terminal_input_obligations[&source]
                .touched
                .contains(&target.terminal_id));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ownership_limits_are_bounded_and_overflow_cannot_be_acknowledged() {
        let (mut app, _input, target) = ownership_app(1);
        let source = 42;
        let key = TerminalKey::new(KeyCode::Char('z'), KeyModifiers::NONE);
        for code in (0..crate::app::MAX_SOURCE_TERMINAL_INPUT)
            .map(|i| KeyCode::Char(char::from_u32(0x1000 + i as u32).unwrap()))
        {
            app.pressed_terminal_keys.insert(
                (source, code),
                crate::app::PressedTerminalKey {
                    target: target.clone(),
                    key,
                },
            );
        }
        assert!(!app.can_track_terminal_input(source, &target, key));
        assert_eq!(
            app.pressed_terminal_keys.len(),
            crate::app::MAX_SOURCE_TERMINAL_INPUT
        );
        let now = std::time::Instant::now();
        let mut release = app.begin_checked_input_release_with(
            source,
            now + std::time::Duration::from_secs(2),
            |_, _, _| {
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(Ok(())).unwrap();
                Ok(rx)
            },
        );
        assert_eq!(
            release.poll(now),
            Some(false),
            "overflow is an explicit source failure"
        );

        let (mut app, _input, target) = ownership_app(1);
        for code in (0..crate::app::MAX_SOURCE_TERMINAL_INPUT)
            .map(|i| KeyCode::Char(char::from_u32(0x1000 + i as u32).unwrap()))
        {
            app.suppressed_repeat_keys.insert((source, code));
        }
        assert!(!app.admit_terminal_source_key(source, key));
        assert!(
            app.can_track_terminal_input(source + 1, &target, key),
            "limits are per source"
        );

        let (mut app, _input, target) = ownership_app(1);
        for _ in 0..crate::app::MAX_SOURCE_TERMINAL_INPUT {
            app.remember_terminal_input(
                source,
                &TerminalInputTarget {
                    terminal_id: crate::terminal::TerminalId::alloc(),
                },
            );
        }
        assert!(!app.can_track_terminal_input(source, &target, key));
        assert_eq!(
            app.terminal_input_obligations[&source].touched.len(),
            crate::app::MAX_SOURCE_TERMINAL_INPUT
        );
        assert!(app.terminal_input_obligations[&source].failed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_channel_release_keeps_snapshot_and_regular_focuslost_cannot_duplicate_keyups() {
        let mut app = app_for_mouse_test();
        let mut workspace = Workspace::test_new("release");
        let pane = workspace.tabs[0].root_pane;
        let target = TerminalInputTarget {
            terminal_id: workspace.terminal_id(pane).unwrap().clone(),
        };
        let (runtime, mut input) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                80,
                24,
                0,
                b"\x1b[>15u",
                1,
            );
        runtime
            .try_send_bytes(Bytes::from_static(b"queued"))
            .unwrap();
        workspace.insert_test_runtime(pane, runtime);
        app.state.workspaces = vec![workspace];
        let source = 42;
        let key = TerminalKey::new(KeyCode::Char('a'), KeyModifiers::NONE);
        app.pressed_terminal_keys.insert(
            (source, key.code),
            crate::app::PressedTerminalKey { target, key },
        );
        let now = std::time::Instant::now();
        let mut release =
            app.begin_checked_input_release(source, now + std::time::Duration::from_secs(2));
        assert_eq!(release.pressed.len(), 1);
        assert!(app.pressed_terminal_keys.is_empty());
        app.release_input_source_headless(source);
        // Channel-only runtimes cannot prove physical delivery, even if their
        // ordinary queue later drains. Physical Full is covered by actor tests.
        assert_eq!(release.poll(now), Some(false));
        assert_eq!(input.try_recv().unwrap(), Bytes::from_static(b"queued"));
        assert!(input.try_recv().is_err());
        assert_eq!(release.pressed.len(), 1);
    }

    #[tokio::test]
    async fn integration_inspector_prefix_and_custom_binding_keep_plain_a_and_modal_keys_private() {
        for binding in ["a", "t"] {
            let mut app = app_for_mouse_test();
            let mut ws = Workspace::test_new("test");
            let pane = ws.tabs[0].root_pane;
            let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(80, 24);
            ws.tabs[0].runtimes.insert(pane, runtime);
            app.state.workspaces = vec![ws];
            app.state.active = Some(0);
            app.state.keybinds.agent_selector = crate::config::ActionKeybinds::prefix(binding);
            app.handle_key(TerminalKey::new(KeyCode::Char('a'), KeyModifiers::NONE))
                .await;
            assert_eq!(rx.try_recv().unwrap().as_ref(), b"a");
            let pane_before = app.state.workspaces[0].focused_pane_id();
            use crate::api::schema::{ViewOpenParams, ViewOwnerParams, ViewReplaceParams};
            app.state
                .integration_views
                .reconfigure(vec!["generic".into()])
                .unwrap();
            let now = std::time::Instant::now();
            let opened = app
                .state
                .integration_views
                .open(
                    &ViewOpenParams {
                        source: "generic".into(),
                        version: 3,
                    },
                    now,
                )
                .unwrap();
            let owner = ViewOwnerParams {
                source: "generic".into(),
                lease: opened.lease,
                epoch: opened.epoch,
            };
            let frame: ViewReplaceParams = serde_json::from_value(serde_json::json!({
                "source":owner.source, "lease":owner.lease, "epoch":owner.epoch, "revision":1,
                "items":[{"id":"i", "label":"Owner", "detail":"private diagnostics", "information":{}}]
            })).unwrap();
            app.state.integration_views.replace(&frame, now).unwrap();
            app.state.mode = Mode::Prefix;
            app.handle_key(TerminalKey::new(
                KeyCode::Char(binding.chars().next().unwrap()),
                KeyModifiers::NONE,
            ))
            .await;
            assert_eq!(app.state.mode, Mode::IntegrationInspector);
            for code in [
                KeyCode::Tab,
                KeyCode::Char('d'),
                KeyCode::Enter,
                KeyCode::Char('/'),
                KeyCode::Char('d'),
                KeyCode::Esc,
            ] {
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 30)).unwrap();
                crate::ui::compute_view(&mut app.state, Rect::new(0, 0, 80, 30));
                terminal.draw(|f| crate::ui::render(&app.state, f)).unwrap();
                app.state.commit_integration_views_render();
                app.handle_key(TerminalKey::new(code, KeyModifiers::NONE))
                    .await;
                assert!(rx.try_recv().is_err());
            }
            assert!(app
                .state
                .integration_views
                .poll(&owner, now)
                .unwrap()
                .intents
                .is_empty());
            app.handle_key(TerminalKey::new(KeyCode::Char('x'), KeyModifiers::NONE))
                .await;
            app.handle_key(TerminalKey::new(KeyCode::Enter, KeyModifiers::NONE))
                .await;
            app.handle_paste("never provider input".into()).await;
            assert!(rx.try_recv().is_err());
            assert_eq!(app.state.workspaces[0].focused_pane_id(), pane_before);
            assert_eq!(
                app.state.navigator.scope,
                crate::app::state::NavigatorScope::Tree
            );
        }
    }

    fn foreground_process(name: &str, argv0: Option<&str>) -> crate::platform::ForegroundProcess {
        crate::platform::ForegroundProcess {
            pid: 42,
            name: name.to_string(),
            argv0: argv0.map(str::to_string),
            argv: None,
            cmdline: None,
        }
    }

    #[test]
    fn smart_nav_passthrough_matches_common_modal_terminal_apps() {
        assert!(foreground_processes_match_smart_nav_passthrough(&[
            foreground_process("vim", None),
        ]));
        assert!(foreground_processes_match_smart_nav_passthrough(&[
            foreground_process("node", Some("/opt/homebrew/bin/nvim")),
        ]));
        assert!(foreground_processes_match_smart_nav_passthrough(&[
            foreground_process("lazygit", None),
        ]));
        assert!(!foreground_processes_match_smart_nav_passthrough(&[
            foreground_process("bash", None),
        ]));
    }

    #[cfg(unix)]
    fn app_with_spawned_workspace() -> App {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.default_shell = "/bin/sh".into();
        let (workspace, terminal, runtime) = Workspace::new(
            std::env::current_dir().unwrap_or_else(|_| "/".into()),
            24,
            80,
            app.state.pane_scrollback_limit_bytes,
            app.state.host_terminal_theme,
            crate::pane::PaneShellConfig::new(&app.state.default_shell, app.state.shell_mode),
            app.event_tx.clone(),
            app.render_notify.clone(),
            app.render_dirty.clone(),
        )
        .expect("workspace should spawn");
        app.state.workspaces = vec![workspace];
        app.terminal_runtimes.insert(terminal.id.clone(), runtime);
        app.state.terminals.insert(terminal.id.clone(), terminal);
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app
    }

    #[cfg(unix)]
    fn shutdown_test_runtimes(app: &mut App) {
        for (_, runtime) in app.terminal_runtimes.drain() {
            runtime.shutdown();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prefix_new_tab_accepts_enter_in_name_dialog_and_new_shell() {
        struct Fixture {
            app: App,
            output: std::path::PathBuf,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                shutdown_test_runtimes(&mut self.app);
                if self.output.exists() {
                    std::fs::remove_file(&self.output).expect("remove owned Enter probe");
                }
            }
        }

        for lifecycle in ["live", "pane_exit", "popup_exit"] {
            for protocol in [b"\x1b[<u".as_slice(), b"\x1b[=3u", b"\x1b[=15u"] {
                for enter in [b"\r".as_slice(), b"\x1b[13u", b"\x1b[13;1:1u"] {
                    let (mut app, mut old_input, mut target) = ownership_app(16);
                    // Keep the surviving channel alive while input is owned by the
                    // terminal that exits. Exercise the real PaneDied event paths.
                    let _surviving_input;
                    let dead_pane = match lifecycle {
                        "pane_exit" => {
                            let pane = app.state.workspaces[0].tabs[0].root_pane;
                            let runtime =
                                app.state.workspaces[0].test_runtimes.remove(&pane).unwrap();
                            app.terminal_runtimes
                                .insert(target.terminal_id.clone(), runtime);
                            let tab = app.state.workspaces[0].test_add_tab(Some("survivor"));
                            let survivor = app.state.workspaces[0].tabs[tab].root_pane;
                            let (runtime, input) =
                                crate::terminal::TerminalRuntime::test_with_channel(80, 24);
                            app.state.workspaces[0].insert_test_runtime(survivor, runtime);
                            app.state.ensure_test_terminals();
                            _surviving_input = Some(input);
                            Some(pane)
                        }
                        "popup_exit" => {
                            let (runtime, input) =
                                crate::terminal::TerminalRuntime::test_with_channel(80, 24);
                            let (pane, terminal_id) = app.install_test_popup_runtime(runtime);
                            target = TerminalInputTarget { terminal_id };
                            _surviving_input = Some(old_input);
                            old_input = input;
                            Some(pane)
                        }
                        _ => {
                            _surviving_input = None;
                            None
                        }
                    };
                    let mut fixture = Fixture {
                        app,
                        output: unique_temp_path("prefix-new-tab-enter"),
                    };
                    let app = &mut fixture.app;
                    app.state.default_shell = "/bin/sh".into();
                    app.state.prefix_code = KeyCode::Char(' ');
                    app.state.prefix_mods = KeyModifiers::CONTROL;
                    app.terminal_input_runtime(&target)
                        .unwrap()
                        .test_process_pty_bytes(protocol);
                    let mut framer = crate::raw_input::RawInputFramer::default();
                    let source = 42;
                    app.route_client_envelopes_from(source, framer.push_preserving(enter), false);
                    assert!(!old_input.try_recv().unwrap().is_empty());
                    if let Some(pane_id) = dead_pane {
                        app.handle_internal_event(AppEvent::PaneDied { pane_id });
                    }

                    app.route_client_envelopes_from(source, framer.push_preserving(b"\0c"), false);
                    assert_eq!(app.state.mode, Mode::RenameTab);
                    assert_eq!(app.state.workspaces[0].tabs.len(), 1);
                    app.route_client_envelopes_from(source, framer.push_preserving(enter), false);
                    assert_eq!(
                        app.state.workspaces[0].tabs.len(),
                        2,
                        "{lifecycle}: Enter must submit the dialog"
                    );
                    assert_eq!(app.state.workspaces[0].active_tab, 1);
                    assert_eq!(app.state.mode, Mode::Terminal);
                    assert!(!app
                        .pressed_terminal_keys
                        .contains_key(&(source, KeyCode::Enter)));

                    let command = format!("printf accepted > '{}'", fixture.output.display());
                    app.route_client_envelopes_from(
                        source,
                        framer.push_preserving(command.as_bytes()),
                        false,
                    );
                    app.route_client_envelopes_from(source, framer.push_preserving(enter), false);
                    assert_eq!(wait_for_file(&fixture.output), "accepted");
                }
            }
        }
    }

    fn app_with_screen_bytes(bytes: &[u8]) -> (App, crate::layout::PaneInfo) {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.insert_test_runtime(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_screen_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                bytes,
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;
        (app, info)
    }

    fn double_click(app: &mut App, col: u16, row: u16) {
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    }

    fn modified_mouse(
        kind: MouseEventKind,
        col: u16,
        row: u16,
        modifiers: KeyModifiers,
    ) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind,
            column: col,
            row,
            modifiers,
        }
    }

    fn clipboard_write_content(app: &mut App) -> Vec<u8> {
        match app.event_rx.try_recv().expect("clipboard write event") {
            AppEvent::ClipboardWrite { content } => content,
            event => panic!("unexpected event: {event:?}"),
        }
    }

    fn assert_visible_selection(app: &App) {
        assert!(app
            .state
            .selection
            .as_ref()
            .is_some_and(crate::selection::Selection::is_visible));
    }

    #[tokio::test]
    async fn dragging_selection_above_pane_autoscrolls_and_extends_into_scrollback() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.insert_test_runtime(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let start_metrics = app
            .state
            .runtime_for_pane(&app.terminal_runtimes, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("initial scroll metrics");
        let start_row = info.inner_rect.y;
        let start_col = info.inner_rect.x + 2;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            start_row,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            start_col,
            info.inner_rect.y.saturating_sub(1),
        ));

        let end_metrics = app
            .state
            .runtime_for_pane(&app.terminal_runtimes, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after drag");
        assert_eq!(
            end_metrics.offset_from_bottom,
            start_metrics.offset_from_bottom + 3
        );

        let selection = app.state.selection.as_ref().expect("selection after drag");
        assert!(selection.is_visible());
        assert_eq!(
            selection.ordered_cells(),
            (
                (
                    (start_metrics.max_offset_from_bottom - end_metrics.offset_from_bottom) as u32,
                    2,
                ),
                (start_metrics.max_offset_from_bottom as u32, 2),
            )
        );
    }

    #[tokio::test]
    async fn releasing_dragged_selection_clears_highlight_after_copy() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.insert_test_runtime(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let row = info.inner_rect.y;
        let start_col = info.inner_rect.x + 1;
        let end_col = info.inner_rect.x + 4;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            row,
        ));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), end_col, row));
        assert!(app.state.selection.is_some());

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), end_col, row));

        assert!(app.state.selection.is_none());
    }

    #[tokio::test]
    async fn drag_copy_then_click_does_not_reuse_double_click_candidate() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        let row = info.inner_rect.y;
        let start_col = info.inner_rect.x;
        let end_col = info.inner_rect.x + 4;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            row,
        ));
        assert!(app.last_pane_click.is_some());

        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), end_col, row));
        assert!(app.last_pane_click.is_none());

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), end_col, row));
        assert!(app.last_pane_click.is_none());
        assert_eq!(clipboard_write_content(&mut app), b"alpha");

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            row,
        ));

        assert!(app.last_pane_click.is_some());
        assert!(app.event_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn double_click_selects_and_copies_word() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta-gamma_delta@omega");
        let col = info.inner_rect.x + 13;
        let row = info.inner_rect.y;
        double_click(&mut app, col, row);

        assert_eq!(clipboard_write_content(&mut app), b"beta-gamma_delta@omega");
        assert_visible_selection(&app);
    }

    #[tokio::test]
    async fn copy_on_select_disabled_keeps_drag_selection_without_copying() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        app.state.copy_on_select = false;
        let row = info.inner_rect.y;
        let start_col = info.inner_rect.x;
        let end_col = info.inner_rect.x + 4;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            row,
        ));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), end_col, row));
        assert_visible_selection(&app);
        assert!(!app
            .state
            .selection
            .as_ref()
            .is_some_and(crate::selection::Selection::is_finalized));

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), end_col, row));

        assert_visible_selection(&app);
        assert_eq!(
            app.state
                .selection
                .as_ref()
                .map(crate::selection::Selection::ordered_cells),
            Some(((0, 0), (0, 4)))
        );
        assert!(app
            .state
            .selection
            .as_ref()
            .is_some_and(crate::selection::Selection::is_finalized));
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
        assert!(app.selection_highlight_clear_deadline.is_none());
        assert!(app.event_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn copy_on_select_disabled_retains_double_clicked_word_until_shortcut() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        app.state.copy_on_select = false;
        let col = info.inner_rect.x + 2;
        let row = info.inner_rect.y;

        double_click(&mut app, col, row);

        assert_visible_selection(&app);
        assert!(app.selection_highlight_clear_deadline.is_none());
        assert!(app.event_rx.try_recv().is_err());

        app.handle_terminal_key_headless(TerminalKey::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ));

        assert_eq!(clipboard_write_content(&mut app), b"alpha");
        assert!(app.state.selection.is_none());
    }

    #[tokio::test]
    async fn new_drag_cancels_stale_double_click_highlight_deadline() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        let row = info.inner_rect.y;
        let word_col = info.inner_rect.x + 2;

        double_click(&mut app, word_col, row);
        assert_eq!(clipboard_write_content(&mut app), b"alpha");
        let stale_deadline = app
            .selection_highlight_clear_deadline
            .expect("double-click highlight deadline");
        app.state.copy_on_select = false;

        let start_col = info.inner_rect.x + 6;
        let end_col = info.inner_rect.x + 9;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            start_col,
            row,
        ));
        assert!(app.selection_highlight_clear_deadline.is_none());
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), end_col, row));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), end_col, row));

        assert_visible_selection(&app);
        assert!(!app
            .clear_due_selection_highlight(stale_deadline + std::time::Duration::from_millis(1)));
        assert_visible_selection(&app);
        assert!(app.event_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn ignored_left_down_keeps_double_click_highlight_deadline() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        let col = info.inner_rect.x + 2;
        let row = info.inner_rect.y;

        double_click(&mut app, col, row);
        assert_eq!(clipboard_write_content(&mut app), b"alpha");
        let deadline = app
            .selection_highlight_clear_deadline
            .expect("double-click highlight deadline");
        app.state.toast = Some(crate::app::state::ToastNotification {
            kind: crate::app::state::ToastKind::Finished,
            title: "finished".into(),
            context: "missing".into(),
            position: None,
            target: Some(crate::app::state::ToastTarget {
                workspace_id: "missing".into(),
                pane_id: info.id,
            }),
        });
        app.state.view.toast_hit_area = Rect::new(0, 0, 1, 1);

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));

        assert_visible_selection(&app);
        assert_eq!(app.selection_highlight_clear_deadline, Some(deadline));
        assert!(app.clear_due_selection_highlight(deadline + std::time::Duration::from_millis(1)));
        assert!(app.state.selection.is_none());
    }

    #[tokio::test]
    async fn double_click_uses_display_columns_for_wide_chars() {
        let (mut app, info) = app_with_screen_bytes("echo 你好-world done".as_bytes());
        let col = info.inner_rect.x + 8;
        let row = info.inner_rect.y;
        double_click(&mut app, col, row);

        assert_eq!(clipboard_write_content(&mut app), "你好-world".as_bytes());
        assert_visible_selection(&app);
    }

    #[tokio::test]
    async fn double_click_copies_quoted_path_without_quotes() {
        let line = r#"cat "/tmp/build output/log.txt""#;
        let (mut app, info) = app_with_screen_bytes(line.as_bytes());
        let col = info.inner_rect.x + line.find("output").expect("path segment") as u16;
        let row = info.inner_rect.y;
        double_click(&mut app, col, row);

        assert_eq!(
            clipboard_write_content(&mut app),
            b"/tmp/build output/log.txt"
        );
        assert_visible_selection(&app);
    }

    #[tokio::test]
    async fn double_click_excludes_trailing_punctuation() {
        let (mut app, info) = app_with_screen_bytes(b"done.");
        let col = info.inner_rect.x + 2;
        let row = info.inner_rect.y;
        double_click(&mut app, col, row);

        assert_eq!(clipboard_write_content(&mut app), b"done");
        assert_visible_selection(&app);
    }

    #[tokio::test]
    async fn modified_pane_click_does_not_seed_double_click_copy() {
        let (mut app, info) = app_with_screen_bytes(b"alpha beta");
        let col = info.inner_rect.x + 7;
        let row = info.inner_rect.y;

        app.handle_mouse(modified_mouse(
            MouseEventKind::Down(MouseButton::Left),
            col,
            row,
            KeyModifiers::CONTROL,
        ));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));

        assert!(app.event_rx.try_recv().is_err());
        assert!(app.selection_highlight_clear_deadline.is_none());
    }

    #[tokio::test]
    async fn pane_cell_url_resolver_finds_visible_url() {
        let line = "see https://example.com/pr/307.";
        let (app, info) = app_with_screen_bytes(line.as_bytes());
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let col = line.find("example").expect("url host") as u16;

        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 0, col)
                .as_deref(),
            Some("https://example.com/pr/307")
        );
        assert_eq!(
            app.state.url_at_pane_cell(
                &app.terminal_runtimes,
                pane_id,
                0,
                info.inner_rect.width - 1
            ),
            None
        );
    }

    #[tokio::test]
    async fn pane_cell_url_resolver_finds_soft_wrapped_url() {
        let (_app, info) = app_with_screen_bytes(b"");
        let prefix = "https://example.com/";
        let padding = "a".repeat(info.inner_rect.width as usize - prefix.len());
        let url = format!("{prefix}{padding}tail");
        let (app, _info) = app_with_screen_bytes(url.as_bytes());
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;

        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 1, 1)
                .as_deref(),
            Some(url.as_str())
        );
    }

    #[tokio::test]
    async fn pane_cell_url_resolver_does_not_shift_after_zero_width_mark() {
        let url = "https://example.com/mark";
        let screen = format!("e\u{301} {url}");
        let (app, _info) = app_with_screen_bytes(screen.as_bytes());
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;

        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 0, 2)
                .as_deref(),
            Some(url)
        );
    }

    #[tokio::test]
    async fn pane_cell_url_resolver_handles_hard_newline_after_full_row() {
        let (_app, info) = app_with_screen_bytes(b"");
        let full_row = "x".repeat(info.inner_rect.width as usize);
        let url = "https://example.com/next";
        let screen = format!("{full_row}\n{url}");
        let (app, _info) = app_with_screen_bytes(screen.as_bytes());
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;

        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 1, 1)
                .as_deref(),
            None
        );
        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 2, 1)
                .as_deref(),
            Some(url)
        );
    }

    #[tokio::test]
    async fn render_stream_does_not_synthesize_soft_wrapped_url_hyperlinks() {
        let (_app, info) = app_with_screen_bytes(b"");
        let prefix = "https://example.com/";
        let padding = "b".repeat(info.inner_rect.width as usize - prefix.len());
        let url = format!("{prefix}{padding}tail");
        let (app, _info) = app_with_screen_bytes(url.as_bytes());

        let links =
            crate::server::render_stream::visible_hyperlinks(&app.state, &app.terminal_runtimes);

        assert!(links.is_empty());
    }

    #[tokio::test]
    async fn render_stream_does_not_synthesize_url_hyperlinks_after_zero_width_mark() {
        let url = "https://example.com/mark";
        let screen = format!("e\u{301} {url}");
        let (app, _info) = app_with_screen_bytes(screen.as_bytes());

        let links =
            crate::server::render_stream::visible_hyperlinks(&app.state, &app.terminal_runtimes);

        assert!(links.is_empty());
    }

    #[tokio::test]
    async fn render_stream_does_not_synthesize_hard_newline_plain_url_hyperlinks() {
        let (_app, info) = app_with_screen_bytes(b"");
        let full_row = "x".repeat(info.inner_rect.width as usize);
        let url = "https://example.com/next";
        let screen = format!("{full_row}\n{url}");
        let (app, _info) = app_with_screen_bytes(screen.as_bytes());
        let links =
            crate::server::render_stream::visible_hyperlinks(&app.state, &app.terminal_runtimes);

        assert!(links.is_empty());
    }

    #[tokio::test]
    async fn render_stream_exports_osc8_hyperlink_metadata() {
        let uri = "https://example.com/target";
        let (mut app, _info) =
            app_with_screen_bytes(format!("\x1b]8;;{uri}\x1b\\label\x1b]8;;\x1b\\").as_bytes());
        let (buffer, cursor) = crate::server::render_stream::render_virtual_with_runtime_registry(
            &mut app.state,
            &app.terminal_runtimes,
            ratatui::layout::Rect::new(0, 0, 106, 20),
            false,
            crate::kitty_graphics::HostCellSize::default(),
        );
        let links =
            crate::server::render_stream::visible_hyperlinks(&app.state, &app.terminal_runtimes);
        let frame = crate::protocol::FrameData::from_ratatui_buffer_with_hyperlinks(
            &buffer, cursor, &links,
        );
        let ((x, y), symbol, _) = links
            .iter()
            .find(|(_, symbol, link_uri)| symbol == "l" && link_uri == uri)
            .expect("OSC 8 link cell");
        let linked_cell_index = usize::from(*y) * usize::from(frame.width) + usize::from(*x);

        assert_eq!(frame.hyperlinks, vec![uri.to_owned()]);
        assert_eq!(symbol, "l");
        assert_eq!(frame.cells[linked_cell_index].hyperlink, Some(0));
    }

    #[tokio::test]
    async fn pane_cell_url_resolver_prefers_osc8_hyperlink() {
        let (app, _info) = app_with_screen_bytes(
            b"\x1b]8;;https://example.com/hidden-target\x1b\\label\x1b]8;;\x1b\\",
        );
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;

        assert_eq!(
            app.state
                .url_at_pane_cell(&app.terminal_runtimes, pane_id, 0, 1)
                .as_deref(),
            Some("https://example.com/hidden-target")
        );
    }

    #[tokio::test]
    async fn double_click_highlight_clears_after_short_delay() {
        let (mut app, info) = app_with_screen_bytes(b"copied");
        let col = info.inner_rect.x + 2;
        let row = info.inner_rect.y;
        double_click(&mut app, col, row);
        assert_eq!(clipboard_write_content(&mut app), b"copied");

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));

        assert!(app.event_rx.try_recv().is_err());
        assert!(app.state.selection.is_some());
        let deadline = app
            .selection_highlight_clear_deadline
            .expect("highlight clear deadline");
        assert!(app.handle_scheduled_tasks(deadline + std::time::Duration::from_millis(1), false));
        assert!(app.state.selection.is_none());
    }

    #[tokio::test]
    async fn copy_on_select_disabled_still_forwards_mouse_reporting_gestures() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        let (runtime, mut input_rx) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                0,
                b"\x1b[?1002h\x1b[?1006h",
                4,
            );
        ws.insert_test_runtime(pane_id, runtime);
        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;
        app.state.copy_on_select = false;

        let col = info.inner_rect.x + 2;
        let row = info.inner_rect.y + 3;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            col + 1,
            row + 1,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            col + 1,
            row + 1,
        ));

        assert!(app.event_rx.try_recv().is_err());
        assert!(app.state.selection.is_none());
        assert!(app.selection_highlight_clear_deadline.is_none());
        assert_eq!(
            input_rx.try_recv().expect("forwarded left mouse down"),
            Bytes::from_static(b"\x1b[<0;3;4M")
        );
        assert_eq!(
            input_rx.try_recv().expect("forwarded left mouse drag"),
            Bytes::from_static(b"\x1b[<32;4;5M")
        );
        assert_eq!(
            input_rx.try_recv().expect("forwarded left mouse up"),
            Bytes::from_static(b"\x1b[<0;4;5m")
        );
        assert!(input_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn wheel_scroll_keeps_in_progress_selection_and_extends_it() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.insert_test_runtime(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let start_metrics = app
            .state
            .runtime_for_pane(&app.terminal_runtimes, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("initial scroll metrics");
        let top_row = info.inner_rect.y;
        let col = info.inner_rect.x + 2;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, top_row));
        app.handle_mouse(mouse(MouseEventKind::ScrollUp, col, top_row));

        let end_metrics = app
            .state
            .runtime_for_pane(&app.terminal_runtimes, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after wheel");
        assert_eq!(
            end_metrics.offset_from_bottom,
            start_metrics.offset_from_bottom + 3
        );

        let selection = app.state.selection.as_ref().expect("selection after wheel");
        assert!(selection.is_visible());
        assert_eq!(
            selection.ordered_cells(),
            (
                (
                    (start_metrics.max_offset_from_bottom - end_metrics.offset_from_bottom) as u32,
                    2,
                ),
                (start_metrics.max_offset_from_bottom as u32, 2),
            )
        );
    }

    #[tokio::test]
    async fn terminal_direct_focus_pane_shortcut_switches_focus_without_leaving_terminal_mode() {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![Workspace::test_new("test")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        app.state.view.pane_infos = app.state.workspaces[0]
            .active_tab()
            .unwrap()
            .layout
            .panes(Rect::new(0, 0, 80, 24));
        let focused_before = app.state.workspaces[0].layout.focused();
        app.state.keybinds.focus_pane_left = crate::config::ActionKeybinds::direct("alt+h");

        app.handle_terminal_key(TerminalKey::new(KeyCode::Char('h'), KeyModifiers::ALT))
            .await;

        assert_ne!(app.state.workspaces[0].layout.focused(), focused_before);
        assert_eq!(app.state.mode, Mode::Terminal);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_direct_edit_scrollback_opens_editor_pane() {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut workspace = Workspace::test_new("test");
        let root_pane = workspace.tabs[0].root_pane;
        workspace.tabs[0].runtimes.insert(
            root_pane,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                20,
                5,
                4096,
                b"alpha\nbeta\n",
            ),
        );
        app.state.workspaces = vec![workspace];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        let output_path = unique_temp_path("direct-edit-scrollback");
        let previous_editor = std::env::var_os("EDITOR");
        std::env::set_var(
            "EDITOR",
            format!("sh -c 'cp \"$1\" {}' sh", output_path.display()),
        );
        app.state.keybinds.edit_scrollback = crate::config::ActionKeybinds::direct("ctrl+alt+e");

        app.handle_terminal_key(TerminalKey::new(
            KeyCode::Char('e'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .await;

        match previous_editor {
            Some(value) => std::env::set_var("EDITOR", value),
            None => std::env::remove_var("EDITOR"),
        }

        let content = wait_for_file(&output_path);
        assert!(content.contains("alpha"));
        assert!(content.contains("beta"));
        assert_eq!(app.state.mode, Mode::Terminal);

        let _ = std::fs::remove_file(output_path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_custom_command_runs_before_forwarding_to_pane() {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![Workspace::test_new("test")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        let output_path = unique_temp_path("direct-custom-command");
        let command = format!("printf direct > '{}'", output_path.display());
        app.state.keybinds.custom_commands = vec![crate::config::CustomCommandKeybind {
            bindings: crate::config::ActionKeybinds::direct("ctrl+alt+g"),
            label: "ctrl+alt+g".into(),
            command,
            action: crate::config::CustomCommandAction::Shell,
            description: None,
            width: None,
            height: None,
        }];

        app.handle_terminal_key(TerminalKey::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .await;

        assert_eq!(wait_for_file(&output_path), "direct");
        assert_eq!(app.state.mode, Mode::Terminal);
        let _ = std::fs::remove_file(output_path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_custom_pane_command_opens_overlay_pane() {
        let mut app = app_with_spawned_workspace();

        app.state.keybinds.custom_commands = vec![crate::config::CustomCommandKeybind {
            bindings: crate::config::ActionKeybinds::direct("ctrl+alt+g"),
            label: "ctrl+alt+g".into(),
            command: "printf direct-pane".into(),
            action: crate::config::CustomCommandAction::Pane,
            description: None,
            width: None,
            height: None,
        }];

        app.handle_terminal_key(TerminalKey::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .await;

        assert_eq!(app.state.workspaces[0].tabs[0].layout.pane_count(), 2);
        assert!(app.state.workspaces[0].tabs[0].zoomed);
        assert_eq!(app.state.mode, Mode::Terminal);

        shutdown_test_runtimes(&mut app);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_custom_popup_command_opens_layout_neutral_popup() {
        let mut app = app_with_spawned_workspace();

        app.state.keybinds.custom_commands = vec![crate::config::CustomCommandKeybind {
            bindings: crate::config::ActionKeybinds::direct("ctrl+alt+g"),
            label: "ctrl+alt+g".into(),
            command: "sleep 1".into(),
            action: crate::config::CustomCommandAction::Popup,
            description: None,
            width: Some(crate::popup_size::PopupSize::Cells(60)),
            height: Some(crate::popup_size::PopupSize::Cells(12)),
        }];

        app.handle_terminal_key(TerminalKey::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .await;

        assert!(app.state.popup_pane.is_some());
        assert!(app.popup_runtime().is_some());
        assert_eq!(app.state.workspaces[0].tabs[0].layout.pane_count(), 1);
        assert!(!app.state.workspaces[0].tabs[0].zoomed);
        assert_eq!(app.state.mode, Mode::Terminal);
        let snapshot = crate::persist::capture(
            &app.state.workspaces,
            &app.state.terminals,
            &app.terminal_runtimes,
            app.state.active,
            app.state.selected,
            app.state.sidebar_width,
            app.state.collapsed_sidebar_sections.clone(),
            app.state.collapsed_space_keys.clone(),
        );
        assert_eq!(snapshot.workspaces[0].tabs[0].panes.len(), 1);
        assert!(matches!(
            snapshot.workspaces[0].tabs[0].layout,
            crate::persist::LayoutSnapshot::Pane(_)
        ));

        shutdown_test_runtimes(&mut app);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_custom_popup_command_closes_after_exit() {
        let mut app = app_with_spawned_workspace();
        let focused_pane = app.state.workspaces[0].focused_pane_id().unwrap();
        let focused_pane_id = app.public_pane_id(0, focused_pane).unwrap();

        let output_path = unique_temp_path("custom-popup-command");
        let command = format!(
            "printf '%s|%s' \"${{KITSUNE_PANE_ID-unset}}\" \"$KITSUNE_ACTIVE_PANE_ID\" > '{}'",
            output_path.display()
        );
        app.state.keybinds.custom_commands = vec![crate::config::CustomCommandKeybind {
            bindings: crate::config::ActionKeybinds::direct("ctrl+alt+g"),
            label: "ctrl+alt+g".into(),
            command,
            action: crate::config::CustomCommandAction::Popup,
            description: None,
            width: None,
            height: None,
        }];

        app.handle_terminal_key(TerminalKey::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .await;

        assert_eq!(
            wait_for_file(&output_path),
            format!("unset|{focused_pane_id}")
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            app.drain_internal_events();
            if app.state.popup_pane.is_none() {
                break;
            }
        }

        assert!(app.state.popup_pane.is_none());
        assert_eq!(app.state.workspaces[0].tabs[0].layout.pane_count(), 1);

        shutdown_test_runtimes(&mut app);
        let _ = std::fs::remove_file(output_path);
    }

    #[tokio::test]
    async fn popup_forwards_escape_instead_of_closing() {
        let mut app = app_for_mouse_test();
        let (runtime, mut rx) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                40,
                2,
                1024,
                b"one\r\ntwo\r\nthree\r\n",
                4,
            );
        runtime.scroll_up(1);
        assert!(runtime
            .scroll_metrics()
            .is_some_and(|metrics| metrics.offset_from_bottom > 0));
        app.install_test_popup_runtime(runtime);
        app.state.mode = Mode::Settings;

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::Esc, KeyModifiers::empty()));

        assert_eq!(rx.try_recv().unwrap().as_ref(), b"\x1b");
        assert!(app.state.popup_pane.is_some());
        assert_eq!(
            app.popup_runtime()
                .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
                .map(|metrics| metrics.offset_from_bottom),
            Some(0)
        );
    }

    #[tokio::test]
    async fn local_popup_input_waits_for_channel_capacity() {
        let mut app = app_for_mouse_test();
        let (runtime, mut rx) =
            crate::terminal::TerminalRuntime::test_with_channel_capacity(40, 2, 1);
        runtime
            .try_send_bytes(Bytes::from_static(b"queued"))
            .unwrap();
        app.install_test_popup_runtime(runtime);
        app.state.mode = Mode::Settings;

        let mut send = Box::pin(
            app.handle_terminal_key(TerminalKey::new(KeyCode::Char('x'), KeyModifiers::empty())),
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut send)
                .await
                .is_err()
        );

        assert_eq!(rx.recv().await.unwrap().as_ref(), b"queued");
        send.await;
        assert_eq!(rx.recv().await.unwrap().as_ref(), b"x");
    }

    #[tokio::test]
    async fn alt_backspace_is_forwarded_to_focused_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(0, 0, 80, 24));
        let info = pane_infos[0].clone();
        let (runtime, mut rx) = crate::terminal::TerminalRuntime::test_with_channel(
            info.inner_rect.width,
            info.inner_rect.height,
        );
        ws.tabs[0].runtimes.insert(pane_id, runtime);

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let key = crate::input::parse_terminal_key_sequence("\x1b\x7f").unwrap();
        app.handle_terminal_key_headless(key);

        let bytes = rx.try_recv().unwrap();
        assert_eq!(bytes.as_ref(), b"\x1b\x7f");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn page_up_scrolls_plain_shell_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.tabs[0].runtimes.insert(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let start_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("initial scroll metrics");
        assert_eq!(start_metrics.offset_from_bottom, 0);

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty()));

        let end_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp");
        assert_eq!(
            end_metrics.offset_from_bottom,
            info.inner_rect.height as usize
        );
    }

    #[tokio::test]
    async fn page_down_returns_to_bottom_after_page_up() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.tabs[0].runtimes.insert(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty()));
        let after_up = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp");
        assert!(after_up.offset_from_bottom > 0);

        app.handle_terminal_key_headless(TerminalKey::new(
            KeyCode::PageDown,
            KeyModifiers::empty(),
        ));
        let after_down = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageDown");
        assert_eq!(after_down.offset_from_bottom, 0);
    }

    #[tokio::test]
    async fn page_up_release_does_not_scroll_plain_shell_pane_again() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.tabs[0].runtimes.insert(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty()));
        let after_press = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp press");
        assert_eq!(
            after_press.offset_from_bottom,
            info.inner_rect.height as usize
        );

        app.handle_terminal_key_headless(
            TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty())
                .with_kind(KeyEventKind::Release),
        );

        let after_release = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp release");
        assert_eq!(
            after_release.offset_from_bottom,
            after_press.offset_from_bottom
        );
    }

    #[tokio::test]
    async fn modified_page_up_does_not_host_scroll_plain_shell_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        ws.tabs[0].runtimes.insert(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &numbered_lines_bytes(64),
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::CONTROL));

        let metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after modified PageUp");
        assert_eq!(metrics.offset_from_bottom, 0);
    }

    #[tokio::test]
    async fn page_up_forwarded_to_mouse_reporting_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        let mut bytes = b"\x1b[?1002h".to_vec();
        bytes.extend_from_slice(&numbered_lines_bytes(64));
        ws.tabs[0].runtimes.insert(
            pane_id,
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &bytes,
            ),
        );

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let start_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("initial scroll metrics");
        assert_eq!(start_metrics.offset_from_bottom, 0);

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty()));

        let end_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp");
        // Forwarded to pane, so test runtime doesn't process it — scroll stays at bottom.
        assert_eq!(end_metrics.offset_from_bottom, 0);
    }

    #[tokio::test]
    async fn page_up_forwarded_to_primary_screen_application_cursor_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let pane_infos = ws.tabs[0].layout.panes(Rect::new(26, 2, 80, 18));
        let info = pane_infos[0].clone();
        let mut bytes = b"\x1b[?1h".to_vec();
        bytes.extend_from_slice(&numbered_lines_bytes(64));
        let (runtime, mut input_rx) =
            crate::terminal::TerminalRuntime::test_with_channel_and_scrollback_bytes(
                info.inner_rect.width,
                info.inner_rect.height,
                16 * 1024,
                &bytes,
                4,
            );
        ws.tabs[0].runtimes.insert(pane_id, runtime);

        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.view.pane_infos = pane_infos;

        let start_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("initial scroll metrics");
        assert_eq!(start_metrics.offset_from_bottom, 0);

        app.handle_terminal_key_headless(TerminalKey::new(KeyCode::PageUp, KeyModifiers::empty()));

        let forwarded = input_rx.try_recv().expect("forwarded PageUp");
        assert_eq!(forwarded.as_ref(), b"\x1b[5~");
        let end_metrics = app
            .state
            .runtime_for_pane_in_workspace(&app.terminal_runtimes, 0, pane_id)
            .and_then(crate::terminal::TerminalRuntime::scroll_metrics)
            .expect("scroll metrics after PageUp");
        assert_eq!(end_metrics.offset_from_bottom, 0);
    }
}
