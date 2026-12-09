use std::time::{Duration, Instant};

use crossterm::terminal;

use super::{
    pressed_key_identity, App, ANIMATION_INTERVAL, MIN_RENDER_INTERVAL, RESIZE_POLL_INTERVAL,
    SELECTION_AUTOSCROLL_INTERVAL,
};
fn retain_custom_command_after_wait(
    pid: u32,
    result: std::io::Result<Option<std::process::ExitStatus>>,
) -> bool {
    match result {
        Ok(None) => true,
        Ok(Some(_)) => false,
        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => true,
        Err(err) => {
            tracing::warn!(pid, err = %err, "failed to reap detached custom command");
            false
        }
    }
}

impl App {
    pub(crate) fn reap_finished_custom_commands(&mut self) {
        self.detached_custom_command_children
            .retain_mut(|child| retain_custom_command_after_wait(child.id(), child.try_wait()));
    }

    pub(crate) fn shutdown_detached_terminal_runtimes(&mut self) {
        let terminal_ids = std::mem::take(&mut self.state.terminal_runtime_shutdowns);
        for terminal_id in terminal_ids {
            self.shutdown_terminal_runtime(&terminal_id);
        }
    }

    pub(crate) fn shutdown_terminal_runtime(&mut self, terminal_id: &crate::terminal::TerminalId) {
        // Destruction cancels held keys for every source. Suppress late repeats
        // so they cannot fall through to a newly focused terminal. Explicit
        // destruction retires only this terminal's pending source obligations,
        // not sticky failures or in-flight receipts: cancellation is not delivery.
        let suppressed = &mut self.suppressed_repeat_keys;
        self.pressed_terminal_keys.retain(|id, pressed| {
            if &pressed.target.terminal_id == terminal_id {
                suppressed.insert(*id);
                false
            } else {
                true
            }
        });
        for input in self.terminal_input_obligations.values_mut() {
            input.touched.remove(terminal_id);
        }
        if let Some(runtime) = self.terminal_runtimes.remove(terminal_id) {
            runtime.shutdown();
        }
    }

    pub(crate) fn drain_api_requests(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.api_rx.try_recv() {
            changed |= self.handle_api_request_message(msg);
            self.shutdown_detached_terminal_runtimes();
        }
        changed
    }

    pub(super) fn handle_api_request_message(
        &mut self,
        msg: crate::api::ApiRequestMessage,
    ) -> bool {
        if crate::api::schema::retired_request_response(&msg.request).is_some()
            || matches!(
                msg.request.method,
                crate::api::schema::Method::PaneReportAgent(_)
                    | crate::api::schema::Method::PaneReportAgentSession(_)
                    | crate::api::schema::Method::PaneClearAgentAuthority(_)
                    | crate::api::schema::Method::PaneReleaseAgent(_)
            )
        {
            let response = self.handle_api_request(msg.request);
            let _ = msg.respond_to.send(response);
            return false;
        }
        let previous_mode = self.state.mode;
        let mut changed = self.expire_due_metadata(Instant::now());
        changed |= crate::api::request_changes_ui(&msg.request);
        let skip_default_workspace = crate::api::request_skips_default_workspace(&msg.request);
        if matches!(
            &msg.request.method,
            crate::api::schema::Method::WorktreeCreate(_)
                | crate::api::schema::Method::WorktreeRemove(_)
        ) {
            self.drain_all_internal_events();
            let deferred_changed =
                self.handle_deferred_worktree_api_request(msg.request, msg.respond_to);
            if !skip_default_workspace {
                changed |= self.ensure_default_workspace();
            }
            self.sync_prefix_input_source(previous_mode);
            return changed | deferred_changed;
        }
        let response = self.handle_api_request(msg.request);
        if !skip_default_workspace {
            changed |= self.ensure_default_workspace();
        }
        let _ = msg.respond_to.send(response);
        self.sync_prefix_input_source(previous_mode);
        changed
    }

    pub(super) async fn handle_raw_input_batch(
        &mut self,
        first: crate::raw_input::RawInputEnvelope,
    ) -> bool {
        let mut changed = self.handle_raw_input_envelope(first).await;

        while let Some(rx) = self.input_rx.as_mut() {
            match rx.try_recv() {
                Ok(event) => changed |= self.handle_raw_input_envelope(event).await,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    self.input_rx = None;
                    break;
                }
            }
        }

        changed
    }

    pub(super) async fn handle_raw_input_envelope(
        &mut self,
        input: crate::raw_input::RawInputEnvelope,
    ) -> bool {
        let source = super::LOCAL_INPUT_SOURCE;
        if self.route_managed_input(source, &input.event, input.bytes.as_deref())
            || self.handle_outer_dialog_input(source, &input.event)
        {
            return true;
        }
        self.handle_raw_input_event(input.event).await
    }

    pub(super) async fn handle_raw_input_event(
        &mut self,
        event: crate::raw_input::RawInputEvent,
    ) -> bool {
        let previous_mode = self.state.mode;
        if previous_mode == crate::app::Mode::IntegrationInspector {
            self.suspend_inspector_terminal_keys().await;
            if let crate::raw_input::RawInputEvent::Key(key) = &event {
                let id = pressed_key_identity(super::LOCAL_INPUT_SOURCE, key);
                if key.kind == crossterm::event::KeyEventKind::Release {
                    self.suppressed_repeat_keys.remove(&id);
                } else {
                    self.suppressed_repeat_keys.insert(id);
                    self.handle_integration_inspector_key(key.as_key_event());
                }
                self.sync_prefix_input_source(previous_mode);
                self.shutdown_detached_terminal_runtimes();
                return true;
            }
        }
        let changed = match event {
            crate::raw_input::RawInputEvent::Key(key) => {
                let pressed_key_id = pressed_key_identity(super::LOCAL_INPUT_SOURCE, &key);
                match key.kind {
                    crossterm::event::KeyEventKind::Press => {
                        if self.state.popup_pane.is_some()
                            || self.state.mode == crate::app::Mode::Terminal
                        {
                            self.suppressed_repeat_keys.remove(&pressed_key_id);
                        } else {
                            self.suppressed_repeat_keys.insert(pressed_key_id);
                        }
                        if let Some(target) = self.handle_key(key).await {
                            if !key.is_text_commit {
                                self.pressed_terminal_keys.insert(
                                    pressed_key_id,
                                    super::PressedTerminalKey { target, key },
                                );
                            }
                        } else {
                            self.pressed_terminal_keys.remove(&pressed_key_id);
                        }
                        true
                    }
                    crossterm::event::KeyEventKind::Repeat => {
                        if let Some(pressed) =
                            self.pressed_terminal_keys.get(&pressed_key_id).cloned()
                        {
                            // A rejected repeat does not discharge the original press.
                            let _ = self
                                .forward_terminal_key_to_target(&pressed.target, key)
                                .await;
                            true
                        } else if (self.state.popup_pane.is_some()
                            || self.state.mode == crate::app::Mode::Terminal)
                            && !self.suppressed_repeat_keys.contains(&pressed_key_id)
                        {
                            self.handle_key(key).await;
                            true
                        } else {
                            false
                        }
                    }
                    crossterm::event::KeyEventKind::Release => {
                        self.suppressed_repeat_keys.remove(&pressed_key_id);
                        if let Some(pressed) =
                            self.pressed_terminal_keys.get(&pressed_key_id).cloned()
                        {
                            if self
                                .forward_terminal_key_to_target(&pressed.target, key)
                                .await
                            {
                                self.pressed_terminal_keys.remove(&pressed_key_id);
                            }
                        }
                        false
                    }
                }
            }
            crate::raw_input::RawInputEvent::Paste(text) => {
                self.handle_paste(text).await;
                true
            }
            crate::raw_input::RawInputEvent::Mouse(mouse) => {
                if self.state.mode == crate::app::Mode::IntegrationInspector
                    || self.state.popup_pane.is_some()
                    || self.state.mouse_capture
                {
                    self.handle_mouse(mouse);
                } else {
                    self.state
                        .handle_pane_mouse_only(&self.terminal_runtimes, mouse);
                }
                true
            }
            crate::raw_input::RawInputEvent::OuterFocusGained => {
                let managed = self
                    .managed_input_context(super::LOCAL_INPUT_SOURCE)
                    .is_some();
                if !managed {
                    self.send_outer_focus_event(crate::ghostty::FocusEvent::Gained);
                }
                if self.state.redraw_on_focus_gained {
                    self.request_repaint();
                }
                self.state.outer_terminal_focus = Some(true);
                if !managed {
                    self.state.mark_active_tab_seen();
                }
                true
            }
            crate::raw_input::RawInputEvent::OuterFocusLost => {
                self.release_input_source(super::LOCAL_INPUT_SOURCE).await;
                if self
                    .managed_input_context(super::LOCAL_INPUT_SOURCE)
                    .is_none()
                {
                    self.send_outer_focus_event(crate::ghostty::FocusEvent::Lost);
                }
                self.state.outer_terminal_focus = Some(false);
                false
            }
            crate::raw_input::RawInputEvent::HostDefaultColor { kind, color } => {
                self.update_host_terminal_theme(kind, color)
            }
            crate::raw_input::RawInputEvent::HostPaletteColors { colors } => {
                self.update_host_terminal_palette_colors(&colors)
            }
            crate::raw_input::RawInputEvent::HostColorSchemeChanged(appearance) => {
                self.query_host_terminal_theme();
                self.set_host_terminal_appearance(appearance, true)
            }
            crate::raw_input::RawInputEvent::Unsupported => false,
        };
        if self.state.mode == crate::app::Mode::IntegrationInspector {
            self.suspend_inspector_terminal_keys().await;
        }
        self.sync_prefix_input_source(previous_mode);
        self.shutdown_detached_terminal_runtimes();
        changed
    }

    fn handle_resize_poll(&mut self) -> bool {
        let Ok(size) = terminal::size() else {
            return false;
        };
        if self.last_terminal_size != Some(size) {
            self.last_terminal_size = Some(size);
            self.state.integration_views_displayed = None;
            self.state.integration_inspector.displayed = None;
            return true;
        }
        false
    }

    pub(crate) fn handle_scheduled_tasks(&mut self, now: Instant, _geometry_dirty: bool) -> bool {
        let mut changed = false;

        self.sync_animation_timer(now);

        if now >= self.next_resize_poll {
            changed |= self.handle_resize_poll();
            self.next_resize_poll = now + RESIZE_POLL_INTERVAL;
        }

        if self
            .config_diagnostic_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.config_diagnostic_deadline = None;
            self.state.config_diagnostic = None;
            changed = true;
        }

        if self.toast_deadline.is_some_and(|deadline| now >= deadline) {
            self.toast_deadline = None;
            self.state.toast = None;
            changed = true;
        }

        if self
            .copy_feedback_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.copy_feedback_deadline = None;
            self.state.copy_feedback = None;
            changed = true;
        }

        if self
            .next_animation_tick
            .is_some_and(|deadline| now >= deadline)
        {
            self.state.spinner_tick = self.state.spinner_tick.wrapping_add(1);
            self.next_animation_tick = Some(now + ANIMATION_INTERVAL);
            changed = true;
        }

        if self
            .selection_autoscroll_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.tick_selection_autoscroll(now);
            changed = true;
        }

        changed |= self.clear_due_selection_highlight(now);

        self.start_git_status_refresh_if_due(now);

        if self
            .session_save_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.start_background_session_save();
        }

        changed |= self.expire_due_metadata(now);
        changed |= self.expire_due_annotations(now);

        self.sync_animation_timer(now);
        changed
    }

    /// Consume display deadlines; annotation watermarks outlive external leases.
    pub(crate) fn expire_due_annotations(&mut self, now: Instant) -> bool {
        let due = self
            .state
            .next_annotation_deadline
            .is_some_and(|deadline| now >= deadline);
        let expired_view = self.state.integration_views.expire(now);
        if expired_view {
            self.state.integration_views_displayed = None;
            self.state.integration_views_computed = None;
        }
        self.state.sync_annotation_deadline(now);
        due || expired_view
    }

    /// Clears temporary copied-token highlights, such as after double-click copy.
    pub(crate) fn clear_due_selection_highlight(&mut self, now: Instant) -> bool {
        if self
            .selection_highlight_clear_deadline
            .is_none_or(|deadline| now < deadline)
        {
            return false;
        }

        self.selection_highlight_clear_deadline = None;
        if self
            .state
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.is_in_progress())
        {
            self.state.clear_selection();
            return true;
        }
        false
    }

    pub(crate) fn sync_agent_metadata_deadline(&mut self) {
        self.agent_metadata_deadline = self.state.next_agent_metadata_expiry();
    }

    pub(crate) fn expire_due_metadata(&mut self, now: Instant) -> bool {
        self.attachments.poll();
        let Some(deadline) = self
            .agent_metadata_deadline
            .filter(|deadline| now >= *deadline)
        else {
            return false;
        };
        self.expire_metadata_at(deadline, now);
        true
    }

    pub(crate) fn expire_metadata_at(&mut self, _deadline: Instant, now: Instant) {
        let (panes, workspaces) = self.state.expire_metadata_tokens(now);
        for (ws_idx, pane_id) in panes {
            self.emit_pane_updated(ws_idx, pane_id);
        }
        for ws_idx in workspaces {
            self.emit_workspace_token_updated(ws_idx);
        }
        self.sync_agent_metadata_deadline();
    }

    pub(crate) fn sync_animation_timer(&mut self, now: Instant) {
        self.sync_animation_timer_with_interval(now, ANIMATION_INTERVAL);
    }

    pub(crate) fn sync_headless_animation_timer(&mut self, now: Instant, has_app_renderer: bool) {
        if has_app_renderer {
            self.sync_animation_timer_with_interval(now, crate::app::HEADLESS_ANIMATION_INTERVAL);
        } else {
            // Saved client geometry is not an animation audience while detached.
            self.next_animation_tick = None;
        }
    }

    fn sync_animation_timer_with_interval(&mut self, now: Instant, interval: Duration) {
        if self.agent_panel_has_animation() || self.state.integration_has_animation(now) {
            self.next_animation_tick.get_or_insert(now + interval);
        } else {
            self.next_animation_tick = None;
        }
    }

    fn agent_panel_has_animation(&self) -> bool {
        self.state
            .workspaces
            .iter()
            .any(|ws| ws.has_working_pane(&self.state.terminals))
    }

    pub(crate) fn tick_selection_autoscroll(&mut self, now: Instant) {
        let Some(autoscroll) = self.state.selection_autoscroll.clone() else {
            // Self-heal: state cleared but deadline leaked
            self.selection_autoscroll_deadline = None;
            return;
        };

        // Selection must still be in progress for autoscroll to continue
        let Some(pane_id) = self.state.selection.as_ref().map(|s| s.pane_id) else {
            self.stop_selection_autoscroll();
            return;
        };
        if !self
            .state
            .selection
            .as_ref()
            .is_some_and(|s| s.is_dragging())
        {
            self.stop_selection_autoscroll();
            return;
        }

        // Rect-change detection: if inner_rect changed since drag, stop
        let current_rect = self
            .state
            .pane_info_by_id(pane_id)
            .map(|info| info.inner_rect);
        if current_rect != Some(autoscroll.inner_rect) {
            self.stop_selection_autoscroll();
            return;
        }

        // Scrollback boundary detection via ScrollMetrics — fail-closed if unavailable
        let Some(metrics) = self
            .state
            .pane_scroll_metrics(&self.terminal_runtimes, pane_id)
        else {
            self.stop_selection_autoscroll();
            return;
        };
        match autoscroll.direction {
            crate::app::state::SelectionAutoscrollDirection::Up => {
                let at_top = metrics.offset_from_bottom >= metrics.max_offset_from_bottom;
                if at_top {
                    self.stop_selection_autoscroll();
                    return;
                }
                self.state
                    .scroll_pane_up(&self.terminal_runtimes, pane_id, 1);
            }
            crate::app::state::SelectionAutoscrollDirection::Down => {
                let at_bottom = metrics.offset_from_bottom == 0;
                if at_bottom {
                    self.stop_selection_autoscroll();
                    return;
                }
                self.state
                    .scroll_pane_down(&self.terminal_runtimes, pane_id, 1);
            }
        }

        // Extend selection cursor to last known mouse position
        self.state.update_selection_cursor(
            &self.terminal_runtimes,
            pane_id,
            autoscroll.last_mouse_screen_col,
            autoscroll.last_mouse_screen_row,
        );

        // Reschedule
        self.selection_autoscroll_deadline = Some(now + SELECTION_AUTOSCROLL_INTERVAL);
    }

    pub(crate) fn stop_selection_autoscroll(&mut self) {
        self.state.stop_selection_autoscroll_state();
        self.selection_autoscroll_deadline = None;
    }

    pub(crate) fn can_render_now(&self, now: Instant) -> bool {
        match self.last_render_at {
            Some(last_render_at) => now.duration_since(last_render_at) >= MIN_RENDER_INTERVAL,
            None => true,
        }
    }

    pub(crate) fn next_loop_deadline(&self, now: Instant, needs_render: bool) -> Option<Instant> {
        self.next_loop_deadline_with_resize_poll(now, needs_render, true, true)
    }

    pub(crate) fn next_headless_loop_deadline_with_git_refresh(
        &self,
        now: Instant,
        needs_render: bool,
        include_git_refresh: bool,
    ) -> Option<Instant> {
        self.next_loop_deadline_with_resize_poll(now, needs_render, false, include_git_refresh)
    }

    fn next_loop_deadline_with_resize_poll(
        &self,
        now: Instant,
        needs_render: bool,
        include_resize_poll: bool,
        include_git_refresh: bool,
    ) -> Option<Instant> {
        let render_deadline = if needs_render {
            self.last_render_at
                .map(|last_render_at| last_render_at + MIN_RENDER_INTERVAL)
                .filter(|deadline| *deadline > now)
        } else {
            None
        };

        [
            self.attachments.next_deadline(now),
            include_resize_poll.then_some(self.next_resize_poll),
            self.config_diagnostic_deadline,
            self.toast_deadline,
            self.copy_feedback_deadline,
            self.next_animation_tick,
            include_git_refresh
                .then(|| self.git_refresh_deadline())
                .flatten(),
            self.agent_metadata_deadline,
            self.state.next_annotation_deadline,
            self.session_save_deadline,
            self.selection_autoscroll_deadline,
            self.selection_highlight_clear_deadline,
            render_deadline,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(crate) fn drain_internal_events(&mut self) -> bool {
        self.drain_internal_events_up_to(super::APP_EVENT_DRAIN_LIMIT)
            .1
    }

    pub(crate) fn drain_all_internal_events(&mut self) -> bool {
        let mut changed = false;
        loop {
            let (had_event, batch_changed) =
                self.drain_internal_events_up_to(super::APP_EVENT_DRAIN_LIMIT);
            changed |= batch_changed;
            if !had_event {
                break;
            }
        }
        changed
    }

    fn drain_internal_events_up_to(&mut self, limit: usize) -> (bool, bool) {
        let mut had_event = false;
        let mut changed = false;
        for _ in 0..limit {
            let Ok(ev) = self.event_rx.try_recv() else {
                break;
            };
            had_event = true;
            changed |= self.handle_internal_event_with_prefix_sync(ev);
        }
        (had_event, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::state;
    use crate::workspace::Workspace;

    #[tokio::test]
    async fn rejected_standalone_repeat_and_keyup_preserve_release_obligation() {
        use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
        let mut app = crate::app::test_support::app_from_state(state::AppState::test_new());
        let key = crate::input::TerminalKey::new(KeyCode::Char('a'), KeyModifiers::NONE);
        let id = pressed_key_identity(super::super::LOCAL_INPUT_SOURCE, &key);
        let target = super::super::TerminalInputTarget {
            terminal_id: crate::terminal::TerminalId::alloc(),
        };
        app.pressed_terminal_keys.insert(
            id,
            super::super::PressedTerminalKey {
                target: target.clone(),
                key,
            },
        );
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            app.handle_raw_input_event(crate::raw_input::RawInputEvent::Key(key.with_kind(kind)))
                .await;
            assert_eq!(app.pressed_terminal_keys[&id].target, target);
        }
    }

    #[test]
    fn integration_running_animates_quiet_local_and_headless_without_fact_refresh() {
        use crate::api::schema::{
            IntegrationViewItem, IntegrationViewPresentation, IntegrationViewStatus,
            ViewOpenParams, ViewReplaceParams,
        };
        use ratatui::layout::Rect;
        let now = Instant::now();
        let mut state = crate::app::AppState::test_new();
        state
            .integration_views
            .reconfigure(vec!["coven".into()])
            .unwrap();
        let owner = state
            .integration_views
            .open(
                &ViewOpenParams {
                    source: "coven".into(),
                    version: 2,
                },
                now,
            )
            .unwrap();
        let mut frame = ViewReplaceParams {
            source: "coven".into(),
            lease: owner.lease,
            epoch: owner.epoch,
            revision: 1,
            items: vec![IntegrationViewItem {
                terminal_target: None,
                information: None,
                id: "i".into(),
                label: "Working".into(),
                detail: "private detail".into(),
                presentation: Some(IntegrationViewPresentation {
                    label: "Djinn".into(),
                    status: Some(IntegrationViewStatus::Running),
                }),
            }],
        };
        state.integration_views.replace(&frame, now).unwrap();
        crate::ui::compute_view(&mut state, Rect::new(0, 0, 100, 28));
        state.commit_integration_views_render();
        let capture = state.integration_views_displayed.clone();
        let mut app = crate::app::test_support::app_from_state(state);
        app.next_resize_poll = now + Duration::from_secs(10);
        assert!(!app.agent_panel_has_animation());
        app.sync_animation_timer(now);
        assert_eq!(app.next_animation_tick, Some(now + ANIMATION_INTERVAL));
        let glyph = crate::ui::spinner_frame(app.state.spinner_tick);
        for n in 1..=8 {
            app.handle_scheduled_tasks(now + ANIMATION_INTERVAL * n, false);
        }
        assert_ne!(glyph, crate::ui::spinner_frame(app.state.spinner_tick));
        assert_eq!(
            app.state
                .integration_views
                .project("coven", now)
                .unwrap()
                .revision,
            1
        );
        assert_eq!(capture, app.state.integration_views_displayed);
        app.next_animation_tick = None;
        app.sync_headless_animation_timer(now, true);
        assert_eq!(
            app.next_animation_tick,
            Some(now + crate::app::HEADLESS_ANIMATION_INTERVAL)
        );
        app.state.integration_animations = false;
        app.sync_animation_timer(now);
        assert!(app.next_animation_tick.is_none());
        app.state.integration_animations = true;
        app.state
            .collapsed_sidebar_sections
            .insert(crate::ui::SectionId::Integration("coven".into()));
        app.sync_animation_timer(now);
        assert!(app.next_animation_tick.is_none());
        app.state.open_integration_inspector();
        app.state
            .compute_integration_inspector(Rect::new(0, 0, 80, 24), now);
        app.sync_animation_timer(now);
        assert!(app.next_animation_tick.is_some());
        frame.revision = 2;
        frame.items[0].presentation.as_mut().unwrap().status = None;
        app.state.integration_views.replace(&frame, now).unwrap();
        app.sync_animation_timer(now);
        assert!(app.next_animation_tick.is_none());
        frame.revision = 3;
        frame.items[0].presentation.as_mut().unwrap().status = Some(IntegrationViewStatus::Running);
        app.state.integration_views.replace(&frame, now).unwrap();
        app.sync_animation_timer(now + Duration::from_secs(5));
        assert!(app.next_animation_tick.is_none());
    }

    #[test]
    fn interrupted_custom_command_wait_keeps_child_for_retry() {
        let interrupted = std::io::Error::new(std::io::ErrorKind::Interrupted, "test interrupt");

        assert!(retain_custom_command_after_wait(42, Err(interrupted)));
    }

    fn test_app_with_pane() -> (super::super::App, crate::layout::PaneId) {
        let mut app = super::super::App::new(
            &crate::config::Config::default(),
            true,
            None,
            tokio::sync::mpsc::unbounded_channel().1,
            crate::api::EventHub::default(),
        );
        let ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        app.state.workspaces.push(ws);
        app.state.active = Some(0);
        app.state.view.pane_infos.push(crate::layout::PaneInfo {
            id: pane_id,
            rect: ratatui::layout::Rect::new(0, 0, 80, 24),
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
            scrollbar_rect: None,
            borders: ratatui::widgets::Borders::NONE,
            is_focused: true,
        });
        (app, pane_id)
    }

    #[test]
    fn integration_views_expiring_one_source_preserves_other_selection_scroll_and_deadline() {
        use crate::api::schema::ViewOpenParams;
        let now = Instant::now();
        let mut state = crate::app::AppState::test_new();
        state
            .integration_views
            .reconfigure(vec!["alpha".into(), "beta".into()])
            .unwrap();
        for (source, opened_at) in [("alpha", now), ("beta", now + Duration::from_secs(1))] {
            state
                .integration_views
                .open(
                    &ViewOpenParams {
                        source: source.into(),
                        version: 1,
                    },
                    opened_at,
                )
                .unwrap();
        }
        state.sidebar_section_focus = crate::ui::SectionId::Integration("beta".into());
        state.integration_view_scrolls.insert("beta".into(), 9);
        state.sync_annotation_deadline(now);
        let mut app = crate::app::test_support::app_from_state(state);
        assert!(app.expire_due_annotations(now + Duration::from_secs(5)));
        assert_eq!(
            app.state.sidebar_section_focus,
            crate::ui::SectionId::Integration("beta".into())
        );
        assert_eq!(app.state.integration_view_scrolls["beta"], 9);
        assert_eq!(
            app.state.next_annotation_deadline,
            Some(now + Duration::from_secs(6))
        );
        let sources = app
            .state
            .integration_views
            .descriptor(now + Duration::from_secs(5))
            .sources;
        assert!(sources[0].epoch.is_none());
        assert!(sources[1].epoch.is_some());
    }

    #[test]
    fn integration_views_quiet_expiry_clears_lease_and_consumes_deadline_once() {
        use crate::api::schema::{IntegrationViewItem, ViewOpenParams, ViewReplaceParams};
        let mut state = crate::app::AppState::test_new();
        state
            .integration_views
            .reconfigure(vec!["test.source".into()])
            .unwrap();
        let now = Instant::now();
        let owner = state
            .integration_views
            .open(
                &ViewOpenParams {
                    source: "test.source".into(),
                    version: 1,
                },
                now,
            )
            .unwrap();
        state
            .integration_views
            .replace(
                &ViewReplaceParams {
                    source: "test.source".into(),
                    lease: owner.lease,
                    epoch: owner.epoch,
                    revision: 1,
                    items: vec![IntegrationViewItem {
                        terminal_target: None,
                        information: None,
                        id: "item".into(),
                        label: "external declaration".into(),
                        detail: String::new(),
                        presentation: None,
                    }],
                },
                now,
            )
            .unwrap();
        state.sync_annotation_deadline(now);
        let deadline = now + Duration::from_secs(5);
        assert_eq!(state.next_annotation_deadline, Some(deadline));
        let mut app = crate::app::test_support::app_from_state(state);
        assert!(!app.expire_due_annotations(deadline - Duration::from_nanos(1)));
        assert!(app.expire_due_annotations(deadline));
        assert!(app
            .state
            .integration_views
            .project("test.source", deadline)
            .is_none());
        assert_eq!(
            app.state.integration_views.configured_sources(),
            &["test.source".to_owned()]
        );
        assert!(app.state.integration_views.descriptor(deadline).sources[0]
            .epoch
            .is_none());
        assert!(app.state.next_annotation_deadline.is_none());
        assert!(!app.expire_due_annotations(deadline + Duration::from_secs(1)));
        assert_eq!(app.terminal_runtimes.len(), 0);
    }

    #[test]
    fn integration_views_outer_dispatch_never_bootstraps_a_workspace() {
        use serde_json::{json, Value};
        let mut state = crate::app::AppState::test_new();
        state.mode = crate::app::Mode::Navigate;
        // Defensive tripwire if the dispatcher exemption ever regresses.
        state.default_shell = "\0external-view-must-not-spawn".into();
        state
            .integration_views
            .reconfigure(vec!["test.source".into()])
            .unwrap();
        let mut app = crate::app::test_support::app_from_state(state);
        let dispatch = |app: &mut App, method: &str, params: Value| -> Value {
            let request = serde_json::from_value(json!({
                "id": "outer-view", "method": method, "params": params
            }))
            .unwrap();
            let (respond_to, response) = std::sync::mpsc::channel();
            app.handle_api_request_message(crate::api::ApiRequestMessage {
                request,
                respond_to,
                response_write_complete: None,
            });
            let result = serde_json::from_str(&response.try_recv().unwrap()).unwrap();
            assert!(app.state.workspaces.is_empty());
            assert!(app.state.terminals.is_empty());
            assert_eq!(app.terminal_runtimes.len(), 0);
            result
        };
        let opened = dispatch(
            &mut app,
            "integration.view.open",
            json!({"source":"test.source","version":1}),
        );
        assert_eq!(opened["result"]["type"], "view_opened");
        let owner = json!({"source":"test.source", "lease":opened["result"]["lease"],
            "epoch":opened["result"]["epoch"]});
        let mut frame = owner.clone();
        frame["revision"] = json!(1);
        frame["items"] = json!([]);
        assert_eq!(
            dispatch(&mut app, "integration.view.replace", frame)["result"]["type"],
            "view_replaced"
        );
        assert_eq!(
            dispatch(&mut app, "integration.view.poll", owner.clone())["result"]["type"],
            "view_intents"
        );
        assert_eq!(
            dispatch(&mut app, "integration.view.close", owner.clone())["result"]["type"],
            "view_closed"
        );
        assert_eq!(
            dispatch(&mut app, "integration.view.poll", owner)["error"]["code"],
            "integration_view_lease_invalid_or_expired"
        );
    }

    #[test]
    fn integration_views_expiring_poll_requests_repaint_without_creating_workspace() {
        use crate::api::schema::{Method, Request, ViewOpenParams, ViewOwnerParams};
        let mut state = crate::app::AppState::test_new();
        state
            .integration_views
            .reconfigure(vec!["test.source".into()])
            .unwrap();
        let old = Instant::now() - Duration::from_secs(6);
        let opened = state
            .integration_views
            .open(
                &ViewOpenParams {
                    source: "test.source".into(),
                    version: 1,
                },
                old,
            )
            .unwrap();
        let request = Request {
            id: "expired-poll".into(),
            method: Method::ViewPoll(ViewOwnerParams {
                source: "test.source".into(),
                lease: opened.lease,
                epoch: opened.epoch,
            }),
        };
        assert!(crate::api::request_changes_ui(&request));
        let mut app = crate::app::test_support::app_from_state(state);
        let result: serde_json::Value =
            serde_json::from_str(&app.handle_api_request(request)).unwrap();
        assert_eq!(
            result["error"]["code"],
            "integration_view_lease_invalid_or_expired"
        );
        assert!(app.state.next_annotation_deadline.is_none());
        assert!(app.state.workspaces.is_empty());
        assert_eq!(app.terminal_runtimes.len(), 0);
    }

    #[test]
    fn annotations_quiet_expiry_repaints_once_without_busy_loop() {
        for absolute in [false, true] {
            check_annotations_quiet_expiry(absolute);
        }
    }

    fn check_annotations_quiet_expiry(absolute: bool) {
        let (mut app, pane) = test_app_with_pane();
        app.state.ensure_test_terminals();
        let id = app.state.terminal_id_for_pane(0, pane).unwrap();
        let now = Instant::now();
        let ttl = if absolute {
            std::time::Duration::from_nanos(500)
        } else {
            std::time::Duration::from_millis(1)
        };
        app.state
            .annotations
            .reconfigure(vec!["build".into()])
            .unwrap();
        let epoch = app.state.annotations.epoch().to_owned();
        if absolute {
            // A source ceiling may be below the minimum request TTL.
            app.state
                .annotations
                .replace_with_timing(
                    &epoch,
                    "build",
                    id.clone(),
                    1,
                    Some("busy".into()),
                    std::time::Duration::from_secs(300),
                    || Ok((now, now + ttl)),
                )
                .unwrap();
        } else {
            app.state
                .annotations
                .replace(
                    &epoch,
                    "build",
                    id.clone(),
                    1,
                    Some("busy".into()),
                    ttl,
                    now,
                )
                .unwrap();
        }
        app.state.sync_annotation_deadline(now);
        assert_eq!(
            app.next_headless_loop_deadline_with_git_refresh(now, false, false),
            Some(now + ttl)
        );
        assert!(!app.expire_due_annotations(now));
        assert!(app.handle_scheduled_tasks(now + ttl, true));
        assert_eq!(app.state.annotations.project(&id, now + ttl), None);
        assert_eq!(app.state.next_annotation_deadline, None);
        assert!(!app.expire_due_annotations(now + ttl));
        assert_ne!(
            app.next_headless_loop_deadline_with_git_refresh(now + ttl, false, false),
            Some(now + ttl)
        );
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn annotations_terminal_deletion_reclaims_capacity_through_lifecycle_cleanup() {
        let mut state = crate::app::AppState::test_new();
        state.workspaces = (0..65)
            .map(|index| Workspace::test_new(&format!("shell-{index}")))
            .collect();
        state.active = Some(0);
        state.ensure_test_terminals();
        state.annotations.reconfigure(vec!["build".into()]).unwrap();
        let epoch = state.annotations.epoch().to_owned();
        let ids: Vec<_> = state
            .workspaces
            .iter()
            .map(|ws| ws.terminal_id(ws.tabs[0].root_pane).unwrap().clone())
            .collect();
        let now = Instant::now();
        let ttl = std::time::Duration::from_millis(1);
        for id in &ids[..64] {
            state
                .annotations
                .replace(&epoch, "build", id.clone(), 1, None, ttl, now)
                .unwrap();
        }
        assert_eq!(
            state
                .annotations
                .replace(&epoch, "build", ids[64].clone(), 1, None, ttl, now + ttl),
            Err(crate::annotations::Error::Capacity)
        );
        state.assert_invariants_for_test();
        state.workspaces.remove(0);
        state.remove_unattached_terminal_ids([ids[0].clone()]);
        assert!(!state.terminals.contains_key(&ids[0]));
        assert!(state.terminal_runtime_shutdowns.contains(&ids[0]));
        state
            .annotations
            .replace(
                &epoch,
                "build",
                ids[64].clone(),
                1,
                Some("ready".into()),
                ttl,
                now + ttl,
            )
            .unwrap();
        assert_eq!(
            state.annotations.project(&ids[64], now + ttl),
            Some("ready")
        );
        assert_eq!(state.annotations.epoch(), epoch);
        state.assert_invariants_for_test();
    }

    #[test]
    fn annotations_live_reload_preserves_same_and_invalid_resets_changed_order() {
        let (mut app, pane) = test_app_with_pane();
        app.state.ensure_test_terminals();
        let id = app.state.terminal_id_for_pane(0, pane).unwrap();
        let mut config = crate::config::Config::default();
        config.annotations.sources = vec!["build".into(), "tests".into()];
        app.apply_live_config(&config, &[], &[], false);
        let epoch = app.state.annotations.epoch().to_owned();
        let now = Instant::now();
        app.state
            .annotations
            .replace(
                &epoch,
                "build",
                id.clone(),
                1,
                Some("ready".into()),
                std::time::Duration::from_secs(300),
                now,
            )
            .unwrap();
        app.state.sync_annotation_deadline(now);
        app.apply_live_config(&config, &[], &[], false);
        assert_eq!(app.state.annotations.epoch(), epoch);
        assert_eq!(app.state.annotations.project(&id, now), Some("ready"));
        config.annotations.sources = vec!["build".into(), "build".into()];
        let report = app.apply_live_config(&config, &[], &[], false);
        assert!(!report.diagnostics.is_empty());
        assert_eq!(app.state.annotations.epoch(), epoch);
        assert_eq!(app.state.annotations.project(&id, now), Some("ready"));
        config.annotations.sources = vec!["tests".into(), "build".into()];
        app.apply_live_config(&config, &[], &[], false);
        assert_ne!(app.state.annotations.epoch(), epoch);
        assert_eq!(app.state.annotations.project(&id, now), None);
        assert_eq!(app.state.next_annotation_deadline, None);
        config.annotations.sources.clear();
        app.apply_live_config(&config, &[], &[], false);
        assert!(app.state.annotations.sources().is_empty());
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn annotations_invalid_startup_is_disabled_with_diagnostic() {
        let mut config = crate::config::Config::default();
        config.annotations.sources = vec!["invalid source".into()];
        assert!(config
            .collect_diagnostics()
            .iter()
            .any(|value| value.contains("annotations.sources")));
        let app = super::super::App::new(
            &config,
            true,
            None,
            tokio::sync::mpsc::unbounded_channel().1,
            crate::api::EventHub::default(),
        );
        assert!(app.state.annotations.sources().is_empty());
        assert_eq!(app.state.next_annotation_deadline, None);
    }

    #[test]
    fn tick_selection_autoscroll_stops_when_metrics_unavailable() {
        // Without a runtime, pane_scroll_metrics returns None.
        // Fail-closed: stop autoscroll instead of rescheduling forever.
        let (mut app, pane_id) = test_app_with_pane();
        let now = Instant::now();
        let mut sel = crate::selection::Selection::anchor(pane_id, 0, 0, None);
        // Drag to a different cell so it becomes Dragging
        sel.drag(5, 5, ratatui::layout::Rect::new(0, 0, 80, 24), None);
        app.state.selection = Some(sel);
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 5,
            last_mouse_screen_row: 23,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        // Should stop because no runtime metrics available
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }

    #[test]
    fn tick_selection_autoscroll_stops_when_selection_done() {
        let (mut app, pane_id) = test_app_with_pane();
        let now = Instant::now();
        // Create a selection that is already finished (not in progress)
        let mut sel = crate::selection::Selection::anchor(pane_id, 0, 0, None);
        // Drag to a different cell so it becomes visible, then finish
        sel.drag(5, 5, ratatui::layout::Rect::new(0, 0, 80, 24), None);
        sel.finish(); // now it's Done, not in progress
        app.state.selection = Some(sel);
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 0,
            last_mouse_screen_row: 23,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }

    #[test]
    fn tick_selection_autoscroll_stops_when_selection_cleared() {
        let (mut app, _pane_id) = test_app_with_pane();
        let now = Instant::now();
        app.state.selection = None;
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 0,
            last_mouse_screen_row: 23,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }

    #[test]
    fn tick_selection_autoscroll_stops_when_selection_anchored() {
        // Anchored (click, no drag) should not keep the timer running.
        let (mut app, pane_id) = test_app_with_pane();
        let now = Instant::now();
        app.state.selection = Some(crate::selection::Selection::anchor(pane_id, 0, 0, None));
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 0,
            last_mouse_screen_row: 23,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }

    /// Creates an app with a real TerminalRuntime (no PTY) so scroll_metrics
    /// returns meaningful data. Uses test_with_scrollback_bytes.
    fn test_app_with_runtime(
        cols: u16,
        rows: u16,
        bytes: &[u8],
    ) -> (super::super::App, crate::layout::PaneId) {
        let mut app = super::super::App::new(
            &crate::config::Config::default(),
            true,
            None,
            tokio::sync::mpsc::unbounded_channel().1,
            crate::api::EventHub::default(),
        );
        let mut ws = Workspace::test_new("test");
        let pane_id = ws.tabs[0].root_pane;
        let runtime =
            crate::terminal::TerminalRuntime::test_with_scrollback_bytes(cols, rows, 0, bytes);
        ws.tabs[0].runtimes.insert(pane_id, runtime);
        app.state.workspaces.push(ws);
        app.state.active = Some(0);
        app.state.view.pane_infos.push(crate::layout::PaneInfo {
            id: pane_id,
            rect: ratatui::layout::Rect::new(0, 0, cols, rows),
            inner_rect: ratatui::layout::Rect::new(0, 0, cols, rows),
            scrollbar_rect: None,
            borders: ratatui::widgets::Borders::NONE,
            is_focused: true,
        });
        (app, pane_id)
    }

    #[tokio::test]
    async fn tick_selection_autoscroll_stops_at_scrollback_top() {
        // Create a runtime with no scrollback content — we're already at
        // the top (offset_from_bottom == max_offset_from_bottom).
        let (mut app, pane_id) = test_app_with_runtime(80, 24, &[]);
        let now = Instant::now();
        let mut sel = crate::selection::Selection::anchor(pane_id, 5, 5, None);
        sel.drag(0, 0, ratatui::layout::Rect::new(0, 0, 80, 24), None);
        app.state.selection = Some(sel);
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Up,
            last_mouse_screen_col: 0,
            last_mouse_screen_row: 0,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        // At scrollback top, can't scroll further up — should stop
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }

    #[tokio::test]
    async fn tick_selection_autoscroll_stops_at_scrollback_bottom() {
        // Create a runtime with no scrollback content — we're already at
        // the bottom (offset_from_bottom == 0).
        let (mut app, pane_id) = test_app_with_runtime(80, 24, &[]);
        let now = Instant::now();
        let mut sel = crate::selection::Selection::anchor(pane_id, 0, 0, None);
        sel.drag(5, 5, ratatui::layout::Rect::new(0, 0, 80, 24), None);
        app.state.selection = Some(sel);
        app.state.selection_autoscroll = Some(state::SelectionAutoscroll {
            direction: state::SelectionAutoscrollDirection::Down,
            last_mouse_screen_col: 5,
            last_mouse_screen_row: 23,
            inner_rect: ratatui::layout::Rect::new(0, 0, 80, 24),
        });
        app.selection_autoscroll_deadline = Some(now);
        app.tick_selection_autoscroll(now);
        // At scrollback bottom, can't scroll further down — should stop
        assert!(app.state.selection_autoscroll.is_none());
        assert!(app.selection_autoscroll_deadline.is_none());
    }
}
