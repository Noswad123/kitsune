use ratatui::layout::Rect;

use crate::app::state::{AppState, ViewLayout};

use super::ScrollbarClickTarget;

impl AppState {
    pub(super) fn workspace_list_rect(&self) -> Rect {
        let sidebar = self.view.sidebar_rect;
        if sidebar.width <= 1 || sidebar.height == 0 {
            return Rect::default();
        }
        self.spaces_body()
    }

    #[cfg(test)]
    pub(super) fn agent_panel_rect(&self) -> Rect {
        let sidebar = self.view.sidebar_rect;
        if self.sidebar_collapsed || sidebar.width <= 1 || sidebar.height == 0 {
            return Rect::default();
        }
        self.integration_views_area()
    }

    pub(super) fn workspace_list_scrollbar_target_at(
        &self,
        col: u16,
        row: u16,
    ) -> Option<ScrollbarClickTarget> {
        let frame = self.displayed_machine_frame()?;
        if matches!(
            frame.geometry.hit(col, row),
            Some(crate::ui::sidebar::machines::RowKind::Header { .. })
        ) {
            return None;
        }
        let metrics = frame.metrics;
        let track = frame.scrollbar?;
        if col < track.x
            || col >= track.x + track.width
            || row < track.y
            || row >= track.y + track.height
        {
            return None;
        }
        if let Some(grab_row_offset) = crate::ui::scrollbar_thumb_grab_offset(metrics, track, row) {
            Some(ScrollbarClickTarget::Thumb { grab_row_offset })
        } else {
            Some(ScrollbarClickTarget::Track {
                offset_from_bottom: crate::ui::scrollbar_offset_from_row(metrics, track, row),
            })
        }
    }

    pub(super) fn workspace_list_offset_for_drag_row(
        &self,
        row: u16,
        grab_row_offset: u16,
    ) -> Option<usize> {
        let frame = self.displayed_machine_frame()?;
        let metrics = frame.metrics;
        let track = frame.scrollbar?;
        Some(crate::ui::scrollbar_offset_from_drag_row(
            metrics,
            track,
            row,
            grab_row_offset,
        ))
    }

    pub(super) fn set_workspace_list_offset_from_bottom(&mut self, offset_from_bottom: usize) {
        self.integration_views_displayed = None;
        let area = self.workspace_list_rect();
        let metrics = crate::ui::workspace_list_scroll_metrics(self, area);
        self.workspace_scroll = metrics
            .max_offset_from_bottom
            .saturating_sub(offset_from_bottom);
        self.workspace_scroll = crate::ui::normalized_workspace_scroll(
            self,
            self.view.sidebar_rect,
            self.workspace_scroll,
        );
    }

    pub(super) fn scroll_workspace_list(&mut self, delta: i16) {
        self.integration_views_displayed = None;
        if delta.is_negative() {
            self.workspace_scroll = self
                .workspace_scroll
                .saturating_sub(delta.unsigned_abs() as usize);
            self.workspace_scroll = crate::ui::normalized_workspace_scroll(
                self,
                self.view.sidebar_rect,
                self.workspace_scroll,
            );
            return;
        }

        let area = self.workspace_list_rect();
        let metrics = crate::ui::workspace_list_scroll_metrics(self, area);
        self.workspace_scroll = self
            .workspace_scroll
            .saturating_add(delta as usize)
            .min(metrics.max_offset_from_bottom);
        self.workspace_scroll = crate::ui::normalized_workspace_scroll(
            self,
            self.view.sidebar_rect,
            self.workspace_scroll,
        );
    }

    pub(super) fn agent_panel_scrollbar_target_at(
        &self,
        _col: u16,
        _row: u16,
    ) -> Option<ScrollbarClickTarget> {
        None
    }

    pub(super) fn agent_panel_offset_for_drag_row(
        &self,
        _row: u16,
        _grab_row_offset: u16,
    ) -> Option<usize> {
        None
    }

    pub(super) fn set_agent_panel_offset_from_bottom(&mut self, _offset_from_bottom: usize) {}

    #[cfg(test)]
    pub(crate) fn sidebar_footer_rect(&self) -> Rect {
        self.sidebar_sections.toggle
    }

    pub(crate) fn sidebar_new_button_rect(&self) -> Rect {
        let row = self
            .view
            .machine_geometry
            .rows
            .iter()
            .find(|r| {
                matches!(
                    &r.row.kind,
                    crate::ui::sidebar::machines::RowKind::Header {
                        runtime: crate::ui::sidebar::machines::RuntimeId::Local,
                        ..
                    }
                )
            })
            .map_or(Rect::default(), |r| r.rect);
        if row == Rect::default() {
            return Rect::default();
        }

        if row.width < 8 || self.sidebar_collapsed {
            return Rect::default();
        }
        let width = 3;
        let x = row.x + row.width.saturating_sub(width);
        Rect::new(x, row.y, width, row.height)
    }

    pub(crate) fn global_launcher_rect(&self) -> Rect {
        if self.view.layout == ViewLayout::Mobile {
            return self.view.mobile_menu_hit_area;
        }

        let row = self.sidebar_sections.menu;
        if row == Rect::default() {
            return Rect::default();
        }

        let width = if self.global_menu_attention_badge_visible() {
            8
        } else {
            6
        }
        .min(row.width.max(1));
        Rect::new(row.x, row.y, width, row.height)
    }

    pub(crate) fn global_menu_labels(&self) -> Vec<&'static str> {
        let mut labels = vec!["keybinds", "reload config"];
        if !self.managed_active() {
            labels.insert(0, "settings");
        }
        if !self.embedded_app {
            labels.push("connect machine");
            if self.managed_active() {
                labels.extend(["disconnect machine", "return to Local"]);
            }
        }
        if self.latest_release_notes_available && !self.managed_active() {
            labels.push("what's new");
        }
        labels.push("detach");
        labels
    }

    pub(crate) fn global_menu_rect(&self) -> Rect {
        let screen = self.screen_rect();
        let launcher = self.global_launcher_rect();
        let labels = self.global_menu_labels();
        let content_width = labels
            .iter()
            .map(|label| {
                let badge_width = if self.global_menu_item_has_badge(label) {
                    2
                } else {
                    0
                };
                label.chars().count() as u16 + badge_width
            })
            .max()
            .unwrap_or(8)
            .saturating_add(2);
        let menu_w = content_width.saturating_add(2).min(screen.width.max(1));
        let menu_h = (labels.len() as u16 + 2).min(screen.height.max(1));
        let max_x = screen.x + screen.width.saturating_sub(menu_w);
        let desired_x = launcher.x + launcher.width.saturating_sub(menu_w);
        let x = desired_x.min(max_x);
        let y = launcher
            .y
            .saturating_sub(menu_h)
            .max(screen.y)
            .min(screen.bottom().saturating_sub(menu_h));
        Rect::new(x, y, menu_w, menu_h)
    }

    pub(super) fn on_sidebar_divider(&self, col: u16, row: u16) -> bool {
        if self.sidebar_collapsed {
            return false;
        }
        let sidebar = self.view.sidebar_rect;
        let toggle = crate::ui::expanded_sidebar_toggle_rect(sidebar);
        let on_toggle = toggle.width > 0
            && col >= toggle.x
            && col < toggle.x + toggle.width
            && row >= toggle.y
            && row < toggle.y + toggle.height;
        sidebar.width > 0
            && !on_toggle
            && col == sidebar.x + sidebar.width.saturating_sub(1)
            && row >= sidebar.y
            && row < sidebar.y + sidebar.height
    }

    pub(super) fn on_sidebar_toggle(&self, col: u16, row: u16) -> bool {
        let rect = if self.sidebar_collapsed {
            crate::ui::collapsed_sidebar_toggle_rect(self.view.sidebar_rect)
        } else {
            crate::ui::expanded_sidebar_toggle_rect(self.view.sidebar_rect)
        };
        rect.width > 0
            && col >= rect.x
            && col < rect.x + rect.width
            && row >= rect.y
            && row < rect.y + rect.height
    }

    pub(super) fn set_manual_sidebar_width(&mut self, divider_col: u16) {
        self.integration_views_displayed = None;
        let sidebar = self.view.sidebar_rect;
        let width = divider_col.saturating_sub(sidebar.x).saturating_add(1);
        self.sidebar_width = width.clamp(self.sidebar_min_width, self.sidebar_max_width);
        self.sidebar_width_source = crate::app::state::SidebarWidthSource::Manual;
        self.mark_session_dirty();
    }

    pub(super) fn workspace_at_row(&self, row: u16) -> Option<usize> {
        let frame = self.displayed_machine_frame()?;
        let body = frame.native;
        if body.width == 0 || row < body.y || row >= body.bottom() {
            return None;
        }

        let hit = frame
            .geometry
            .rows
            .iter()
            .find(|r| row >= r.rect.y && row < r.rect.bottom())?;
        let crate::ui::sidebar::machines::RowKind::Workspace { intent, .. } = &hit.row.kind else {
            return None;
        };
        crate::ui::sidebar::machines::actionable_local(self, intent)
    }

    #[cfg(test)]
    pub(super) fn collapsed_agent_detail_target_at(
        &self,
        _row: u16,
    ) -> Option<(usize, usize, crate::layout::PaneId)> {
        None
    }

    #[cfg(test)]
    pub(super) fn workspace_drop_index_at_row(
        &self,
        row: u16,
        source_ws_idx: usize,
    ) -> Option<usize> {
        self.workspace_drop_index_at(self.displayed_machine_frame()?.native.x, row, source_ws_idx)
    }

    pub(super) fn workspace_drop_index_at(
        &self,
        col: u16,
        row: u16,
        source_ws_idx: usize,
    ) -> Option<usize> {
        let frame = self.displayed_machine_frame()?;
        let area = frame.native;
        if !area.contains(ratatui::layout::Position::new(col, row)) {
            return None;
        }
        if !frame.geometry.local_drop_row(row) {
            return None;
        }

        // Choose the displayed destination before resolving its identity. A
        // deleted destination must not fall through to the nearest live card.
        let target_area = frame.geometry.rows.iter().filter(|area|
            matches!(&area.row.kind, crate::ui::sidebar::machines::RowKind::Workspace { intent, .. } if intent.target.runtime == crate::ui::sidebar::machines::RuntimeId::Local))
            .min_by_key(|area| area.rect.y.saturating_sub(row).max(row.saturating_sub(area.rect.bottom().saturating_sub(1))))?;
        if col < target_area.rect.x || col >= target_area.rect.right() {
            return None;
        }
        let crate::ui::sidebar::machines::RowKind::Workspace { intent, .. } = &target_area.row.kind
        else {
            return None;
        };
        let target_idx = crate::ui::sidebar::machines::actionable_local(self, intent)?;
        let target = crate::app::state::WorkspaceCardArea {
            ws_idx: target_idx,
            rect: target_area.rect,
            indented: false,
        };
        if self
            .workspaces
            .get(source_ws_idx)?
            .worktree_space()
            .is_some()
        {
            return None;
        }
        if target.ws_idx == source_ws_idx {
            return None;
        }
        let entries = crate::ui::workspace_list_entries(self);
        let source = entries.iter().position(|entry| matches!(entry, crate::ui::WorkspaceListEntry::Workspace { ws_idx, .. } if *ws_idx == source_ws_idx))?;
        let target_index = entries.iter().position(|entry| matches!(entry, crate::ui::WorkspaceListEntry::Workspace { ws_idx, .. } if *ws_idx == target.ws_idx))?;
        let mut start = target_index;
        while start > 0
            && matches!(
                entries[start],
                crate::ui::WorkspaceListEntry::Workspace { indented: true, .. }
            )
        {
            start -= 1;
        }
        let mut end = start + 1;
        while matches!(
            entries.get(end),
            Some(crate::ui::WorkspaceListEntry::Workspace { indented: true, .. })
        ) {
            end += 1;
        }
        // A one-row card has no separate before/after mouse cells. Direction
        // supplies that distinction; groups are one indivisible target block.
        let boundary = if source > target_index && row < target.rect.bottom() {
            start
        } else {
            end
        };
        Some(match entries.get(boundary) {
            Some(crate::ui::WorkspaceListEntry::Workspace { ws_idx, .. }) => *ws_idx,
            None => self.workspaces.len(),
        })
    }

    pub(super) fn on_agent_panel_sort_toggle(&self, _col: u16, _row: u16) -> bool {
        false
    }

    pub(super) fn agent_detail_target_at(
        &self,
        _row: u16,
    ) -> Option<(usize, usize, crate::layout::PaneId)> {
        None
    }
}

#[cfg(test)]
mod integration_views_sidebar {
    use crate::{
        api::schema::{IntegrationViewItem, ViewOpenParams, ViewOwnerParams, ViewReplaceParams},
        app::{AppState, Mode},
        workspace::Workspace,
    };
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{backend::TestBackend, layout::Rect, Terminal};
    use std::time::Instant;

    fn fixture(now: Instant) -> (crate::app::App, ViewOwnerParams) {
        let mut state = AppState::test_new();
        state.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        state.ensure_test_terminals();
        for terminal in state.terminals.values_mut() {
            terminal.set_fallback_agent_for_test(Some(crate::detect::Agent::Pi));
        }
        state.active = Some(0);
        state.mode = Mode::Terminal;
        state.mouse_capture = true;
        state.integration_views =
            crate::integration_views::IntegrationViewsState::new(vec!["test.source".into()]);
        let opened = state
            .integration_views
            .open(
                &ViewOpenParams {
                    source: "test.source".into(),
                    version: 1,
                },
                now,
            )
            .unwrap();
        let owner = ViewOwnerParams {
            source: "test.source".into(),
            lease: opened.lease,
            epoch: opened.epoch,
        };
        state
            .integration_views
            .replace(
                &ViewReplaceParams {
                    source: owner.source.clone(),
                    lease: owner.lease.clone(),
                    epoch: owner.epoch.clone(),
                    revision: 1,
                    items: (0..128)
                        .map(|i| IntegrationViewItem {
                            terminal_target: None,
                            information: None,
                            id: format!("opaque-{i}"),
                            label: format!("label {i}"),
                            detail: "detail".into(),
                            presentation: None,
                        })
                        .collect(),
                },
                now,
            )
            .unwrap();
        let mut app = crate::app::test_support::app_from_state(state);
        draw(&mut app, now);
        (app, owner)
    }

    fn draw(app: &mut crate::app::App, now: Instant) {
        crate::ui::compute_view(&mut app.state, Rect::new(0, 0, 106, 30));
        app.state.compute_integration_views_snapshot(now);
        let mut terminal = Terminal::new(TestBackend::new(106, 30)).unwrap();
        terminal
            .draw(|frame| {
                crate::ui::render_with_runtime_registry(&app.state, &app.terminal_runtimes, frame)
            })
            .unwrap();
        app.state.commit_integration_views_render();
    }

    fn mouse(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn integration_views_sidebar_keyboard_toggle_roundtrip_requires_new_draw() {
        use super::super::navigate::{ActionContext, NavigateAction};
        let now = Instant::now();
        let (mut app, owner) = fixture(now);
        let body = app
            .state
            .sidebar_sections
            .body(&crate::ui::SectionId::Integration(owner.source.clone()));
        for _ in 0..2 {
            app.execute_tui_navigate_action(NavigateAction::ToggleSidebar, ActionContext::Prefix);
        }
        assert!(!app.state.sidebar_collapsed);
        assert!(app.state.integration_views_displayed.is_none());
        assert!(!app.state.activate_integration_view_at(body.x, body.y, now));
        draw(&mut app, now);
        assert!(app.state.activate_integration_view_at(body.x, body.y, now));
    }

    #[test]
    fn integration_views_sidebar_global_rows_and_collapsed_spaces_never_fall_through() {
        let now = Instant::now();
        let (mut app, owner) = fixture(now);
        app.state.mode = Mode::Navigate;
        let before = (
            app.state.workspace_scroll,
            app.state.selected,
            app.state.active,
        );
        for row in [
            app.state.sidebar_sections.menu.y,
            app.state.sidebar_sections.toggle.y,
        ] {
            app.handle_mouse(mouse(MouseEventKind::ScrollDown, 1, row));
            assert_eq!(
                before,
                (
                    app.state.workspace_scroll,
                    app.state.selected,
                    app.state.active
                )
            );
        }
        let card = app.state.view.workspace_card_areas[0].rect;
        let header = app.state.sidebar_sections.sections[0].header;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            header.x,
            header.y,
        ));
        // This intentionally arrives before another compute/draw.
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            card.x,
            card.y,
        ));
        assert!(app.state.workspace_press.is_none());
        assert_eq!(
            before,
            (
                app.state.workspace_scroll,
                app.state.selected,
                app.state.active
            )
        );
        assert!(app
            .state
            .integration_views
            .poll(&owner, now)
            .unwrap()
            .intents
            .is_empty());
    }

    #[test]
    fn integration_views_sidebar_short_panel_mouse_reaches_only_eighth_provider() {
        for height in [1, 3, 8] {
            let now = Instant::now();
            let (mut app, _) = fixture(now);
            let sources = (0..8).map(|i| format!("source{i}")).collect::<Vec<_>>();
            app.state
                .integration_views
                .reconfigure(sources.clone())
                .unwrap();
            let owners = sources
                .iter()
                .map(|source| {
                    let opened = app
                        .state
                        .integration_views
                        .open(
                            &ViewOpenParams {
                                source: source.clone(),
                                version: 1,
                            },
                            now,
                        )
                        .unwrap();
                    let owner = ViewOwnerParams {
                        source: source.clone(),
                        lease: opened.lease,
                        epoch: opened.epoch,
                    };
                    app.state
                        .integration_views
                        .replace(
                            &ViewReplaceParams {
                                source: source.clone(),
                                lease: owner.lease.clone(),
                                epoch: owner.epoch.clone(),
                                revision: 1,
                                items: vec![IntegrationViewItem {
                                    terminal_target: None,
                                    information: None,
                                    id: "same-id".into(),
                                    label: format!("{source} label"),
                                    detail: format!("{source} detail"),
                                    presentation: None,
                                }],
                            },
                            now,
                        )
                        .unwrap();
                    owner
                })
                .collect::<Vec<_>>();
            let draw = |app: &mut crate::app::App| {
                crate::ui::compute_view(&mut app.state, Rect::new(0, 0, 106, height + 2));
                app.state.compute_integration_views_snapshot(now);
                let mut terminal = Terminal::new(TestBackend::new(106, height + 2)).unwrap();
                terminal
                    .draw(|frame| {
                        crate::ui::render_with_runtime_registry(
                            &app.state,
                            &app.terminal_runtimes,
                            frame,
                        )
                    })
                    .unwrap();
                app.state.commit_integration_views_render();
                terminal.backend().buffer().clone()
            };
            draw(&mut app);
            for source in &sources {
                let menu = app.state.sidebar_sections.menu;
                app.handle_mouse(mouse(MouseEventKind::ScrollDown, menu.x, menu.y));
                assert_eq!(
                    app.state.sidebar_section_focus,
                    crate::ui::SectionId::Integration(source.clone())
                );
                assert!(app.state.integration_views_displayed.is_none());
                draw(&mut app);
            }
            // A single usable row deliberately has no body. Keeping the window
            // focus while growing the viewport makes the last peer actionable.
            crate::ui::compute_view(&mut app.state, Rect::new(0, 0, 106, 5));
            app.state.compute_integration_views_snapshot(now);
            let mut terminal = Terminal::new(TestBackend::new(106, 5)).unwrap();
            terminal
                .draw(|frame| {
                    crate::ui::render_with_runtime_registry(
                        &app.state,
                        &app.terminal_runtimes,
                        frame,
                    )
                })
                .unwrap();
            app.state.commit_integration_views_render();
            let buffer = terminal.backend().buffer();
            let area = app
                .state
                .sidebar_sections
                .body(&crate::ui::SectionId::Integration("source7".into()));
            let label = (area.x..area.right())
                .map(|x| buffer[(x, area.y)].symbol())
                .collect::<String>();
            assert!(
                label.contains("source7 label"),
                "height {height}: {label:?}"
            );
            app.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                area.x,
                area.y,
            ));
            for (index, owner) in owners.iter().enumerate() {
                let intents = app
                    .state
                    .integration_views
                    .poll(owner, now)
                    .unwrap()
                    .intents;
                assert_eq!(
                    intents.len(),
                    usize::from(index == 7),
                    "height {height}, source {index}"
                );
                if index == 7 {
                    assert_eq!(intents[0].item_id, "same-id");
                    assert_eq!(intents[0].epoch, owner.epoch);
                }
            }
        }
    }

    #[test]
    fn integration_views_sidebar_mouse_toggles_independently_then_routes_rows_and_scrolls() {
        let now = Instant::now();
        let (mut app, alpha) = fixture(now);
        app.state
            .integration_views
            .reconfigure(vec!["test.source".into(), "second".into()])
            .unwrap();
        let opened = app
            .state
            .integration_views
            .open(
                &ViewOpenParams {
                    source: "second".into(),
                    version: 1,
                },
                now,
            )
            .unwrap();
        let beta = ViewOwnerParams {
            source: "second".into(),
            lease: opened.lease,
            epoch: opened.epoch,
        };
        app.state
            .integration_views
            .replace(
                &ViewReplaceParams {
                    source: beta.source.clone(),
                    lease: beta.lease.clone(),
                    epoch: beta.epoch.clone(),
                    revision: 4,
                    items: (0..128)
                        .map(|i| IntegrationViewItem {
                            terminal_target: None,
                            information: None,
                            id: format!("opaque-{i}"),
                            label: format!("second {i}"),
                            detail: String::new(),
                            presentation: None,
                        })
                        .collect(),
                },
                now,
            )
            .unwrap();
        draw(&mut app, now);
        let header = app.state.sidebar_sections.sections[2].header;
        let area = app
            .state
            .sidebar_sections
            .body(&crate::ui::SectionId::Integration("second".into()));
        let native = (
            app.state.active,
            app.state.selected,
            app.state.workspaces[0].focused_pane_id(),
        );
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            area.x,
            header.y,
        ));
        assert_eq!(
            app.state.sidebar_section_focus,
            crate::ui::SectionId::Integration("second".into())
        );
        assert!(app.state.integration_views_displayed.is_none());
        assert!(app
            .state
            .integration_views
            .poll(&alpha, now)
            .unwrap()
            .intents
            .is_empty());
        assert!(app
            .state
            .integration_views
            .poll(&beta, now)
            .unwrap()
            .intents
            .is_empty());
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            area.x,
            area.y,
        ));
        assert!(app
            .state
            .integration_views
            .poll(&beta, now)
            .unwrap()
            .intents
            .is_empty());
        draw(&mut app, now);
        let moved_header = app.state.sidebar_sections.sections[2].header;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            moved_header.x,
            moved_header.y,
        ));
        draw(&mut app, now);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            area.x,
            area.y,
        ));
        let intents = app
            .state
            .integration_views
            .poll(&beta, now)
            .unwrap()
            .intents;
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].item_id, "opaque-0");
        assert_eq!(intents[0].revision, 4);
        assert!(app
            .state
            .integration_views
            .poll(&alpha, now)
            .unwrap()
            .intents
            .is_empty());
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, area.x, area.y));
        assert_eq!(app.state.integration_view_scrolls["second"], 1);
        assert_eq!(app.state.integration_view_scrolls["test.source"], 0);
        draw(&mut app, now);
        let alpha_header = app.state.sidebar_sections.sections[1].header;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            alpha_header.x,
            alpha_header.y,
        ));
        assert_eq!(
            app.state.sidebar_section_focus,
            crate::ui::SectionId::Integration("test.source".into())
        );
        assert_eq!(
            native,
            (
                app.state.active,
                app.state.selected,
                app.state.workspaces[0].focused_pane_id()
            )
        );
    }

    #[test]
    fn integration_views_sidebar_mouse_click_queues_intent_without_native_target_changes() {
        let now = Instant::now();
        let (mut app, owner) = fixture(now);
        let area = app
            .state
            .sidebar_sections
            .body(&crate::ui::SectionId::Integration("test.source".into()));
        let before = (
            app.state.active,
            app.state.selected,
            app.state.mode,
            app.state.workspaces[0].focused_pane_id(),
        );
        assert!(app
            .state
            .handle_mouse(
                &mut app.terminal_runtimes,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    area.x + 1,
                    area.y + 1
                )
            )
            .is_none());
        assert_eq!(
            before,
            (
                app.state.active,
                app.state.selected,
                app.state.mode,
                app.state.workspaces[0].focused_pane_id()
            )
        );
        let intents = app
            .state
            .integration_views
            .poll(&owner, now)
            .unwrap()
            .intents;
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].item_id, "opaque-1");
        assert!(app.state.drag.is_none());
        assert!(!app.state.request_new_workspace);
        assert!(!app.state.request_new_tab);
    }

    #[test]
    fn integration_views_sidebar_legacy_lower_targets_sort_scroll_and_drag_are_gated() {
        let now = Instant::now();
        let (mut app, _) = fixture(now);
        let area = app
            .state
            .sidebar_sections
            .body(&crate::ui::SectionId::Integration("test.source".into()));
        assert!(app.state.agent_detail_target_at(area.y + 3).is_none());
        assert!(app
            .state
            .agent_panel_scrollbar_target_at(area.right() - 1, area.y + 3)
            .is_none());
        assert!(app
            .state
            .agent_panel_offset_for_drag_row(area.y + 3, 0)
            .is_none());
        let toggle = crate::ui::agent_panel_toggle_rect(area, app.state.agent_panel_sort);
        assert!(!app.state.on_agent_panel_sort_toggle(toggle.x, toggle.y));
        let sort = app.state.agent_panel_sort;
        app.state.set_agent_panel_offset_from_bottom(10);
        assert_eq!(app.state.agent_panel_scroll, 0);
        assert_eq!(app.state.agent_panel_sort, sort);
        assert!(app
            .state
            .handle_mouse(
                &mut app.terminal_runtimes,
                mouse(MouseEventKind::ScrollDown, area.x + 1, area.y + 3)
            )
            .is_none());
        assert_eq!(app.state.integration_view_scrolls["test.source"], 1);
        assert_eq!(app.state.selected, 0);
        assert!(app.state.integration_views_displayed.is_none());
        app.state.drag = Some(crate::app::state::DragState {
            target: crate::app::state::DragTarget::AgentPanelScrollbar { grab_row_offset: 0 },
        });
        assert!(app
            .state
            .handle_mouse(
                &mut app.terminal_runtimes,
                mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    area.right() - 1,
                    area.bottom() - 1
                )
            )
            .is_none());
        assert_eq!(app.state.agent_panel_scroll, 0);
        app.state.drag = None;
        app.state.sidebar_collapsed = true;
        assert!(app
            .state
            .collapsed_agent_detail_target_at(area.y + 3)
            .is_none());
    }

    #[test]
    fn integration_views_sidebar_collapsed_rows_and_wheel_never_select_native_agents() {
        let now = Instant::now();
        let (mut app, owner) = fixture(now);
        app.state.sidebar_collapsed = true;
        draw(&mut app, now);
        let area = app
            .state
            .sidebar_sections
            .body(&crate::ui::SectionId::Integration("test.source".into()));
        assert!(app
            .state
            .handle_mouse(
                &mut app.terminal_runtimes,
                mouse(MouseEventKind::Down(MouseButton::Left), area.x, area.y)
            )
            .is_none());
        assert_eq!(app.state.active, Some(0));
        assert_eq!(app.state.mode, Mode::Terminal);
        assert_eq!(
            app.state
                .integration_views
                .poll(&owner, now)
                .unwrap()
                .intents[0]
                .item_id,
            "opaque-0"
        );
        assert!(app
            .state
            .handle_mouse(
                &mut app.terminal_runtimes,
                mouse(MouseEventKind::ScrollDown, area.x, area.y)
            )
            .is_none());
        assert_eq!(app.state.integration_view_scrolls["test.source"], 1);
        assert_eq!(app.state.selected, 0);
    }

    #[test]
    fn integration_views_sidebar_builtin_keyboard_agent_actions_are_noops() {
        use super::super::navigate::{ActionContext, NavigateAction};
        let now = Instant::now();
        let (mut app, owner) = fixture(now);
        let before = (
            app.state.active,
            app.state.selected,
            app.state.mode,
            app.state.workspaces[0].focused_pane_id(),
        );
        for action in [
            NavigateAction::FocusAgent(1),
            NavigateAction::NextAgent,
            NavigateAction::PreviousAgent,
        ] {
            app.execute_tui_navigate_action(action, ActionContext::Prefix);
            assert_eq!(
                before,
                (
                    app.state.active,
                    app.state.selected,
                    app.state.mode,
                    app.state.workspaces[0].focused_pane_id()
                )
            );
            super::super::navigate::execute_navigate_action(&mut app.state, action);
            assert_eq!(
                before,
                (
                    app.state.active,
                    app.state.selected,
                    app.state.mode,
                    app.state.workspaces[0].focused_pane_id()
                )
            );
        }
        assert!(app
            .state
            .integration_views
            .poll(&owner, now)
            .unwrap()
            .intents
            .is_empty());
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::{backend::TestBackend, layout::Rect, Terminal};

    use super::super::{
        app_for_mouse_test, capture_snapshot, display_mouse_test_view as display, mouse,
        unique_temp_path,
    };
    use crate::{
        app::state::{AgentPanelSort, DragTarget, Mode},
        config::SidebarCollapsedModeConfig,
        detect::{Agent, AgentState},
        workspace::Workspace,
    };

    fn machine_app() -> crate::app::App {
        use crate::ui::sidebar::machines::{self, RuntimeId};
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("local")];
        app.state.active = Some(0);
        app.state.selected = 0;
        for endpoint in ["one", "two"] {
            let mut inventory = machines::local_inventory(&app.state, false);
            inventory.runtime = RuntimeId::Remote {
                endpoint: endpoint.into(),
                session: "session".into(),
                incarnation: "boot".into(),
            };
            inventory.generation = 7;
            inventory.label = endpoint.into();
            app.state
                .machine_presentation
                .expanded
                .insert(inventory.runtime.clone());
            app.state.machine_inventories.push(inventory);
        }
        app
    }

    #[test]
    fn undisplayed_inventory_changes_never_reinterpret_foreign_clicks_context_or_drop_release() {
        use crate::ui::sidebar::machines::{ConnectionStatus, RowKind, RuntimeId};
        for status in [ConnectionStatus::Ready, ConnectionStatus::Disconnected] {
            for drag in [false, true] {
                let mut app = machine_app();
                app.state.machine_inventories[1].status = status.clone();
                let screen = Rect::new(0, 0, 106, 40);
                display(&mut app, screen);
                let source = app.state.view.workspace_card_areas[0].rect;
                let foreign = app
                    .state
                    .displayed_machine_frame()
                    .unwrap()
                    .geometry
                    .rows
                    .iter()
                    .filter(|r| {
                        !matches!(
                            &r.row.kind,
                            RowKind::Header {
                                runtime: RuntimeId::Local,
                                ..
                            } | RowKind::Workspace {
                                intent: crate::ui::sidebar::machines::WorkspaceIntent {
                                    target: crate::ui::sidebar::machines::WorkspaceRef {
                                        runtime: RuntimeId::Local,
                                        ..
                                    },
                                    ..
                                },
                                ..
                            }
                        )
                    })
                    .map(|r| r.rect)
                    .collect::<Vec<_>>();
                if drag {
                    app.handle_mouse(mouse(
                        MouseEventKind::Down(MouseButton::Left),
                        source.x + 2,
                        source.y,
                    ));
                    app.handle_mouse(mouse(
                        MouseEventKind::Drag(MouseButton::Left),
                        foreign[0].x + 2,
                        foreign[0].y,
                    ));
                }
                app.state
                    .workspaces
                    .extend((0..8).map(|n| Workspace::test_new(&format!("appended-{n}"))));
                // This is the pre-input/failed-frame projection, not a successful display.
                crate::ui::compute_view(&mut app.state, screen);
                let original = app
                    .state
                    .workspaces
                    .iter()
                    .map(|ws| ws.id.clone())
                    .collect::<Vec<_>>();
                for rect in &foreign {
                    assert_eq!(app.state.workspace_at_row(rect.y), None);
                    assert_eq!(app.state.workspace_drop_index_at_row(rect.y, 0), None);
                    if !drag {
                        app.handle_mouse(mouse(
                            MouseEventKind::Down(MouseButton::Left),
                            rect.x + 2,
                            rect.y,
                        ));
                    }
                    app.handle_mouse(mouse(
                        MouseEventKind::Up(MouseButton::Left),
                        rect.x + 2,
                        rect.y,
                    ));
                    assert!(app.state.workspace_press.is_none());
                    assert_eq!(app.state.active, Some(0));
                    app.handle_mouse(mouse(
                        MouseEventKind::Down(MouseButton::Right),
                        rect.x + 2,
                        rect.y,
                    ));
                    assert!(app.state.context_menu.is_none());
                }
                assert_eq!(
                    app.state
                        .workspaces
                        .iter()
                        .map(|ws| ws.id.clone())
                        .collect::<Vec<_>>(),
                    original
                );
            }
        }
    }

    #[test]
    fn displayed_local_identity_survives_reorder_and_deleted_drop_target_is_rejected() {
        for delete in [false, true] {
            let mut app = app_for_mouse_test();
            app.state.workspaces = ["a", "b", "c"].map(Workspace::test_new).into();
            app.state.active = Some(0);
            app.state.selected = 0;
            let screen = Rect::new(0, 0, 106, 24);
            display(&mut app, screen);
            let source = app.state.view.workspace_card_areas[0].rect;
            let target = app.state.view.workspace_card_areas[2].rect;
            app.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                source.x + 2,
                source.y,
            ));
            app.handle_mouse(mouse(
                MouseEventKind::Drag(MouseButton::Left),
                target.x + 2,
                target.y,
            ));
            if delete {
                app.state.workspaces.remove(2);
            } else {
                app.state.workspaces.swap(1, 2);
            }
            crate::ui::compute_view(&mut app.state, screen);
            if delete {
                assert_eq!(app.state.workspace_drop_index_at_row(target.y, 0), None);
            }
            app.handle_mouse(mouse(
                MouseEventKind::Up(MouseButton::Left),
                target.x + 2,
                target.y,
            ));
            let order = app
                .state
                .workspaces
                .iter()
                .map(|ws| ws.display_name())
                .collect::<Vec<_>>();
            assert_eq!(
                order,
                if delete {
                    vec!["a", "b"]
                } else {
                    vec!["c", "a", "b"]
                }
            );
        }
    }

    #[test]
    fn workspace_drag_feedback_and_release_reject_columns_outside_displayed_local_surface() {
        for foreign_first in [false, true] {
            for outside in [0, 1] {
                let mut app = machine_app();
                app.state.workspaces.push(Workspace::test_new("target"));
                let screen = Rect::new(0, 0, 106, 40);
                display(&mut app, screen);
                let source = app.state.view.workspace_card_areas[0].rect;
                let target = app.state.view.workspace_card_areas[1].rect;
                let terminal_col = if outside == 0 {
                    app.state.view.terminal_area.x + 2
                } else {
                    target.right()
                };
                let ids = app
                    .state
                    .workspaces
                    .iter()
                    .map(|ws| ws.id.clone())
                    .collect::<Vec<_>>();
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    source.x + 2,
                    source.y,
                ));
                if foreign_first {
                    let foreign = app.state.displayed_machine_frame().unwrap().geometry.rows.iter().find(|r| matches!(&r.row.kind,
                        crate::ui::sidebar::machines::RowKind::Header { runtime, .. } if *runtime != crate::ui::sidebar::machines::RuntimeId::Local)).unwrap().rect;
                    app.handle_mouse(mouse(
                        MouseEventKind::Drag(MouseButton::Left),
                        foreign.x + 2,
                        foreign.y,
                    ));
                } else {
                    app.handle_mouse(mouse(
                        MouseEventKind::Drag(MouseButton::Left),
                        terminal_col,
                        target.y,
                    ));
                }
                assert!(matches!(
                    app.state.drag.as_ref().map(|drag| &drag.target),
                    Some(DragTarget::WorkspaceReorder {
                        insert_idx: None,
                        ..
                    })
                ));
                // No intervening drag event at the release position.
                app.handle_mouse(mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    terminal_col,
                    target.y,
                ));
                assert_eq!(
                    app.state
                        .workspaces
                        .iter()
                        .map(|ws| ws.id.clone())
                        .collect::<Vec<_>>(),
                    ids
                );
                assert!(app.state.drag.is_none());
                assert!(app.state.workspace_press.is_none());
            }
        }
    }

    #[test]
    fn displayed_headers_revalidate_generation_and_local_click_revalidates_exact_id() {
        use crate::ui::sidebar::machines::{RowKind, RuntimeId};
        let mut app = machine_app();
        let screen = Rect::new(0, 0, 106, 40);
        crate::ui::compute_view(&mut app.state, screen);
        let local = app.state.view.workspace_card_areas[0].rect;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            local.x + 2,
            local.y,
        ));
        assert!(
            app.state.workspace_press.is_none(),
            "computed-only geometry is not interactive"
        );
        display(&mut app, screen);
        let header = app.state.displayed_machine_frame().unwrap().geometry.rows.iter().find(|r|
            matches!(&r.row.kind, RowKind::Header { runtime, .. } if *runtime != RuntimeId::Local)).unwrap().rect;
        let expanded = app.state.machine_presentation.expanded.clone();
        app.state.machine_inventories[0].generation += 1;
        app.state.workspaces.push(Workspace::test_new("inserted"));
        crate::ui::compute_view(&mut app.state, screen);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            header.x + 2,
            header.y,
        ));
        assert_eq!(app.state.machine_presentation.expanded, expanded);
        assert!(app.state.workspace_press.is_none());
        let id = app.state.workspaces[0].id.clone();
        app.state.workspaces.swap(0, 1);
        crate::ui::compute_view(&mut app.state, screen);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            local.x + 2,
            local.y,
        ));
        assert_eq!(app.state.workspace_press.as_ref().unwrap().workspace_id, id);
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            local.x + 2,
            local.y,
        ));
        assert_eq!(app.state.workspaces[app.state.active.unwrap()].id, id);
        app.state.workspaces.remove(1);
        app.state.active = Some(0);
        app.state.selected = 0;
        crate::ui::compute_view(&mut app.state, screen);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            local.x + 2,
            local.y,
        ));
        assert!(app.state.workspace_press.is_none());
    }

    #[test]
    fn first_machine_row_wheel_reaches_all_rows_with_one_column_and_preserves_peer_routes() {
        use crate::ui::sidebar::machines::RowKind;
        for peers in [false, true] {
            let mut app = machine_app();
            app.state.sidebar_min_width = 2;
            app.state.sidebar_max_width = 2;
            app.state.sidebar_width = 2;
            if peers {
                app.state
                    .integration_views
                    .reconfigure(vec!["peer".into()])
                    .unwrap();
            }
            let screen = Rect::new(0, 0, 106, if peers { 6 } else { 3 });
            display(&mut app, screen);
            let native = app.state.displayed_machine_frame().unwrap().native;
            assert_eq!(native.width, 1);
            assert!(app
                .state
                .displayed_machine_frame()
                .unwrap()
                .scrollbar
                .is_none());
            let max = app
                .state
                .displayed_machine_frame()
                .unwrap()
                .metrics
                .max_offset_from_bottom;
            let mut reached = std::collections::HashSet::new();
            for scroll in 0..=max {
                let frame = app.state.displayed_machine_frame().unwrap();
                assert!(!frame.geometry.rows.is_empty());
                for row in &frame.geometry.rows {
                    assert_eq!(row.rect.width, 1);
                    let key = match &row.row.kind {
                        RowKind::Header { runtime, .. } => format!("header:{runtime:?}"),
                        RowKind::Workspace { intent, .. } => {
                            assert_eq!(
                                app.state.workspace_at_row(row.rect.y),
                                crate::ui::sidebar::machines::resolve_local(&app.state, intent)
                            );
                            format!("workspace:{:?}", intent.target)
                        }
                        RowKind::Status { .. } => unreachable!(),
                    };
                    reached.insert(key);
                }
                assert_eq!(app.state.workspace_scroll, scroll);
                if scroll < max {
                    app.handle_mouse(mouse(MouseEventKind::ScrollDown, native.x, native.y));
                    assert_eq!(app.state.workspace_scroll, scroll + 1);
                    assert_eq!(app.state.sidebar_section_offset, 0);
                    display(&mut app, screen);
                }
            }
            assert_eq!(reached.len(), 6);
            app.handle_mouse(mouse(MouseEventKind::ScrollUp, native.x, native.y));
            assert_eq!(app.state.workspace_scroll, max - 1);
        }
        let mut app = machine_app();
        app.state
            .integration_views
            .reconfigure((0..8).map(|n| format!("peer{n}")).collect())
            .unwrap();
        let screen = Rect::new(0, 0, 106, 3);
        display(&mut app, screen);
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 0, 0));
        assert_eq!(app.state.sidebar_section_offset, 1);
        display(&mut app, screen);
        let header = app
            .state
            .displayed_machine_frame()
            .unwrap()
            .sections
            .sections[0]
            .header;
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, header.x, header.y));
        assert_eq!(app.state.sidebar_section_offset, 2);
    }

    fn rendered(app: &crate::app::App) -> ratatui::buffer::Buffer {
        let screen = app.state.screen_rect();
        let mut terminal =
            Terminal::new(TestBackend::new(screen.right(), screen.bottom())).unwrap();
        terminal
            .draw(|frame| {
                crate::ui::render_with_runtime_registry(&app.state, &app.terminal_runtimes, frame)
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn packed_workspace_drag_matrix_reaches_every_destination_card_without_leaving_body() {
        for source in 0..3 {
            for target in 0..3 {
                let mut app = app_for_mouse_test();
                app.state.workspaces = ["A", "B", "C"].map(Workspace::test_new).into();
                app.state.ensure_test_terminals();
                app.state.sidebar_spaces.rows =
                    vec![vec![crate::config::SpaceSidebarToken::Workspace]];
                app.state.sidebar_spaces.row_gap = 0;
                app.state
                    .integration_views
                    .reconfigure(vec!["coven".into()])
                    .unwrap();
                app.state.active = Some(1);
                app.state.selected = 2;
                let ids = app
                    .state
                    .workspaces
                    .iter()
                    .map(|ws| ws.id.clone())
                    .collect::<Vec<_>>();
                display(&mut app, Rect::new(0, 0, 106, 12));
                let cards = app.state.view.workspace_card_areas.clone();
                let body = app.state.spaces_body();
                assert_eq!(
                    cards.iter().map(|c| c.rect.y).collect::<Vec<_>>(),
                    vec![body.y + 1, body.y + 2, body.y + 3]
                );
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    cards[source].rect.x + 1,
                    cards[source].rect.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    cards[target].rect.x + 5,
                    cards[target].rect.y,
                ));
                if source != target {
                    let Some(crate::app::state::DragState {
                        target:
                            DragTarget::WorkspaceReorder {
                                insert_idx: Some(insert),
                                ..
                            },
                    }) = app.state.drag.as_ref()
                    else {
                        panic!("missing drag {source}->{target}");
                    };
                    let marker =
                        crate::ui::workspace_drop_indicator_row(&app.state, body, source, *insert)
                            .unwrap();
                    assert_eq!(marker, cards[target].rect.y);
                    assert!(body.contains(ratatui::layout::Position::new(body.x, marker)));
                    let buffer = rendered(&app);
                    assert_eq!(buffer[(body.x, marker)].symbol(), "─");
                }
                app.handle_mouse(mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    cards[target].rect.x + 5,
                    cards[target].rect.y,
                ));
                let mut expected = vec!["A", "B", "C"];
                let moved = expected.remove(source);
                expected.insert(target, moved);
                assert_eq!(
                    app.state
                        .workspaces
                        .iter()
                        .map(|ws| ws.display_name())
                        .collect::<Vec<_>>(),
                    expected,
                    "{source}->{target}"
                );
                assert_eq!(app.state.workspaces[app.state.active.unwrap()].id, ids[1]);
                assert_eq!(app.state.workspaces[app.state.selected].id, ids[2]);
            }
        }
    }

    #[test]
    fn packed_drag_targets_whole_noncontiguous_worktree_group_from_both_directions() {
        for source in [0, 2, 4] {
            for target in [1, 3] {
                let mut app = app_for_mouse_test();
                app.state.workspaces = vec![
                    Workspace::test_new("A"),
                    workspace_with_space("main", "repo"),
                    Workspace::test_new("B"),
                    workspace_with_space("child", "repo"),
                    Workspace::test_new("C"),
                ];
                app.state.ensure_test_terminals();
                app.state.sidebar_spaces.rows =
                    vec![vec![crate::config::SpaceSidebarToken::Workspace]];
                app.state.sidebar_spaces.row_gap = 0;
                display(&mut app, Rect::new(0, 0, 106, 16));
                let from = app
                    .state
                    .view
                    .workspace_card_areas
                    .iter()
                    .find(|c| c.ws_idx == source)
                    .unwrap()
                    .rect;
                let to = app
                    .state
                    .view
                    .workspace_card_areas
                    .iter()
                    .find(|c| c.ws_idx == target)
                    .unwrap()
                    .rect;
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    from.x + 1,
                    from.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    to.x + 5,
                    to.y,
                ));
                let Some(crate::app::state::DragState {
                    target:
                        DragTarget::WorkspaceReorder {
                            insert_idx: Some(insert),
                            ..
                        },
                }) = app.state.drag.as_ref()
                else {
                    panic!("missing group drag");
                };
                assert_ne!(*insert, 3, "never insert at an indented child");
                let marker = crate::ui::workspace_drop_indicator_row(
                    &app.state,
                    app.state.spaces_body(),
                    source,
                    *insert,
                )
                .unwrap();
                let expected_edge = app
                    .state
                    .view
                    .workspace_card_areas
                    .iter()
                    .find(|c| c.ws_idx == if source == 0 { 3 } else { 1 })
                    .unwrap()
                    .rect;
                assert_eq!(marker, expected_edge.y);
                app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), to.x + 5, to.y));
                let order = crate::ui::workspace_list_entries(&app.state)
                    .iter()
                    .map(|entry| {
                        let crate::ui::WorkspaceListEntry::Workspace { ws_idx, .. } = entry;
                        app.state.workspaces[*ws_idx].display_name()
                    })
                    .collect::<Vec<_>>();
                let expected = match source {
                    0 => vec!["main", "child", "A", "B", "C"],
                    2 => vec!["A", "B", "main", "child", "C"],
                    _ => vec!["A", "C", "main", "child", "B"],
                };
                assert_eq!(order, expected);
                let group = app
                    .state
                    .workspaces
                    .iter()
                    .filter_map(|ws| {
                        ws.worktree_space().map(|space| {
                            (
                                ws.display_name(),
                                space.key.clone(),
                                space.is_linked_worktree,
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    group,
                    vec![
                        ("main".into(), "repo".into(), false),
                        ("child".into(), "repo".into(), true)
                    ]
                );
            }
        }
    }

    #[test]
    fn compact_inactive_worktree_child_has_visible_identity_before_exact_mouse_focus() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            workspace_with_space("main", "repo"),
            workspace_with_space("child", "repo"),
        ];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.sidebar_collapsed = true;
        display(&mut app, Rect::new(0, 0, 106, 16));
        let buffer = rendered(&app);
        let child = app
            .state
            .view
            .workspace_card_areas
            .iter()
            .find(|c| c.ws_idx == 1)
            .unwrap();
        assert!(child.indented);
        let visual_order = app.state.visible_workspace_order();
        for card in &app.state.view.workspace_card_areas {
            let text = (card.rect.x..card.rect.right())
                .map(|x| buffer[(x, card.rect.y)].symbol())
                .collect::<String>();
            assert!(
                text.contains(
                    &(visual_order
                        .iter()
                        .position(|idx| *idx == card.ws_idx)
                        .unwrap()
                        + 1)
                    .to_string()
                ),
                "blank actionable compact card: {text:?}"
            );
        }
        let target = child.rect;
        assert!(app
            .state
            .spaces_body()
            .contains(ratatui::layout::Position::new(target.x + 1, target.y)));
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            target.x + 1,
            target.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            target.x + 1,
            target.y,
        ));
        assert_eq!(app.state.active, Some(1));
        assert_eq!(app.state.selected, 1);
        assert!(app.state.collapsed_space_keys.is_empty());
    }

    #[test]
    fn compact_numbers_match_numbered_actions_for_group_order_collapse_and_scrolled_viewports() {
        use super::super::navigate::{ActionContext, NavigateAction};
        let screen = Rect::new(0, 0, 106, 7);
        for collapsed in [false, true] {
            for active in [0, 2] {
                for scroll in [0, 3, 5] {
                    let mut app = app_for_mouse_test();
                    app.state.workspaces = vec![
                        workspace_with_space("main", "repo"),
                        Workspace::test_new("normal"),
                        workspace_with_space("child", "repo"),
                    ];
                    app.state
                        .workspaces
                        .extend((4..=9).map(|n| Workspace::test_new(&format!("workspace-{n}"))));
                    app.state.ensure_test_terminals();
                    app.state.sidebar_spaces.rows =
                        vec![vec![crate::config::SpaceSidebarToken::Workspace]];
                    app.state.sidebar_spaces.row_gap = 0;
                    app.state.sidebar_collapsed = true;
                    app.state.active = Some(active);
                    app.state.selected = active;
                    display(&mut app, screen);
                    if collapsed {
                        let parent = app.state.view.workspace_card_areas[0].rect;
                        app.handle_mouse(mouse(
                            MouseEventKind::Down(MouseButton::Left),
                            parent.x,
                            parent.y,
                        ));
                        assert!(app.state.collapsed_space_keys.contains("repo"));
                        assert_eq!(app.state.active, Some(active));
                    }
                    let expected_order = if collapsed && active == 0 {
                        vec![0, 1, 3, 4, 5, 6, 7, 8]
                    } else {
                        vec![0, 2, 1, 3, 4, 5, 6, 7, 8]
                    };
                    app.state.workspace_scroll = scroll;
                    display(&mut app, screen);
                    assert_eq!(app.state.visible_workspace_order(), expected_order);
                    let cards = app.state.view.workspace_card_areas.clone();
                    assert!(!cards.is_empty());
                    if scroll > 0 {
                        assert!(app.state.workspace_scroll > 0);
                    }
                    for card in cards {
                        // Restore the pre-shortcut focus: a collapsed group's
                        // active child is deliberately kept in the visual order.
                        app.state.active = Some(active);
                        app.state.selected = active;
                        app.state.mode = Mode::Terminal;
                        app.state.workspace_scroll = scroll;
                        display(&mut app, screen);
                        assert_eq!(app.state.visible_workspace_order(), expected_order);
                        let number = expected_order
                            .iter()
                            .position(|idx| *idx == card.ws_idx)
                            .unwrap()
                            + 1;
                        assert!(number <= 9);
                        if card.rect.y == app.state.spaces_body().y {
                            assert_eq!(number, app.state.workspace_scroll);
                        }
                        let buffer = rendered(&app);
                        let label = (card.rect.x..card.rect.right())
                            .map(|x| buffer[(x, card.rect.y)].symbol())
                            .collect::<String>();
                        let displayed = label
                            .chars()
                            .filter(char::is_ascii_digit)
                            .collect::<String>()
                            .parse::<usize>()
                            .unwrap();
                        assert_eq!(displayed, number, "collapsed={collapsed}, active={active}, scroll={scroll}, label={label:?}");
                        assert_eq!(
                            app.state.workspace_at_visible_position(displayed - 1),
                            Some(card.ws_idx)
                        );
                        app.execute_tui_navigate_action(
                            NavigateAction::SwitchWorkspace(displayed - 1),
                            ActionContext::Prefix,
                        );
                        assert_eq!(app.state.active, Some(card.ws_idx));
                        assert_eq!(app.state.selected, card.ws_idx);
                        assert!(app.state.sidebar_collapsed);
                    }
                }
            }
        }
    }

    #[test]
    fn compact_visible_menu_opens_bounded_global_menu_but_hidden_has_no_launcher() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_collapsed = true;
        display(&mut app, Rect::new(0, 0, 106, 16));
        let launcher = app.state.global_launcher_rect();
        let buffer = rendered(&app);
        assert_eq!(buffer[(launcher.x, launcher.y)].symbol(), "m");
        assert_eq!(launcher.width, 3);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));
        assert_eq!(app.state.mode, Mode::GlobalMenu);
        let popup = app.state.global_menu_rect();
        let screen = app.state.screen_rect();
        assert!(
            popup.x >= screen.x
                && popup.y >= screen.y
                && popup.right() <= screen.right()
                && popup.bottom() <= screen.bottom()
        );
        app.state.mode = Mode::Terminal;
        app.state.sidebar_collapsed_mode = SidebarCollapsedModeConfig::Hidden;
        display(&mut app, Rect::new(0, 0, 106, 16));
        assert_eq!(app.state.global_launcher_rect(), Rect::default());
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));
        assert_ne!(app.state.mode, Mode::GlobalMenu);
    }

    #[test]
    fn clicking_launcher_opens_global_menu() {
        let mut app = app_for_mouse_test();
        let rect = app.state.global_launcher_rect();

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            rect.x + rect.width.saturating_sub(1),
            rect.y,
        ));

        assert_eq!(app.state.mode, Mode::GlobalMenu);
    }

    #[test]
    fn hovering_global_menu_updates_highlight() {
        let mut app = app_for_mouse_test();
        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        let menu = app.state.global_menu_rect();
        app.handle_mouse(mouse(MouseEventKind::Moved, menu.x + 2, menu.y + 2));

        assert_eq!(app.state.global_menu.highlighted, 1);
    }

    #[test]
    fn clicking_keybinds_menu_item_opens_help() {
        let mut app = app_for_mouse_test();
        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        let menu = app.state.global_menu_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            menu.x + 2,
            menu.y + 2,
        ));

        assert_eq!(app.state.mode, Mode::KeybindHelp);
    }

    #[test]
    fn clicking_settings_menu_item_opens_settings() {
        let mut app = app_for_mouse_test();
        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        let menu = app.state.global_menu_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            menu.x + 2,
            menu.y + 1,
        ));

        assert_eq!(app.state.mode, Mode::Settings);
    }

    #[test]
    fn clicking_reload_config_menu_item_requests_reload() {
        let mut app = app_for_mouse_test();
        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        let menu = app.state.global_menu_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            menu.x + 2,
            menu.y + 3,
        ));

        assert!(app.state.request_reload_config);
        assert_eq!(app.state.mode, Mode::Navigate);
    }

    #[test]
    fn saved_release_notes_menu_surfaces_whats_new_entry() {
        let mut app = app_for_mouse_test();
        app.state.latest_release_notes_available = true;

        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        assert_eq!(
            app.state.global_menu_labels(),
            vec![
                "settings",
                "keybinds",
                "reload config",
                "connect machine",
                "what's new",
                "detach"
            ]
        );
        assert!(!app.state.should_quit);
    }

    #[test]
    fn persistence_mode_menu_surfaces_detach_action() {
        let mut app = app_for_mouse_test();
        app.state.detach_exits = false;

        let launcher = app.state.global_launcher_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            launcher.x,
            launcher.y,
        ));

        assert_eq!(
            app.state.global_menu_labels(),
            vec![
                "settings",
                "keybinds",
                "reload config",
                "connect machine",
                "detach"
            ]
        );

        let menu = app.state.global_menu_rect();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            menu.x + 2,
            menu.y + 5,
        ));

        assert!(app.state.detach_requested);
        assert!(!app.state.should_quit);
        assert_ne!(app.state.mode, Mode::GlobalMenu);
    }

    #[test]
    fn whats_new_remains_in_menu_for_latest_installed_release_notes() {
        let mut app = app_for_mouse_test();
        app.state.latest_release_notes_available = true;

        assert_eq!(
            app.state.global_menu_labels(),
            vec![
                "settings",
                "keybinds",
                "reload config",
                "connect machine",
                "what's new",
                "detach"
            ]
        );
    }

    #[test]
    fn unconfigured_lower_panel_click_does_not_activate_native_tab_or_pane() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        ws.tabs[0].set_custom_name("main".into());
        let first_pane = ws.tabs[0].root_pane;
        let first_tab = ws.test_add_tab(Some("logs"));
        let second_pane = ws.tabs[first_tab].root_pane;
        app.state.workspaces = vec![ws];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        let second_terminal_id = app.state.workspaces[0].tabs[first_tab].panes[&second_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&second_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Claude));
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 16));

        assert_eq!(app.state.workspaces[0].active_tab, 0);
        assert_eq!(app.state.workspaces[0].tabs[0].layout.focused(), first_pane);
        assert_eq!(app.state.mode, Mode::Terminal);
        let snapshot = capture_snapshot(&app.state);
        assert_eq!(snapshot.workspaces[0].active_tab, 0);
        assert_eq!(
            snapshot.workspaces[0].tabs[first_tab].focused,
            Some(second_pane.raw())
        );
    }

    #[test]
    fn legacy_agent_row_heights_do_not_create_native_mouse_targets() {
        let mut app = app_for_mouse_test();
        let first = Workspace::test_new("one");
        let first_pane = first.tabs[0].root_pane;
        let second = Workspace::test_new("two");
        let second_pane = second.tabs[0].root_pane;
        app.state.workspaces = vec![first, second];
        app.state.ensure_test_terminals();
        for (ws_idx, pane_id, agent) in
            [(0, first_pane, Agent::Pi), (1, second_pane, Agent::Claude)]
        {
            let terminal_id = app.state.workspaces[ws_idx].tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.state
                .terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(agent));
        }
        app.state.sidebar_agents.rows = vec![vec![crate::config::AgentSidebarToken::Agent]];
        app.state.sidebar_agents.rows_by_agent.insert(
            "claude".into(),
            vec![
                vec![crate::config::AgentSidebarToken::Agent],
                vec![crate::config::AgentSidebarToken::Workspace],
            ],
        );
        app.state.sidebar_agents.row_gap = 1;
        let detail_area = app.state.agent_panel_rect();
        let metrics = crate::ui::agent_panel_scroll_metrics(&app.state, detail_area);
        let body = crate::ui::agent_panel_body_rect(
            detail_area,
            crate::ui::should_show_scrollbar(metrics),
        );

        assert_eq!(app.state.agent_detail_target_at(body.y), None);
        assert_eq!(app.state.agent_detail_target_at(body.y + 1), None);
        assert_eq!(app.state.agent_detail_target_at(body.y + 3), None);

        app.state.sidebar_agents.row_gap = 0;
        assert_eq!(app.state.agent_detail_target_at(body.y + 1), None);
    }

    #[test]
    fn legacy_agent_filter_and_scroll_do_not_create_native_mouse_targets() {
        let mut app = app_for_mouse_test();
        let first = Workspace::test_new("one");
        let first_pane = first.tabs[0].root_pane;
        let second = Workspace::test_new("two");
        let second_pane = second.tabs[0].root_pane;
        app.state.workspaces = vec![first, second];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        app.state.selected = 0;
        for (ws_idx, pane_id) in [(0, first_pane), (1, second_pane)] {
            let terminal_id = app.state.workspaces[ws_idx].tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.state
                .terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(Agent::Claude));
        }
        app.state.agent_view_override = Some(crate::api::schema::AgentViewSetParams {
            source: "example.views".to_string(),
            label: None,
            filter: Some(crate::api::schema::AgentViewFilter::Eq {
                field: crate::api::schema::AgentViewField::Builtin(
                    crate::api::schema::AgentViewBuiltinField::WorkspaceId,
                ),
                value: crate::api::schema::AgentViewValue::Context {
                    context: crate::api::schema::AgentViewContext::CurrentWorkspaceId,
                },
            }),
            sort: Vec::new(),
        });
        app.state.agent_panel_scroll = 10;
        let detail_area = app.state.agent_panel_rect();
        let body = crate::ui::agent_panel_body_rect(detail_area, false);

        assert_eq!(app.state.agent_detail_target_at(body.y), None);
    }

    #[test]
    fn unconfigured_lower_panel_click_does_not_toggle_native_sort() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("test")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.agent_panel_scroll = 3;

        let detail_area = Rect::new(0, 10, 25, 9);
        let toggle = crate::ui::agent_panel_toggle_rect(detail_area, app.state.agent_panel_sort);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            toggle.x,
            toggle.y,
        ));

        assert_eq!(app.state.agent_panel_sort, AgentPanelSort::Spaces);
        assert_eq!(app.state.agent_panel_scroll, 3);
    }

    #[test]
    fn unconfigured_lower_panel_click_does_not_switch_native_workspace() {
        let mut app = app_for_mouse_test();
        let first = Workspace::test_new("one");
        let first_pane = first.tabs[0].root_pane;

        let second = Workspace::test_new("two");
        let second_pane = second.tabs[0].root_pane;

        app.state.workspaces = vec![first, second];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        let second_terminal_id = app.state.workspaces[1].tabs[0].panes[&second_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&second_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Claude));
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        let detail_area = Rect::new(0, 10, 25, 9);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            detail_area.x + 2,
            detail_area.y + 6,
        ));

        assert_eq!(app.state.active, Some(0));
        assert_eq!(app.state.selected, 0);
        assert_eq!(app.state.workspaces[1].active_tab, 0);
        assert_eq!(
            app.state.workspaces[1].tabs[0].layout.focused(),
            second_pane
        );
    }

    #[test]
    fn unconfigured_lower_panel_wheel_does_not_scroll_native_agents() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let first_pane = ws.tabs[0].root_pane;

        let mut tabs = Vec::new();
        for (tab_name, agent) in [
            ("logs", Agent::Claude),
            ("review", Agent::Codex),
            ("ops", Agent::Gemini),
        ] {
            let tab_idx = ws.test_add_tab(Some(tab_name));
            let pane_id = ws.tabs[tab_idx].root_pane;
            tabs.push((tab_idx, pane_id, agent));
        }

        app.state.workspaces = vec![ws];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        for (tab_idx, pane_id, agent) in tabs {
            let terminal_id = app.state.workspaces[0].tabs[tab_idx].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.state
                .terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(agent));
        }
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;

        let detail_area = app.state.agent_panel_rect();
        assert!(!crate::ui::should_show_scrollbar(
            crate::ui::agent_panel_scroll_metrics(&app.state, detail_area)
        ));

        app.handle_mouse(mouse(
            MouseEventKind::ScrollDown,
            detail_area.x + 1,
            detail_area.y + 4,
        ));

        assert_eq!(app.state.agent_panel_scroll, 0);
        assert!(app.state.integration_view_scrolls.is_empty());
        assert_eq!(app.state.selected, 0);
    }

    #[test]
    fn legacy_scroll_does_not_allow_lower_panel_to_activate_native_tab() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let first_pane = ws.tabs[0].root_pane;
        let second_tab = ws.test_add_tab(Some("logs"));
        let second_pane = ws.tabs[second_tab].root_pane;
        let mut extra_tabs = Vec::new();
        for (tab_name, agent) in [("review", Agent::Codex), ("ops", Agent::Gemini)] {
            let tab_idx = ws.test_add_tab(Some(tab_name));
            let pane_id = ws.tabs[tab_idx].root_pane;
            extra_tabs.push((tab_idx, pane_id, agent));
        }

        app.state.workspaces = vec![ws];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        let second_terminal_id = app.state.workspaces[0].tabs[second_tab].panes[&second_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&second_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Claude));
        for (tab_idx, pane_id, agent) in extra_tabs {
            let terminal_id = app.state.workspaces[0].tabs[tab_idx].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.state
                .terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(agent));
        }
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.sidebar_agents.rows = vec![vec![crate::config::AgentSidebarToken::Agent]];
        app.state.sidebar_agents.rows_by_agent.insert(
            "claude".into(),
            vec![
                vec![crate::config::AgentSidebarToken::Agent],
                vec![crate::config::AgentSidebarToken::Workspace],
            ],
        );
        app.state.agent_panel_scroll = 1;

        let detail_area = app.state.agent_panel_rect();
        let body = crate::ui::agent_panel_body_rect(detail_area, true);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            body.x + 1,
            body.y + 1,
        ));

        assert_eq!(app.state.workspaces[0].active_tab, 0);
        assert_eq!(
            app.state.workspaces[0].tabs[second_tab].layout.focused(),
            second_pane
        );
        assert_eq!(app.state.mode, Mode::Terminal);
    }

    #[test]
    fn unconfigured_collapsed_lower_panel_does_not_activate_native_tab() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        let first_pane = ws.tabs[0].root_pane;
        let second_tab = ws.test_add_tab(Some("logs"));
        let second_pane = ws.tabs[second_tab].root_pane;
        app.state.workspaces = vec![ws];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        let second_terminal_id = app.state.workspaces[0].tabs[second_tab].panes[&second_pane]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&second_terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Claude));
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.sidebar_collapsed = true;
        app.state.view.sidebar_rect = Rect::new(0, 0, 4, 20);
        app.state.view.terminal_area = Rect::new(4, 0, 80, 20);

        let detail_area = Rect::new(0, 10, 3, 9);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            detail_area.x,
            detail_area.y + 1,
        ));

        assert_eq!(app.state.workspaces[0].active_tab, 0);
        assert_eq!(
            app.state.workspaces[0].tabs[1].layout.focused(),
            second_pane
        );
        assert_eq!(app.state.mode, Mode::Terminal);
    }

    #[test]
    fn unconfigured_collapsed_lower_panel_does_not_activate_native_workspace() {
        let mut app = app_for_mouse_test();
        let first = Workspace::test_new("one");
        let first_pane = first.tabs[0].root_pane;
        let second = Workspace::test_new("two");
        let second_pane = second.tabs[0].root_pane;

        app.state.workspaces = vec![first, second];
        app.state.ensure_test_terminals();
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Terminal;
        app.state.sidebar_collapsed = true;
        app.state.agent_panel_sort = AgentPanelSort::Priority;
        app.state.view.sidebar_rect = Rect::new(0, 0, 4, 20);
        app.state.view.terminal_area = Rect::new(4, 0, 80, 20);

        let set_state = |app: &mut crate::app::App, ws_idx: usize, pane_id, state| {
            let terminal_id = app.state.workspaces[ws_idx].tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            let terminal = app.state.terminals.get_mut(&terminal_id).unwrap();
            terminal.set_fallback_agent_for_test(Some(Agent::Claude));
            terminal.state = state;
        };
        set_state(&mut app, 0, first_pane, AgentState::Working);
        set_state(&mut app, 1, second_pane, AgentState::Blocked);

        let detail_area = Rect::new(0, 10, 3, 9);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            detail_area.x,
            detail_area.y,
        ));

        assert_eq!(app.state.active, Some(0));
        assert_eq!(app.state.selected, 0);
        assert_eq!(
            app.state.workspaces[1].tabs[0].layout.focused(),
            second_pane
        );
    }

    #[test]
    fn clicking_collapsed_sidebar_toggle_expands_sidebar() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_collapsed = true;
        app.state.view.sidebar_rect = Rect::new(0, 0, 4, 20);
        app.state.view.terminal_area = Rect::new(4, 0, 80, 20);

        let toggle = crate::ui::collapsed_sidebar_toggle_rect(app.state.view.sidebar_rect);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            toggle.x,
            toggle.y,
        ));

        assert!(!app.state.sidebar_collapsed);
    }

    #[test]
    fn hidden_collapsed_sidebar_has_no_mouse_expand_hotspot() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_collapsed = true;
        app.state.sidebar_collapsed_mode = SidebarCollapsedModeConfig::Hidden;
        app.state.view.sidebar_rect = Rect::new(0, 0, 0, 20);
        app.state.view.terminal_area = Rect::new(0, 0, 80, 20);

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 19));

        assert!(app.state.sidebar_collapsed);
    }

    #[test]
    fn clicking_expanded_sidebar_toggle_collapses_sidebar() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_collapsed = false;
        app.state.view.sidebar_rect = Rect::new(0, 0, 26, 20);
        app.state.view.terminal_area = Rect::new(26, 0, 80, 20);

        let toggle = crate::ui::expanded_sidebar_toggle_rect(app.state.view.sidebar_rect);
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            toggle.x,
            toggle.y,
        ));

        assert!(app.state.sidebar_collapsed);
        assert!(app.state.drag.is_none());
    }

    #[test]
    fn clicking_workspace_switches_on_mouse_up() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("a"), Workspace::test_new("b")];
        app.state.active = Some(0);
        app.state.selected = 0;
        display(&mut app, Rect::new(0, 0, 106, 20));
        let target_row = app.state.view.workspace_card_areas[1].rect.y;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            2,
            target_row,
        ));
        assert_eq!(app.state.active, Some(0));
        assert!(app.state.workspace_press.is_some());

        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2, target_row));
        assert_eq!(app.state.active, Some(1));
        assert_eq!(app.state.selected, 1);
        assert!(app.state.workspace_press.is_none());
        let snapshot = capture_snapshot(&app.state);
        assert_eq!(snapshot.active, Some(1));
        assert_eq!(snapshot.selected, 1);
    }

    #[test]
    fn workspace_press_revalidates_exact_identity_after_reorder_or_deletion() {
        for delete in [false, true] {
            let mut app = app_for_mouse_test();
            app.state.workspaces = vec![
                Workspace::test_new("a"),
                Workspace::test_new("b"),
                Workspace::test_new("c"),
            ];
            app.state.active = Some(0);
            app.state.selected = 0;
            display(&mut app, Rect::new(0, 0, 106, 24));
            let card = app.state.view.workspace_card_areas[1].rect;
            let pressed_id = app.state.workspaces[1].id.clone();
            app.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                card.x + 2,
                card.y,
            ));
            assert_eq!(
                app.state.workspace_press.as_ref().unwrap().workspace_id,
                pressed_id
            );
            if delete {
                app.state.workspaces.remove(1);
            } else {
                app.state.workspaces.swap(1, 2);
            }
            // Leave cached card geometry deliberately stale.
            app.handle_mouse(mouse(
                MouseEventKind::Up(MouseButton::Left),
                card.x + 2,
                card.y,
            ));
            assert_eq!(app.state.active, if delete { Some(0) } else { Some(2) });
            assert!(app.state.workspace_press.is_none());
        }
    }

    #[test]
    fn remote_headers_status_and_workspaces_never_fall_through_to_local_mouse_actions() {
        use crate::ui::sidebar::machines::{self, ConnectionStatus, RowKind, RuntimeId};
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("a"), Workspace::test_new("b")];
        app.state.active = Some(0);
        app.state.selected = 0;
        let local = machines::local_inventory(&app.state, false);
        for endpoint in ["first", "second"] {
            let mut remote = local.clone();
            remote.runtime = RuntimeId::Remote {
                endpoint: endpoint.into(),
                session: "same".into(),
                incarnation: "boot".into(),
            };
            remote.generation = 9;
            remote.active = false;
            for ws in &mut remote.workspaces {
                ws.active = false;
                ws.selected = false;
            }
            app.state
                .machine_presentation
                .expanded
                .insert(remote.runtime.clone());
            app.state.machine_inventories.push(remote);
        }
        display(&mut app, Rect::new(0, 0, 106, 40));
        let source = app.state.view.workspace_card_areas[0].rect;
        let original = app
            .state
            .workspaces
            .iter()
            .map(|ws| ws.id.clone())
            .collect::<Vec<_>>();
        for row in app.state.view.machine_geometry.rows.clone() {
            if matches!(&row.row.kind, RowKind::Workspace { intent, .. } if intent.target.runtime != RuntimeId::Local)
            {
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                assert!(app.state.workspace_press.is_none());
                assert_eq!(app.state.active, Some(0));
                assert_eq!(app.state.workspace_drop_index_at_row(row.rect.y, 0), None);
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    source.x + 2,
                    source.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                assert_eq!(
                    app.state
                        .workspaces
                        .iter()
                        .map(|ws| ws.id.clone())
                        .collect::<Vec<_>>(),
                    original
                );
            }
        }
        app.state.machine_inventories[0].status = ConnectionStatus::Disconnected;
        app.state.machine_inventories[1].status = ConnectionStatus::Unsupported("contract".into());
        display(&mut app, Rect::new(0, 0, 106, 40));
        for row in app.state.view.machine_geometry.rows.clone() {
            if matches!(row.row.kind, RowKind::Status { .. }) {
                app.handle_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                app.handle_mouse(mouse(
                    MouseEventKind::Up(MouseButton::Left),
                    row.rect.x + 2,
                    row.rect.y,
                ));
                assert!(app.state.workspace_press.is_none());
                assert_eq!(app.state.workspace_drop_index_at_row(row.rect.y, 0), None);
            }
        }
        let remote_header = app.state.view.machine_geometry.rows.iter().find(|r|
            matches!(&r.row.kind, RowKind::Header { runtime, .. } if *runtime != RuntimeId::Local)).unwrap().rect;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            remote_header.x + 2,
            remote_header.y,
        ));
        assert_eq!(app.state.active, Some(0));
        assert!(app.state.workspace_press.is_none());
        assert_eq!(app.state.machine_presentation.expanded.len(), 1);
    }

    #[test]
    fn dragging_revalidates_source_id_after_reorder_before_release() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            Workspace::test_new("a"),
            Workspace::test_new("b"),
            Workspace::test_new("c"),
            Workspace::test_new("d"),
        ];
        app.state.active = Some(0);
        app.state.selected = 0;
        display(&mut app, Rect::new(0, 0, 106, 24));
        let source = app.state.view.workspace_card_areas[0].rect;
        let target = app.state.view.workspace_card_areas[3].rect;
        let source_id = app.state.workspaces[0].id.clone();
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            source.x + 2,
            source.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            target.x + 2,
            target.y,
        ));
        app.state.move_workspace(0, 2);
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            target.x + 2,
            target.y,
        ));
        assert_eq!(app.state.workspaces.last().unwrap().id, source_id);
    }

    #[test]
    fn clicking_worktree_parent_row_focuses_workspace_without_toggling() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("main"), Workspace::test_new("issue")];
        for (idx, checkout_path) in ["/repo/kitsune", "/repo/kitsune-issue"]
            .into_iter()
            .enumerate()
        {
            app.state.workspaces[idx].worktree_space =
                Some(crate::workspace::WorktreeSpaceMembership {
                    key: "repo-key".into(),
                    label: "kitsune".into(),
                    repo_root: "/repo/kitsune".into(),
                    checkout_path: checkout_path.into(),
                    is_linked_worktree: idx > 0,
                });
        }
        app.state.active = None;
        app.state.mode = Mode::Terminal;
        display(&mut app, Rect::new(0, 0, 106, 20));
        let parent = app.state.view.workspace_card_areas[0].rect;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            parent.x + 2,
            parent.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            parent.x + 2,
            parent.y,
        ));

        assert_eq!(app.state.active, Some(0));
        assert!(!app.state.collapsed_space_keys.contains("repo-key"));
    }

    #[test]
    fn clicking_worktree_parent_chevron_toggles_group_only() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![Workspace::test_new("main"), Workspace::test_new("issue")];
        for (idx, checkout_path) in ["/repo/kitsune", "/repo/kitsune-issue"]
            .into_iter()
            .enumerate()
        {
            app.state.workspaces[idx].worktree_space =
                Some(crate::workspace::WorktreeSpaceMembership {
                    key: "repo-key".into(),
                    label: "kitsune".into(),
                    repo_root: "/repo/kitsune".into(),
                    checkout_path: checkout_path.into(),
                    is_linked_worktree: idx > 0,
                });
        }
        app.state.active = None;
        app.state.mode = Mode::Terminal;
        display(&mut app, Rect::new(0, 0, 106, 20));
        let parent = app.state.view.workspace_card_areas[0].rect;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            parent.x,
            parent.y,
        ));

        assert_eq!(app.state.active, None);
        assert!(app.state.workspace_press.is_none());
        assert!(app.state.collapsed_space_keys.contains("repo-key"));

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            parent.x,
            parent.y,
        ));

        assert!(!app.state.collapsed_space_keys.contains("repo-key"));
    }

    #[test]
    fn wheel_workspace_selection_follows_grouped_visual_order_without_scrollbar() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            Workspace::test_new("main"),
            Workspace::test_new("normal"),
            Workspace::test_new("issue"),
        ];
        for (idx, checkout_path) in [(0, "/repo/kitsune"), (2, "/repo/kitsune-issue")] {
            app.state.workspaces[idx].worktree_space =
                Some(crate::workspace::WorktreeSpaceMembership {
                    key: "repo-key".into(),
                    label: "kitsune".into(),
                    repo_root: "/repo/kitsune".into(),
                    checkout_path: checkout_path.into(),
                    is_linked_worktree: idx != 0,
                });
        }
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.mode = Mode::Navigate;
        display(&mut app, Rect::new(0, 0, 106, 30));
        let list = app.state.workspace_list_rect();
        assert!(!crate::ui::should_show_scrollbar(
            crate::ui::workspace_list_scroll_metrics(&app.state, list)
        ));

        app.handle_mouse(mouse(MouseEventKind::ScrollDown, list.x + 1, list.y + 1));

        assert_eq!(app.state.selected, 2);
    }

    #[test]
    fn dragging_workspace_reorders_without_changing_identity() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            Workspace::test_new("a"),
            Workspace::test_new("b"),
            Workspace::test_new("c"),
        ];
        app.state.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.state.sidebar_spaces.row_gap = 0;
        let active_id = app.state.workspaces[1].id.clone();
        let selected_id = app.state.workspaces[2].id.clone();
        app.state.active = Some(1);
        app.state.selected = 2;
        display(&mut app, Rect::new(0, 0, 106, 20));
        let packed_boundary_row = app.state.view.workspace_card_areas[1].rect.y;
        assert_eq!(
            app.state
                .workspace_drop_index_at_row(packed_boundary_row, 0),
            Some(2)
        );

        let source_row = app.state.view.workspace_card_areas[1].rect.y;
        let target_row = crate::ui::workspace_drop_indicator_row(
            &app.state,
            app.state.workspace_list_rect(),
            1,
            0,
        )
        .unwrap();

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            2,
            source_row,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            5,
            target_row,
        ));
        assert!(matches!(
            app.state.drag.as_ref().map(|drag| &drag.target),
            Some(DragTarget::WorkspaceReorder {
                source_ws_idx: 1,
                insert_idx: Some(0),
            })
        ));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2, target_row));

        let names: Vec<_> = app
            .state
            .workspaces
            .iter()
            .map(|ws| ws.display_name())
            .collect();
        assert_eq!(names, vec!["b", "a", "c"]);
        assert_eq!(app.state.active, Some(0));
        assert_eq!(app.state.selected, 2);
        assert_eq!(app.state.workspaces[0].id, active_id);
        assert_eq!(app.state.workspaces[2].id, selected_id);
        let snapshot = capture_snapshot(&app.state);
        let captured_names: Vec<_> = snapshot
            .workspaces
            .iter()
            .map(|ws| ws.custom_name.clone().unwrap())
            .collect();
        assert_eq!(captured_names, vec!["b", "a", "c"]);
    }

    #[test]
    fn clicking_tab_scroll_button_reveals_hidden_tabs_without_renaming() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        ws.test_add_tab(Some("logs"));
        ws.test_add_tab(Some("review"));
        ws.test_add_tab(Some("ops"));
        ws.test_add_tab(Some("notes"));
        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        display(&mut app, Rect::new(0, 0, 65, 20));

        let right = app.state.view.tab_scroll_right_hit_area;
        assert!(right.width > 0);

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            right.x + 1,
            right.y,
        ));

        assert_eq!(app.state.tab_scroll, 1);
        assert!(!app.state.tab_scroll_follow_active);
        assert_eq!(app.state.workspaces[0].active_tab, 0);
        assert_eq!(app.state.view.tab_hit_areas[0].width, 0);
        assert!(app.state.workspaces[0].tabs[0].custom_name.is_none());
        assert_eq!(
            app.state.workspaces[0].tabs[1].custom_name.as_deref(),
            Some("logs")
        );
    }

    #[test]
    fn clicking_last_visible_tab_at_right_edge_does_not_overscroll() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        for name in [
            "one", "two", "three", "four", "five", "six", "seven", "eight",
        ] {
            ws.test_add_tab(Some(name));
        }
        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.tab_scroll = usize::MAX;
        app.state.tab_scroll_follow_active = false;
        display(&mut app, Rect::new(0, 0, 65, 20));

        let last_idx = app.state.workspaces[0].tabs.len() - 1;
        let target = app.state.view.tab_hit_areas[last_idx];
        let clamped_scroll = app.state.tab_scroll;
        assert!(target.width > 0, "last tab should already be visible");

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            target.x + 1,
            target.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            target.x + 1,
            target.y,
        ));

        assert_eq!(app.state.workspaces[0].active_tab, last_idx);
        assert_eq!(app.state.tab_scroll, clamped_scroll);
        assert!(app.state.view.tab_hit_areas[last_idx].width > 0);
    }

    #[test]
    fn dragging_tab_reorders_auto_and_custom_names_without_materializing_numbers() {
        let mut app = app_for_mouse_test();
        let mut ws = Workspace::test_new("test");
        ws.test_add_tab(Some("foo"));
        ws.test_add_tab(None);
        let moved_root = ws.tabs[0].root_pane;
        app.state.workspaces = vec![ws];
        app.state.active = Some(0);
        app.state.selected = 0;
        display(&mut app, Rect::new(0, 0, 106, 20));

        let source = app.state.view.tab_hit_areas[0];
        let last = app.state.view.tab_hit_areas[2];
        let drop_col = last.x + last.width;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            source.x + 1,
            source.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            drop_col,
            source.y,
        ));
        assert!(matches!(
            app.state.drag.as_ref().map(|drag| &drag.target),
            Some(DragTarget::TabReorder {
                ws_idx: 0,
                source_tab_idx: 0,
                insert_idx: Some(3),
            })
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            drop_col,
            source.y,
        ));

        let labels: Vec<_> = app.state.workspaces[0]
            .tabs
            .iter()
            .enumerate()
            .map(|(tab_idx, _)| app.state.workspaces[0].tab_display_name(tab_idx).unwrap())
            .collect();
        assert_eq!(labels, vec!["foo", "2", "3"]);
        assert_eq!(
            app.state.workspaces[0].tabs[0].custom_name.as_deref(),
            Some("foo")
        );
        assert!(app.state.workspaces[0].tabs[1].custom_name.is_none());
        assert!(app.state.workspaces[0].tabs[2].custom_name.is_none());
        assert_eq!(app.state.workspaces[0].tabs[0].number, 2);
        assert_eq!(app.state.workspaces[0].tabs[1].number, 3);
        assert_eq!(app.state.workspaces[0].tabs[2].number, 1);
        assert_eq!(app.state.workspaces[0].tabs[2].root_pane, moved_root);
        assert_eq!(app.state.workspaces[0].active_tab, 2);
    }

    fn temp_git_repo(branch: &str) -> std::path::PathBuf {
        let repo = unique_temp_path("sidebar-drop-slot-repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(
            repo.join(".git/HEAD"),
            format!("ref: refs/heads/{branch}\n"),
        )
        .unwrap();
        repo
    }

    fn workspace_with_space(name: &str, key: &str) -> Workspace {
        let mut ws = Workspace::test_new(name);
        ws.worktree_space = Some(crate::workspace::WorktreeSpaceMembership {
            key: key.into(),
            label: "kitsune".into(),
            repo_root: "/repo/kitsune".into(),
            checkout_path: format!("/repo/{name}").into(),
            is_linked_worktree: name != "main",
        });
        ws
    }

    #[test]
    fn top_drop_slot_is_distinct_from_gap_below_first_workspace() {
        let mut app = app_for_mouse_test();
        let first_repo = temp_git_repo("main");
        let second_repo = temp_git_repo("main");

        let mut first = Workspace::test_new("a");
        let first_root = first.tabs[0].root_pane;
        first.identity_cwd = first_repo.clone();
        first.refresh_git_ahead_behind();

        let mut second = Workspace::test_new("b");
        let second_root = second.tabs[0].root_pane;
        second.identity_cwd = second_repo.clone();
        second.refresh_git_ahead_behind();

        app.state.workspaces = vec![first, second];
        app.state.ensure_test_terminals();
        let first_terminal_id = app.state.workspaces[0].tabs[0].panes[&first_root]
            .attached_terminal_id
            .clone();
        app.state.terminals.get_mut(&first_terminal_id).unwrap().cwd = first_repo.clone();
        let second_terminal_id = app.state.workspaces[1].tabs[0].panes[&second_root]
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&second_terminal_id)
            .unwrap()
            .cwd = second_repo.clone();
        app.state.sidebar_spaces.row_gap = 1;
        display(&mut app, Rect::new(0, 0, 106, 20));

        let area = app.state.workspace_list_rect();
        let top_slot = crate::ui::workspace_drop_indicator_row(&app.state, area, 1, 0).unwrap();
        let gap_below_first =
            crate::ui::workspace_drop_indicator_row(&app.state, area, 0, 2).unwrap();

        assert!(top_slot < gap_below_first);
        assert_eq!(app.state.workspace_drop_index_at_row(area.y, 1), None);
        for row in area.y + 1..=top_slot {
            assert_eq!(app.state.workspace_drop_index_at_row(row, 1), Some(0));
        }
        assert_eq!(
            app.state.workspace_drop_index_at_row(gap_below_first, 0),
            Some(2)
        );

        let _ = fs::remove_dir_all(first_repo);
        let _ = fs::remove_dir_all(second_repo);
    }

    #[test]
    fn bottom_drop_indicator_uses_last_card_edge_not_footer() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            Workspace::test_new("a"),
            Workspace::test_new("b"),
            Workspace::test_new("c"),
        ];
        display(&mut app, Rect::new(0, 0, 106, 24));

        let cards = &app.state.view.workspace_card_areas;
        let bottom_slot = crate::ui::workspace_drop_indicator_row(
            &app.state,
            app.state.workspace_list_rect(),
            0,
            cards.len(),
        )
        .unwrap();

        let last = cards.last().unwrap().rect;
        assert_eq!(bottom_slot, last.bottom() - 1);
        let footer = app.state.sidebar_footer_rect();
        assert!(bottom_slot < footer.y);
        assert_eq!(
            app.state.workspace_drop_index_at_row(bottom_slot, 0),
            Some(3)
        );
        assert_eq!(app.state.workspace_drop_index_at_row(footer.y, 0), None);
    }

    #[test]
    fn grouped_sidebar_drop_slots_do_not_land_inside_compact_group() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            workspace_with_space("main", "repo-key"),
            Workspace::test_new("normal"),
            workspace_with_space("issue", "repo-key"),
        ];
        app.state.active = Some(1);
        app.state.selected = 1;
        display(&mut app, Rect::new(0, 0, 106, 40));

        let cards = &app.state.view.workspace_card_areas;
        let order = cards.iter().map(|card| card.ws_idx).collect::<Vec<_>>();
        assert_eq!(order, vec![0, 2, 1]);
        let issue = cards.iter().find(|card| card.ws_idx == 2).unwrap();

        assert_eq!(
            app.state.workspace_drop_index_at_row(issue.rect.y, 1),
            Some(0)
        );
        assert_eq!(
            crate::ui::workspace_drop_indicator_row(
                &app.state,
                app.state.workspace_list_rect(),
                1,
                2
            ),
            None
        );
    }

    #[test]
    fn dragging_worktree_space_member_does_not_reorder_workspaces() {
        let mut app = app_for_mouse_test();
        app.state.workspaces = vec![
            workspace_with_space("main", "repo-key"),
            Workspace::test_new("normal"),
            workspace_with_space("issue", "repo-key"),
        ];
        app.state.active = Some(0);
        app.state.selected = 0;
        display(&mut app, Rect::new(0, 0, 106, 40));

        let source = app
            .state
            .view
            .workspace_card_areas
            .iter()
            .find(|card| card.ws_idx == 2)
            .unwrap()
            .rect;
        let target_row = app.state.view.workspace_card_areas[0].rect.y;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, source.y));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            2,
            target_row,
        ));
        assert!(app.state.drag.is_none());
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2, target_row));

        let names = app
            .state
            .workspaces
            .iter()
            .map(|ws| ws.display_name())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["main", "normal", "issue"]);
    }

    #[test]
    fn dragging_sidebar_divider_sets_manual_width() {
        let mut app = app_for_mouse_test();

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25, 5));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 30, 5));

        assert_eq!(app.state.sidebar_width, 31);
        let snapshot = capture_snapshot(&app.state);
        assert_eq!(snapshot.sidebar_width, Some(31));
    }

    #[test]
    fn dragging_sidebar_bottom_divider_still_sets_manual_width() {
        let mut app = app_for_mouse_test();
        let divider_col = app.state.view.sidebar_rect.x + app.state.view.sidebar_rect.width - 1;
        let bottom_row = app.state.view.sidebar_rect.y + app.state.view.sidebar_rect.height - 1;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            divider_col,
            bottom_row,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            divider_col + 5,
            bottom_row,
        ));

        assert_eq!(app.state.sidebar_width, 31);
    }

    #[test]
    fn dragging_past_max_clamps_to_configured_max() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_max_width = 30;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25, 5));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 50, 5));

        assert_eq!(app.state.sidebar_width, 30);
    }

    #[test]
    fn dragging_below_min_clamps_to_configured_min() {
        let mut app = app_for_mouse_test();
        app.state.sidebar_min_width = 22;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25, 5));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 5, 5));

        assert_eq!(app.state.sidebar_width, 22);
    }

    #[test]
    fn section_header_toggle_cannot_start_a_divider_drag() {
        let mut app = app_for_mouse_test();
        display(&mut app, Rect::new(0, 0, 106, 20));
        let divider = app.state.sidebar_sections.sections[0].header;

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            divider.x + 1,
            divider.y,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            divider.x + 1,
            divider.y + 4,
        ));

        assert!(app.state.drag.is_none());
        assert!(app
            .state
            .collapsed_sidebar_sections
            .contains(&crate::ui::SectionId::Spaces));
        let snapshot = capture_snapshot(&app.state);
        assert_eq!(
            snapshot.collapsed_sidebar_sections,
            app.state.collapsed_sidebar_sections
        );
    }

    #[test]
    fn double_clicking_sidebar_divider_resets_default_width() {
        let mut app = app_for_mouse_test();
        app.state.default_sidebar_width = 26;
        app.state.sidebar_width = 30;

        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25, 5));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 25, 5));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25, 5));

        assert_eq!(app.state.sidebar_width, 26);
        assert!(app.state.drag.is_none());
        let snapshot = capture_snapshot(&app.state);
        assert_eq!(snapshot.sidebar_width, Some(26));
    }
}
