//! Client projection only. Inventories are summaries, never foreign `Workspace`s.
use std::collections::{HashMap, HashSet};

use ratatui::layout::{Position, Rect};

use crate::app::{state::WorkspaceCardArea, AppState};
use crate::detect::AgentState;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RuntimeId {
    Local,
    Pending(PendingAttachmentTarget),
    // KIT-0003 exercises this identity contract with fixtures; KIT-0004 supplies live inventories.
    #[cfg_attr(not(test), allow(dead_code))]
    Remote {
        endpoint: String,
        session: String,
        incarnation: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PendingAttachmentTarget {
    pub attachment_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WorkspaceRef {
    pub runtime: RuntimeId,
    pub workspace: String,
}

/// A reconnect can replace an inventory without changing runtime identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceIntent {
    pub target: WorkspaceRef,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionStatus {
    Ready,
    Opening,
    Unavailable(String),
    // KIT-0003 fixtures cover disconnection presentation until KIT-0004 supplies live inventories.
    #[cfg_attr(not(test), allow(dead_code))]
    Disconnected,
    // KIT-0003 fixtures cover unsupported runtimes until KIT-0004 supplies live inventories.
    #[cfg_attr(not(test), allow(dead_code))]
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceSummary {
    pub id: String,
    pub label: String,
    pub branch: Option<String>,
    pub state: AgentState,
    pub seen: bool,
    pub ahead_behind: Option<(usize, usize)>,
    pub tokens: HashMap<String, String>,
    pub indented: bool,
    pub parent_group: Option<(String, bool)>,
    pub active: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MachineInventory {
    pub runtime: RuntimeId,
    pub generation: u64,
    pub label: String,
    pub status: ConnectionStatus,
    pub active: bool,
    /// Already in the owning runtime's worktree order. Group keys are runtime-local.
    pub workspaces: Vec<WorkspaceSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachinePresentation {
    /// Remote default is folded; Local uses the persisted Spaces preference.
    pub expanded: HashSet<RuntimeId>,
    pub computed: Option<MachineFrame>,
    pub displayed: Option<MachineFrame>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MachineFrame {
    pub layout: crate::app::state::ViewLayout,
    pub sidebar: Rect,
    pub surface: Rect,
    pub sections: super::sections::SectionLayout,
    pub native: Rect,
    pub geometry: MachineGeometry,
    pub new_button: Rect,
    pub scrollbar: Option<Rect>,
    pub metrics: crate::pane::ScrollMetrics,
    pub mobile_close: Rect,
    pub mobile: Vec<(Rect, MobileHit)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MobileHit {
    Workspace(WorkspaceIntent),
    Header {
        runtime: RuntimeId,
        generation: u64,
    },
    Tab {
        owner: WorkspaceIntent,
        number: usize,
    },
    NewTab {
        owner: WorkspaceIntent,
    },
    Other(crate::ui::mobile::MobileSwitcherTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Header {
        runtime: RuntimeId,
        generation: u64,
        label: String,
        folded: bool,
        active: bool,
    },
    Status {
        runtime: RuntimeId,
        message: String,
    },
    Workspace {
        intent: WorkspaceIntent,
        summary: WorkspaceSummary,
        number: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MachineRow {
    pub kind: RowKind,
    pub height: u16,
    pub gap: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowArea {
    pub row: MachineRow,
    pub rect: Rect,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachineGeometry {
    pub rows: Vec<RowArea>,
}

impl MachineGeometry {
    pub fn hit(&self, col: u16, row: u16) -> Option<&RowKind> {
        self.rows
            .iter()
            .find(|r| r.rect.contains(Position::new(col, row)))
            .map(|r| &r.row.kind)
    }

    pub fn local_cards(&self, app: &AppState) -> Vec<WorkspaceCardArea> {
        self.rows
            .iter()
            .filter_map(|r| {
                let RowKind::Workspace {
                    intent, summary, ..
                } = &r.row.kind
                else {
                    return None;
                };
                let ws_idx = resolve_local(app, intent)?;
                Some(WorkspaceCardArea {
                    ws_idx,
                    rect: r.rect,
                    indented: summary.indented,
                })
            })
            .collect()
    }

    /// Local card gaps and a Local-only tail remain valid. Never bridge a
    /// machine boundary, header, status or foreign workspace with nearest-card logic.
    pub fn local_drop_row(&self, row: u16) -> bool {
        let mut previous_local = false;
        for area in &self.rows {
            let local = matches!(&area.row.kind, RowKind::Workspace { intent, .. } if intent.target.runtime == RuntimeId::Local);
            if row < area.rect.y {
                return previous_local && local;
            }
            if row < area.rect.bottom() {
                return local;
            }
            previous_local = local;
        }
        previous_local
    }
}

pub(crate) fn resolve_local(app: &AppState, intent: &WorkspaceIntent) -> Option<usize> {
    if intent.target.runtime != RuntimeId::Local || intent.generation != 0 {
        return None;
    }
    app.workspaces
        .iter()
        .position(|ws| ws.id == intent.target.workspace)
}

pub(crate) fn actionable_local(app: &AppState, intent: &WorkspaceIntent) -> Option<usize> {
    if app
        .collapsed_sidebar_sections
        .contains(&super::sections::SectionId::Spaces)
    {
        return None;
    }
    resolve_local(app, intent)
}

pub(crate) fn validate_remote(inventories: &[MachineInventory], intent: &WorkspaceIntent) -> bool {
    if intent.target.runtime == RuntimeId::Local {
        return false;
    }
    let mut matches = inventories
        .iter()
        .filter(|machine| machine.runtime == intent.target.runtime);
    let Some(machine) = matches.next() else {
        return false;
    };
    matches.next().is_none()
        && machine.generation == intent.generation
        && machine.status == ConnectionStatus::Ready
        && machine
            .workspaces
            .iter()
            .filter(|ws| ws.id == intent.target.workspace)
            .count()
            == 1
}

pub(crate) fn local_inventory(app: &AppState, mobile: bool) -> MachineInventory {
    let entries = super::workspace_list_entries_inner(app, mobile);
    let workspaces = entries
        .iter()
        .filter_map(|entry| {
            let super::WorkspaceListEntry::Workspace { ws_idx, indented } = entry;
            let ws = app.workspaces.get(*ws_idx)?;
            let (state, seen) = ws.aggregate_state(&app.terminals);
            let label = ws.display_name_from_terminals(&app.terminals);
            let parent_group = (!*indented)
                .then(|| super::workspace_parent_group_state(app, *ws_idx))
                .flatten()
                .map(|(key, folded)| (key, !mobile && folded));
            let (state, seen) = parent_group
                .as_ref()
                .filter(|(_, folded)| *folded)
                .map(|(key, _)| super::space_aggregate_state(app, key))
                .unwrap_or((state, seen));
            Some(WorkspaceSummary {
                id: ws.id.clone(),
                label: if *indented {
                    super::grouped_child_display_label(
                        &label,
                        ws.branch().as_deref(),
                        ws.custom_name.is_some(),
                    )
                } else {
                    label
                },
                branch: ws.branch(),
                state,
                seen,
                ahead_behind: ws.git_ahead_behind(),
                tokens: ws.metadata_tokens.values(),
                indented: *indented,
                parent_group,
                active: !app.managed_active() && app.active == Some(*ws_idx),
                selected: !app.managed_active() && app.selected == *ws_idx,
            })
        })
        .collect();
    MachineInventory {
        runtime: RuntimeId::Local,
        generation: 0,
        label: "Local".into(),
        status: ConnectionStatus::Ready,
        active: !app.managed_active() && app.active.is_some(),
        workspaces,
    }
}

pub(crate) fn rows(app: &AppState, mobile: bool) -> Vec<MachineRow> {
    let local = local_inventory(app, mobile);
    project(
        app,
        std::iter::once(&local).chain(
            app.machine_inventories
                .iter()
                .filter(|m| m.runtime != RuntimeId::Local),
        ),
        mobile,
    )
}

pub(crate) fn project<'a>(
    app: &AppState,
    inventories: impl IntoIterator<Item = &'a MachineInventory>,
    mobile: bool,
) -> Vec<MachineRow> {
    let mut rows = Vec::new();
    let mut number = 0;
    let mut emitted = HashSet::new();
    for machine in inventories {
        if !emitted.insert(machine.runtime.clone()) {
            continue;
        }
        let folded = if machine.runtime == RuntimeId::Local {
            app.collapsed_sidebar_sections
                .contains(&super::sections::SectionId::Spaces)
        } else {
            !app.machine_presentation.expanded.contains(&machine.runtime)
        };
        rows.push(MachineRow {
            kind: RowKind::Header {
                runtime: machine.runtime.clone(),
                generation: machine.generation,
                label: match &machine.status {
                    ConnectionStatus::Opening => format!("{} (connecting)", machine.label),
                    ConnectionStatus::Disconnected => {
                        format!("{} (disconnected)", machine.label)
                    }
                    ConnectionStatus::Unavailable(_) => format!("{} (unavailable)", machine.label),
                    _ => machine.label.clone(),
                },
                folded,
                active: machine.active,
            },
            height: 1,
            gap: 0,
        });
        if folded {
            continue;
        }
        let message = match &machine.status {
            ConnectionStatus::Opening => Some("connecting".to_owned()),
            ConnectionStatus::Unavailable(reason) => {
                Some(format!("{reason}; right-click header to reconnect"))
            }
            ConnectionStatus::Disconnected => Some("disconnected".to_owned()),
            ConnectionStatus::Unsupported(reason) => Some(format!("unsupported: {reason}")),
            ConnectionStatus::Ready if machine.workspaces.is_empty() => {
                Some("no workspaces".to_owned())
            }
            ConnectionStatus::Ready => None,
        };
        if let Some(message) = message {
            rows.push(MachineRow {
                kind: RowKind::Status {
                    runtime: machine.runtime.clone(),
                    message,
                },
                height: 1,
                gap: 0,
            });
            continue;
        }
        let mut folded_group = false;
        let mut visible = Vec::new();
        for summary in &machine.workspaces {
            if !summary.indented {
                folded_group = !mobile
                    && summary
                        .parent_group
                        .as_ref()
                        .is_some_and(|(_, folded)| *folded);
            }
            let preserve = if matches!(app.mode, crate::app::Mode::Navigate) {
                summary.selected
            } else {
                summary.active
            };
            if summary.indented && folded_group && !preserve {
                continue;
            }
            visible.push(summary);
        }
        for (index, summary) in visible.iter().enumerate() {
            let rows_count = super::tokens::space_rows(
                &app.sidebar_spaces,
                super::SpaceTokenContext {
                    workspace: &summary.label,
                    branch: summary.branch.as_deref(),
                    state_text: super::state_label(summary.state, summary.seen),
                    ahead_behind: summary.ahead_behind,
                    tokens: &summary.tokens,
                    suppress_git_details: summary.indented,
                },
            )
            .len()
            .max(1)
            .min(u16::MAX as usize) as u16;
            let shortcut = if machine.runtime == RuntimeId::Local {
                number += 1;
                Some(number)
            } else {
                None
            };
            rows.push(MachineRow {
                kind: RowKind::Workspace {
                    intent: WorkspaceIntent {
                        target: WorkspaceRef {
                            runtime: machine.runtime.clone(),
                            workspace: summary.id.clone(),
                        },
                        generation: machine.generation,
                    },
                    summary: (*summary).clone(),
                    number: shortcut,
                },
                height: if mobile { 2 } else { rows_count },
                gap: if !mobile
                    && index + 1 < visible.len()
                    && !(summary.indented && visible[index + 1].indented)
                {
                    app.sidebar_spaces.row_gap
                } else {
                    0
                },
            });
        }
    }
    rows
}

pub(crate) fn bottom_start(rows: &[MachineRow], height: u16) -> usize {
    if height == 0 {
        return rows.len().saturating_sub(1);
    }
    let mut used = 0u16;
    let mut start = rows.len();
    for (index, row) in rows.iter().enumerate().rev() {
        let needed = row.height.min(height).saturating_add(row.gap);
        if used.saturating_add(needed) > height {
            break;
        }
        used = used.saturating_add(needed);
        start = index;
    }
    start.min(rows.len().saturating_sub(1))
}

pub(crate) fn layout(rows: &[MachineRow], body: Rect, scroll: usize) -> MachineGeometry {
    let mut result = MachineGeometry::default();
    if body.width == 0 || body.height == 0 {
        return result;
    }
    let mut y = body.y;
    let mut workspace_seen = false;
    for row in rows
        .iter()
        .skip(scroll.min(bottom_start(rows, body.height)))
    {
        // Leading headings belong to the same stream, but must not starve
        // its first workspace when a configured card is taller than the space left.
        let height = if matches!(row.kind, RowKind::Workspace { .. }) && !workspace_seen {
            row.height.min(body.bottom().saturating_sub(y))
        } else {
            row.height.min(body.height)
        };
        if height == 0 {
            break;
        }
        if y.saturating_add(height) > body.bottom() {
            break;
        }
        workspace_seen |= matches!(row.kind, RowKind::Workspace { .. });
        result.rows.push(RowArea {
            row: row.clone(),
            rect: Rect::new(body.x, y, body.width, height),
        });
        y = y
            .saturating_add(height)
            .saturating_add(row.gap)
            .min(body.bottom());
    }
    result
}

pub(crate) fn geometry(app: &AppState) -> MachineGeometry {
    if app.embedded_app {
        return MachineGeometry::default();
    }
    let area = app.spaces_body();
    let metrics = super::workspace_list_scroll_metrics(app, area);
    let mut geometry = layout(
        &rows(app, false),
        super::workspace_list_body_rect(
            area,
            area.width > 1 && super::should_show_scrollbar(metrics),
        ),
        app.workspace_scroll,
    );
    // Headings retain their identity cells even in compact mode. The scrollbar
    // is painted behind them; only child rows surrender a content column.
    for row in &mut geometry.rows {
        if matches!(row.row.kind, RowKind::Header { .. }) {
            row.rect.width = area.width;
        }
    }
    geometry
}

pub(crate) fn valid_header(app: &AppState, runtime: &RuntimeId, generation: u64) -> bool {
    if *runtime == RuntimeId::Local {
        return generation == 0;
    }
    let mut machines = app
        .machine_inventories
        .iter()
        .filter(|m| &m.runtime == runtime);
    machines.next().is_some_and(|m| m.generation == generation) && machines.next().is_none()
}

impl AppState {
    pub(crate) fn displayed_machine_frame(&self) -> Option<&MachineFrame> {
        let frame = self.machine_presentation.displayed.as_ref()?;
        (!self.embedded_app
            && frame.layout == self.view.layout
            && frame.sidebar == self.view.sidebar_rect
            && frame.surface
                == self
                    .view
                    .sidebar_rect
                    .union(self.view.mobile_header_rect)
                    .union(self.view.terminal_area))
        .then_some(frame)
    }

    pub(crate) fn compute_machine_frame(&mut self) {
        let native = self.spaces_body();
        let mobile_areas = crate::ui::mobile::mobile_switcher_areas(self);
        self.machine_presentation.computed = Some(MachineFrame {
            layout: self.view.layout,
            sidebar: self.view.sidebar_rect,
            surface: self
                .view
                .sidebar_rect
                .union(self.view.mobile_header_rect)
                .union(self.view.terminal_area),
            sections: self.sidebar_sections.clone(),
            native,
            geometry: self.view.machine_geometry.clone(),
            new_button: self.sidebar_new_button_rect(),
            scrollbar: super::workspace_list_scrollbar_rect(self, native),
            metrics: super::workspace_list_scroll_metrics(self, native),
            mobile_close: mobile_areas.close,
            mobile: if !self.embedded_app
                && self.view.layout == crate::app::state::ViewLayout::Mobile
                && self.mode == crate::app::Mode::Navigate
            {
                crate::ui::mobile::machine_frame_hits(self)
            } else {
                Vec::new()
            },
        });
    }
}

pub(crate) fn toggle(app: &mut AppState, runtime: &RuntimeId) {
    if *runtime == RuntimeId::Local {
        let id = super::sections::SectionId::Spaces;
        if !app.collapsed_sidebar_sections.remove(&id) {
            app.collapsed_sidebar_sections.insert(id);
        }
        app.mark_session_dirty();
    } else if !app.machine_presentation.expanded.remove(runtime) {
        app.machine_presentation.expanded.insert(runtime.clone());
    }
    app.integration_views_displayed = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Mode, terminal::TerminalRuntimeRegistry, workspace::Workspace};
    use ratatui::{backend::TestBackend, Terminal};

    pub(crate) fn remote(endpoint: &str, session: &str, incarnation: &str) -> MachineInventory {
        MachineInventory {
            runtime: RuntimeId::Remote {
                endpoint: endpoint.into(),
                session: session.into(),
                incarnation: incarnation.into(),
            },
            generation: 7,
            label: "same machine".into(),
            status: ConnectionStatus::Ready,
            active: false,
            workspaces: vec![WorkspaceSummary {
                id: "w1".into(),
                label: "same workspace".into(),
                branch: None,
                state: AgentState::Unknown,
                seen: true,
                ahead_behind: None,
                tokens: HashMap::new(),
                indented: false,
                parent_group: None,
                active: false,
                selected: false,
            }],
        }
    }

    fn fixture() -> AppState {
        let mut app = AppState::test_new();
        let mut ws = Workspace::test_new("same workspace");
        ws.id = "w1".into();
        app.workspaces = vec![ws];
        app.active = Some(0);
        app.selected = 0;
        app.mode = Mode::Terminal;
        app.mouse_capture = true;
        app.machine_inventories = vec![
            remote("one", "session", "boot"),
            remote("two", "session", "boot"),
        ];
        for machine in &app.machine_inventories {
            app.machine_presentation
                .expanded
                .insert(machine.runtime.clone());
        }
        app
    }

    fn draw(app: &mut AppState, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let area = Rect::new(0, 0, width, height);
        app.view.sidebar_rect = area;
        app.compute_sidebar_sections(area);
        app.workspace_scroll =
            super::super::normalized_workspace_scroll(app, area, app.workspace_scroll);
        app.view.machine_geometry = geometry(app);
        app.view.workspace_card_areas = app.view.machine_geometry.local_cards(app);
        app.compute_integration_views_snapshot(std::time::Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                super::super::render_sidebar(app, &TerminalRuntimeRegistry::new(), frame, area)
            })
            .unwrap();
        app.commit_integration_views_render();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn production_local_and_two_remotes_share_render_geometry_and_qualified_hits() {
        let mut app = fixture();
        let buffer = draw(&mut app, 32, 24);
        let geometry = &app.view.machine_geometry;
        let mut refs = HashSet::new();
        let mut local_headers = 0;
        let mut remote_headers = 0;
        let mut numbers = Vec::new();
        for area in &geometry.rows {
            assert_eq!(geometry.hit(area.rect.x, area.rect.y), Some(&area.row.kind));
            match &area.row.kind {
                RowKind::Header { runtime, .. } => {
                    if *runtime == RuntimeId::Local {
                        local_headers += 1;
                    } else {
                        remote_headers += 1;
                    }
                }
                RowKind::Workspace { intent, number, .. } => {
                    assert_eq!(intent.target.workspace, "w1");
                    refs.insert(intent.target.clone());
                    if let Some(number) = number {
                        numbers.push(*number);
                    }
                    let text: String = (area.rect.x..area.rect.right())
                        .map(|x| buffer[(x, area.rect.y)].symbol())
                        .collect();
                    assert!(text.contains("same workspace"), "{text:?}");
                    assert_eq!(
                        geometry.local_drop_row(area.rect.y),
                        intent.target.runtime == RuntimeId::Local
                    );
                }
                RowKind::Status { .. } => panic!("fixture has live workspaces"),
            }
        }
        assert_eq!((local_headers, remote_headers, refs.len()), (1, 2, 3));
        assert_eq!(numbers, [1]);
        assert_eq!(app.view.workspace_card_areas.len(), 1);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert_eq!(text.matches("Local").count(), 1);
        assert!(!text.contains("Spaces"));
    }

    #[test]
    fn compute_view_geometry_is_shared_by_cards_render_and_successful_frame_capture() {
        let mut app = fixture();
        let area = Rect::new(0, 0, 106, 24);
        crate::ui::compute_view(&mut app, area);
        let projected = app.view.machine_geometry.clone();
        assert!(!projected.rows.is_empty());
        assert_eq!(app.view.workspace_card_areas, projected.local_cards(&app));
        assert_eq!(
            app.machine_presentation.computed.as_ref().unwrap().geometry,
            projected
        );

        // Neither drawing nor capturing a successful frame may silently adopt
        // inventory changes that have not gone through the view projection.
        app.workspaces[0].custom_name = Some("NOT PROJECTED".into());
        for inventory in &mut app.machine_inventories {
            inventory.label = "NOT PROJECTED HOST".into();
        }
        app.compute_machine_frame();
        assert_eq!(
            app.machine_presentation.computed.as_ref().unwrap().geometry,
            projected
        );
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                super::super::render_sidebar(
                    &app,
                    &TerminalRuntimeRegistry::new(),
                    frame,
                    app.view.sidebar_rect,
                )
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("same workspace"));
        assert!(text.contains("same machine"));
        assert!(!text.contains("NOT PROJECTED"));
        app.commit_integration_views_render();
        assert_eq!(app.displayed_machine_frame().unwrap().geometry, projected);
        assert_eq!(app.view.machine_geometry, projected);

        crate::ui::compute_view(&mut app, area);
        assert_ne!(app.view.machine_geometry, projected);
        assert_eq!(
            app.view.workspace_card_areas,
            app.view.machine_geometry.local_cards(&app)
        );
        assert_eq!(
            app.machine_presentation.computed.as_ref().unwrap().geometry,
            app.view.machine_geometry
        );
    }

    #[test]
    fn endpoint_session_incarnation_and_generation_are_independent_fences() {
        let mut machine = remote("one", "session", "boot");
        let intent = WorkspaceIntent {
            target: WorkspaceRef {
                runtime: machine.runtime.clone(),
                workspace: "w1".into(),
            },
            generation: 7,
        };
        assert!(validate_remote(&[machine.clone()], &intent));
        assert!(!validate_remote(
            &[machine.clone(), machine.clone()],
            &intent
        ));
        for replacement in [
            remote("two", "session", "boot"),
            remote("one", "other", "boot"),
            remote("one", "session", "restart"),
        ] {
            assert!(!validate_remote(&[replacement], &intent));
        }
        machine.generation += 1;
        assert!(!validate_remote(&[machine.clone()], &intent));
        machine.generation = 7;
        machine.workspaces.clear();
        assert!(!validate_remote(&[machine.clone()], &intent));
        machine.workspaces = remote("one", "session", "boot").workspaces;
        machine.status = ConnectionStatus::Disconnected;
        assert!(!validate_remote(&[machine], &intent));
        assert!(!validate_remote(&[], &intent));
        assert!(resolve_local(&fixture(), &intent).is_none());
    }

    #[test]
    fn folding_active_machine_hides_every_child_without_runtime_or_selection_mutation() {
        let mut app = AppState::test_with_adversarial_identity_state();
        app.assert_invariants_for_test();
        let active = app.active;
        let selected = app.selected;
        let ids = app
            .workspaces
            .iter()
            .map(|ws| ws.id.clone())
            .collect::<Vec<_>>();
        let terminal_ids = app.terminals.keys().cloned().collect::<HashSet<_>>();
        app.machine_inventories = fixture().machine_inventories;
        app.machine_inventories[0].active = true;
        app.machine_inventories[0].workspaces[0].active = true;
        let remote_id = app.machine_inventories[0].runtime.clone();
        app.machine_presentation.expanded.insert(remote_id.clone());
        let inventories = app.machine_inventories.clone();
        toggle(&mut app, &RuntimeId::Local);
        toggle(&mut app, &remote_id);
        let rows = rows(&app, false);
        assert!(rows
            .iter()
            .all(|row| matches!(row.kind, RowKind::Header { .. })));
        assert!(rows.iter().any(|row| matches!(
            &row.kind,
            RowKind::Header {
                runtime: RuntimeId::Local,
                active: true,
                folded: true,
                ..
            }
        )));
        assert_eq!(app.active, active);
        assert_eq!(app.selected, selected);
        assert_eq!(
            app.workspaces
                .iter()
                .map(|ws| ws.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            app.terminals.keys().cloned().collect::<HashSet<_>>(),
            terminal_ids
        );
        assert_eq!(app.machine_inventories, inventories);
        app.assert_invariants_for_test();
    }

    #[test]
    fn local_fold_keeps_remote_inventory_and_peer_allocation_visible() {
        let mut app = fixture();
        app.integration_views =
            crate::integration_views::IntegrationViewsState::new(vec!["peer".into()]);
        toggle(&mut app, &RuntimeId::Local);
        draw(&mut app, 32, 30);
        assert!(app.view.workspace_card_areas.is_empty());
        assert!(app.spaces_body().height > 1);
        assert!(
            app.sidebar_sections
                .body(&super::super::sections::SectionId::Integration(
                    "peer".into()
                ))
                .height
                > 0
        );
        assert_eq!(app.view.machine_geometry.rows.iter().filter(|r| matches!(&r.row.kind, RowKind::Workspace { intent, .. } if intent.target.runtime != RuntimeId::Local)).count(), 2);
        assert!(app.visible_workspace_order().is_empty());
        app.switch_workspace(0);
        assert!(app
            .collapsed_sidebar_sections
            .contains(&super::super::sections::SectionId::Spaces));
        draw(&mut app, 32, 30);
        assert!(app.view.workspace_card_areas.is_empty());
        app.reveal_local_machine();
        app.ensure_workspace_visible(0);
        draw(&mut app, 32, 30);
        assert_eq!(app.visible_workspace_order(), [0]);
        assert_eq!(app.view.workspace_card_areas.len(), 1);
    }

    #[test]
    fn headers_status_and_foreign_gaps_are_never_local_drop_zones() {
        let mut app = fixture();
        app.machine_inventories[0].status = ConnectionStatus::Disconnected;
        app.machine_inventories[1].status =
            ConnectionStatus::Unsupported("requires embedded support".into());
        draw(&mut app, 32, 20);
        let geometry = &app.view.machine_geometry;
        for row in &geometry.rows {
            if !matches!(&row.row.kind, RowKind::Workspace { intent, .. } if intent.target.runtime == RuntimeId::Local)
            {
                for y in row.rect.y..row.rect.bottom() {
                    assert!(!geometry.local_drop_row(y));
                }
            }
        }
        assert!(!geometry.local_drop_row(app.spaces_body().bottom() - 1));
        assert_eq!(
            geometry
                .rows
                .iter()
                .filter(|r| matches!(r.row.kind, RowKind::Status { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn headers_count_toward_scrolling_and_every_tiny_row_is_reachable() {
        let app = fixture();
        let rows = rows(&app, false);
        for height in 1..=8 {
            for width in 1..=4 {
                let body = Rect::new(3, 4, width, height);
                let mut reached = HashSet::new();
                for scroll in 0..=bottom_start(&rows, height) {
                    let geometry = layout(&rows, body, scroll);
                    assert!(!geometry.rows.is_empty());
                    for area in geometry.rows {
                        assert_eq!(area.rect.intersection(body), area.rect);
                        match area.row.kind {
                            RowKind::Header { runtime, .. } => {
                                reached.insert((runtime, None));
                            }
                            RowKind::Workspace { intent, .. } => {
                                reached
                                    .insert((intent.target.runtime, Some(intent.target.workspace)));
                            }
                            RowKind::Status { .. } => unreachable!(),
                        }
                    }
                }
                assert_eq!(reached.len(), rows.len());
            }
        }
        assert!(bottom_start(&rows, 2) > 0);
    }

    #[test]
    fn tiny_desktop_render_and_hit_path_reaches_every_machine_and_workspace() {
        for height in 3..=8 {
            for width in 2..=5 {
                let mut app = fixture();
                draw(&mut app, width, height);
                let max_scroll =
                    super::super::workspace_list_scroll_metrics(&app, app.spaces_body())
                        .max_offset_from_bottom;
                let mut reached = HashSet::new();
                for scroll in 0..=max_scroll {
                    app.workspace_scroll = scroll;
                    let buffer = draw(&mut app, width, height);
                    for area in &app.view.machine_geometry.rows {
                        assert_eq!(
                            app.view.machine_geometry.hit(area.rect.x, area.rect.y),
                            Some(&area.row.kind)
                        );
                        assert_eq!(area.rect.intersection(app.spaces_body()), area.rect);
                        let text: String = (area.rect.x..area.rect.right())
                            .map(|x| buffer[(x, area.rect.y)].symbol())
                            .collect();
                        assert!(!text.trim().is_empty());
                        match &area.row.kind {
                            RowKind::Header { runtime, .. } => {
                                reached.insert((runtime.clone(), None));
                            }
                            RowKind::Workspace { intent, .. } => {
                                reached.insert((
                                    intent.target.runtime.clone(),
                                    Some(intent.target.workspace.clone()),
                                ));
                            }
                            RowKind::Status { .. } => unreachable!(),
                        }
                    }
                }
                assert_eq!(reached.len(), 6, "width={width} height={height}");
            }
        }
    }

    #[test]
    fn background_and_embedded_projection_restore_machine_presentation_and_geometry() {
        let mut app = fixture();
        draw(&mut app, 32, 24);
        let expected_geometry = app.view.machine_geometry.clone();
        let expected_folds = app.machine_presentation.clone();
        let saved = app.save_sidebar_presentation();
        let id = app.machine_inventories[0].runtime.clone();
        toggle(&mut app, &id);
        app.workspace_scroll = 3;
        app.embedded_app = true;
        assert!(geometry(&app).rows.is_empty());
        app.view.machine_geometry = geometry(&app);
        app.compute_integration_views_snapshot(std::time::Instant::now());
        app.commit_integration_views_render();
        assert!(app.displayed_machine_frame().is_none());
        app.restore_sidebar_presentation(saved);
        assert_eq!(app.view.machine_geometry, expected_geometry);
        assert_eq!(app.machine_presentation, expected_folds);
        assert_eq!(
            app.displayed_machine_frame().unwrap().geometry,
            expected_geometry
        );
        assert_eq!(app.workspace_scroll, 0);
        assert!(!app.embedded_app);
    }
}
