pub(crate) mod integrations;
pub(crate) mod machines;
pub(crate) mod sections;
mod tokens;

use ratatui::{
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use self::tokens::{ResolvedToken, ResolvedTokenKind, SpaceTokenContext};
use super::scrollbar::{render_scrollbar, should_show_scrollbar};
use super::status::{state_dot, state_label, state_label_color};
#[cfg(test)]
use super::text::display_width_u16;
use super::text::{display_width, truncate_end};
#[cfg(test)]
use crate::app::state::AgentPanelSort;
use crate::app::state::Palette;
use crate::app::{AppState, Mode};
use crate::detect::AgentState;
use crate::terminal::TerminalRuntimeRegistry;

#[cfg(test)]
const AGENT_PANEL_HEADER_ROWS: u16 = 3;

pub(crate) struct AgentPanelEntry {
    pub ws_idx: usize,
    pub tab_idx: usize,
    pub pane_id: crate::layout::PaneId,
    pub primary_label: String,
    pub primary_tab_label: Option<String>,
    // Retained only for legacy desktop token/parser characterization tests.
    #[cfg(test)]
    pub pane_label: Option<String>,
    #[cfg(test)]
    pub terminal_title: Option<String>,
    #[cfg(test)]
    pub terminal_title_stripped: Option<String>,
    pub agent_label: Option<String>,
    #[cfg(test)]
    pub agent: Option<crate::detect::Agent>,
    pub state: AgentState,
    pub seen: bool,
    pub state_labels: std::collections::HashMap<String, String>,
    #[cfg(test)]
    pub tokens: std::collections::HashMap<String, String>,
}

#[cfg(test)]
fn agent_panel_sort_label(sort: AgentPanelSort) -> &'static str {
    match sort {
        AgentPanelSort::Spaces => "grouped",
        AgentPanelSort::Priority => "priority",
    }
}

#[cfg(test)]
pub(crate) fn agent_panel_toggle_rect(area: Rect, sort: AgentPanelSort) -> Rect {
    agent_panel_header_label_rect(area, agent_panel_sort_label(sort))
}

#[cfg(test)]
fn agent_panel_header_label_rect(area: Rect, label: &str) -> Rect {
    if area.width == 0 || area.height < 2 {
        return Rect::default();
    }

    let width = display_width_u16(label).min(area.width);
    Rect::new(
        area.x + area.width.saturating_sub(width),
        area.y + 1,
        width,
        1,
    )
}

pub(crate) fn agent_panel_entries(app: &AppState) -> Vec<AgentPanelEntry> {
    agent_panel_entries_with_runtimes(app, None)
}

pub(crate) fn agent_panel_entries_from(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> Vec<AgentPanelEntry> {
    agent_panel_entries_with_runtimes(app, Some(terminal_runtimes))
}

fn agent_panel_entries_with_runtimes(
    app: &AppState,
    terminal_runtimes: Option<&TerminalRuntimeRegistry>,
) -> Vec<AgentPanelEntry> {
    collect_agent_panel_entries_with_runtimes(app, terminal_runtimes)
}

fn collect_agent_panel_entries_with_runtimes(
    _: &AppState,
    _: Option<&TerminalRuntimeRegistry>,
) -> Vec<AgentPanelEntry> {
    Vec::new()
}

pub(super) fn agent_panel_status_key(state: AgentState, seen: bool) -> &'static str {
    match (state, seen) {
        (AgentState::Idle, false) => "done",
        (AgentState::Idle, true) => "idle",
        (AgentState::Working, _) => "working",
        (AgentState::Blocked, _) => "blocked",
        (AgentState::Unknown, _) => "unknown",
    }
}

fn workspace_attention_priority(state: AgentState, seen: bool) -> u8 {
    match (state, seen) {
        (AgentState::Blocked, _) => 4,
        (AgentState::Idle, false) => 3,
        (AgentState::Working, _) => 2,
        (AgentState::Idle, true) => 1,
        (AgentState::Unknown, _) => 0,
    }
}

fn space_aggregate_state(app: &AppState, key: &str) -> (AgentState, bool) {
    app.workspaces
        .iter()
        .filter(|ws| ws.worktree_space().is_some_and(|space| space.key == key))
        .map(|ws| ws.aggregate_state(&app.terminals))
        .max_by_key(|(state, seen)| workspace_attention_priority(*state, *seen))
        .unwrap_or((AgentState::Unknown, true))
}

pub(crate) fn workspace_parent_group_state(
    app: &AppState,
    ws_idx: usize,
) -> Option<(String, bool)> {
    let space = app.workspaces.get(ws_idx)?.worktree_space()?;
    if space.is_linked_worktree {
        return None;
    }
    let member_count = app
        .workspaces
        .iter()
        .filter(|ws| {
            ws.worktree_space()
                .is_some_and(|member| member.key == space.key)
        })
        .count();
    (member_count >= 2).then(|| {
        (
            space.key.clone(),
            app.collapsed_space_keys.contains(&space.key),
        )
    })
}

pub(crate) fn grouped_child_display_label(
    label: &str,
    branch: Option<&str>,
    has_custom_name: bool,
) -> String {
    if has_custom_name {
        return label.to_string();
    }
    let Some(branch) = branch else {
        return label.to_string();
    };
    branch
        .strip_prefix("worktree/")
        .unwrap_or(branch)
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceListEntry {
    Workspace { ws_idx: usize, indented: bool },
}

pub(crate) fn normalized_workspace_scroll(app: &AppState, _area: Rect, requested: usize) -> usize {
    let ws_area = app.spaces_body();
    let body = workspace_list_body_rect(ws_area, false);
    if body.height == 0 {
        return requested;
    }

    if machines::rows(app, false).is_empty() {
        0
    } else {
        requested.min(workspace_list_bottom_start(app, ws_area))
    }
}

pub(crate) fn workspace_list_entries(app: &AppState) -> Vec<WorkspaceListEntry> {
    if app
        .collapsed_sidebar_sections
        .contains(&sections::SectionId::Spaces)
    {
        return Vec::new();
    }
    workspace_list_entries_inner(app, false)
}

fn workspace_list_entries_inner(app: &AppState, force_expanded: bool) -> Vec<WorkspaceListEntry> {
    let mut members_by_key = std::collections::HashMap::<String, Vec<usize>>::new();
    for (ws_idx, ws) in app.workspaces.iter().enumerate() {
        if let Some(space) = ws.worktree_space() {
            members_by_key
                .entry(space.key.clone())
                .or_default()
                .push(ws_idx);
        }
    }
    let grouped_keys = members_by_key
        .iter()
        .filter(|(_, members)| {
            members.len() >= 2
                && members.iter().any(|idx| {
                    app.workspaces
                        .get(*idx)
                        .and_then(|ws| ws.worktree_space())
                        .is_some_and(|space| !space.is_linked_worktree)
                })
        })
        .map(|(key, _)| key.clone())
        .collect::<std::collections::HashSet<_>>();

    let visible_group_idx = if matches!(app.mode, Mode::Navigate) {
        Some(app.selected)
    } else {
        app.active
    };
    let active_group = visible_group_idx.and_then(|idx| {
        app.workspaces
            .get(idx)
            .and_then(|ws| ws.worktree_space())
            .map(|space| space.key.clone())
    });

    let mut emitted_groups = std::collections::HashSet::<String>::new();
    let mut entries = Vec::new();
    for (ws_idx, ws) in app.workspaces.iter().enumerate() {
        let Some(space) = ws
            .worktree_space()
            .filter(|space| grouped_keys.contains(&space.key))
        else {
            entries.push(WorkspaceListEntry::Workspace {
                ws_idx,
                indented: false,
            });
            continue;
        };

        if !emitted_groups.insert(space.key.clone()) {
            continue;
        }

        let Some(members) = members_by_key.get(&space.key) else {
            continue;
        };
        let Some(parent_idx) = members.iter().copied().find(|idx| {
            app.workspaces
                .get(*idx)
                .and_then(|member| member.worktree_space())
                .is_some_and(|member_space| !member_space.is_linked_worktree)
        }) else {
            entries.push(WorkspaceListEntry::Workspace {
                ws_idx,
                indented: false,
            });
            continue;
        };
        let collapsed = !force_expanded && app.collapsed_space_keys.contains(&space.key);
        entries.push(WorkspaceListEntry::Workspace {
            ws_idx: parent_idx,
            indented: false,
        });

        if collapsed {
            if let Some(active_idx) = visible_group_idx
                .filter(|idx| *idx != parent_idx)
                .filter(|_| active_group.as_deref() == Some(space.key.as_str()))
            {
                entries.push(WorkspaceListEntry::Workspace {
                    ws_idx: active_idx,
                    indented: true,
                });
            }
        } else {
            for member_idx in members {
                if *member_idx == parent_idx {
                    continue;
                }
                entries.push(WorkspaceListEntry::Workspace {
                    ws_idx: *member_idx,
                    indented: true,
                });
            }
        }
    }
    entries
}

pub(crate) fn workspace_list_body_rect(area: Rect, has_scrollbar: bool) -> Rect {
    if area.width == 0 || area.height == 0 {
        return Rect::default();
    }

    let body_width = area.width.saturating_sub(u16::from(has_scrollbar));
    Rect::new(area.x, area.y, body_width, area.height)
}

fn workspace_list_visible_count(app: &AppState, area: Rect, scroll: usize) -> usize {
    machines::layout(&machines::rows(app, false), area, scroll)
        .rows
        .len()
}

fn workspace_list_bottom_start(app: &AppState, area: Rect) -> usize {
    machines::bottom_start(&machines::rows(app, false), area.height)
}

pub(crate) fn workspace_list_scroll_metrics(
    app: &AppState,
    area: Rect,
) -> crate::pane::ScrollMetrics {
    let max_scroll = workspace_list_bottom_start(app, area);
    let scroll = app.workspace_scroll.min(max_scroll);
    let viewport_rows = workspace_list_visible_count(app, area, scroll);

    crate::pane::ScrollMetrics {
        offset_from_bottom: max_scroll.saturating_sub(scroll),
        max_offset_from_bottom: max_scroll,
        viewport_rows,
    }
}

pub(crate) fn workspace_list_scrollbar_rect(app: &AppState, area: Rect) -> Option<Rect> {
    let metrics = workspace_list_scroll_metrics(app, area);
    let body = workspace_list_body_rect(area, true);
    (area.width > 1 && should_show_scrollbar(metrics) && body.width > 0 && body.height > 0)
        .then_some(Rect::new(
            area.x + area.width.saturating_sub(1),
            body.y,
            1,
            body.height,
        ))
}

#[cfg(test)]
pub(crate) fn agent_panel_body_rect(area: Rect, has_scrollbar: bool) -> Rect {
    if area.width == 0 || area.height <= AGENT_PANEL_HEADER_ROWS {
        return Rect::default();
    }

    let body_y = area.y.saturating_add(AGENT_PANEL_HEADER_ROWS);
    let body_height = (area.y + area.height).saturating_sub(body_y);
    let body_width = area.width.saturating_sub(u16::from(has_scrollbar));
    Rect::new(area.x, body_y, body_width, body_height)
}

#[cfg(test)]
fn resolved_agent_rows(app: &AppState, entry: &AgentPanelEntry) -> Vec<Vec<ResolvedToken>> {
    let label = entry
        .state_labels
        .get(agent_panel_status_key(entry.state, entry.seen))
        .map(String::as_str)
        .unwrap_or_else(|| state_label(entry.state, entry.seen));
    tokens::agent_rows(&app.sidebar_agents, entry, label)
}

#[cfg(test)]
pub(crate) fn agent_entry_height_in_body(
    app: &AppState,
    entry: &AgentPanelEntry,
    body_height: u16,
) -> u16 {
    (resolved_agent_rows(app, entry)
        .len()
        .max(1)
        .min(u16::MAX as usize) as u16)
        .min(body_height)
}

#[cfg(test)]
pub(crate) fn agent_entry_gap(app: &AppState, entry_idx: usize, entry_count: usize) -> u16 {
    if entry_idx + 1 < entry_count {
        app.sidebar_agents.row_gap
    } else {
        0
    }
}

#[cfg(test)]
fn agent_panel_visible_count_from(app: &AppState, area: Rect, scroll: usize) -> usize {
    let body = agent_panel_body_rect(area, false);
    if body.width == 0 || body.height == 0 {
        return 0;
    }

    let mut used_rows = 0u16;
    let mut visible = 0usize;
    let entries = agent_panel_entries(app);
    for (index, entry) in entries.iter().enumerate().skip(scroll) {
        let height = agent_entry_height_in_body(app, entry, body.height);
        if used_rows.saturating_add(height) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(height);
        visible += 1;
        used_rows = used_rows
            .saturating_add(agent_entry_gap(app, index, entries.len()))
            .min(body.height);
    }
    visible
}

#[cfg(test)]
fn agent_panel_bottom_start(app: &AppState, area: Rect) -> usize {
    let body = agent_panel_body_rect(area, false);
    let entries = agent_panel_entries(app);
    let mut used_rows = 0u16;
    let mut start = entries.len();
    for (index, entry) in entries.iter().enumerate().rev() {
        let gap = agent_entry_gap(app, index, entries.len());
        let needed = agent_entry_height_in_body(app, entry, body.height).saturating_add(gap);
        if used_rows.saturating_add(needed) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(needed);
        start = index;
    }
    start.min(entries.len().saturating_sub(1))
}

#[cfg(test)]
pub(crate) fn agent_panel_scroll_metrics(app: &AppState, area: Rect) -> crate::pane::ScrollMetrics {
    let max_scroll = agent_panel_bottom_start(app, area);
    let scroll = app.agent_panel_scroll.min(max_scroll);
    let viewport_rows = agent_panel_visible_count_from(app, area, scroll);

    crate::pane::ScrollMetrics {
        offset_from_bottom: max_scroll.saturating_sub(scroll),
        max_offset_from_bottom: max_scroll,
        viewport_rows,
    }
}

pub(crate) fn compute_workspace_list_areas(
    app: &AppState,
    _area: Rect,
) -> (Vec<crate::app::state::WorkspaceCardArea>, Vec<()>) {
    (machines::geometry(app).local_cards(app), Vec::new())
}

pub(crate) fn compute_workspace_card_areas(
    app: &AppState,
    area: Rect,
) -> Vec<crate::app::state::WorkspaceCardArea> {
    compute_workspace_list_areas(app, area).0
}

/// Compact mode uses exactly the same section allocation as the full sidebar.
pub(super) fn render_sidebar_collapsed(app: &AppState, frame: &mut Frame, area: Rect) {
    render_sidebar(app, &TerminalRuntimeRegistry::new(), frame, area);
}

pub(crate) fn workspace_drop_indicator_row(
    app: &AppState,
    area: Rect,
    source_ws_idx: usize,
    insert_idx: usize,
) -> Option<u16> {
    if area.height == 0 || area.width == 0 {
        return None;
    }
    let entries = workspace_list_entries(app);
    let source = entries.iter().position(|entry| matches!(entry, WorkspaceListEntry::Workspace { ws_idx, .. } if *ws_idx == source_ws_idx))?;
    let boundary = entries.iter().position(|entry| matches!(entry, WorkspaceListEntry::Workspace { ws_idx, .. } if *ws_idx == insert_idx)).unwrap_or(entries.len());
    if matches!(
        entries.get(boundary),
        Some(WorkspaceListEntry::Workspace { indented: true, .. })
    ) {
        return None;
    }
    if boundary == source || boundary == source + 1 {
        return None;
    }
    let moving_down = source < boundary;
    let WorkspaceListEntry::Workspace { ws_idx, .. } =
        entries.get(if moving_down { boundary - 1 } else { boundary })?;
    let card = app
        .view
        .workspace_card_areas
        .iter()
        .find(|card| card.ws_idx == *ws_idx)?;
    let y = if moving_down {
        card.rect.bottom().saturating_sub(1)
    } else {
        card.rect.y
    };
    (y >= area.y && y < area.bottom()).then_some(y)
}

pub(super) fn render_sidebar(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    frame: &mut Frame,
    area: Rect,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let p = &app.palette;
    let is_navigating = matches!(app.mode, Mode::Navigate);
    let sep_style = if is_navigating {
        Style::default().fg(p.accent)
    } else {
        Style::default().fg(p.surface_dim)
    };

    let sep_x = area.x + area.width.saturating_sub(1);
    let buf = frame.buffer_mut();
    for y in area.y..area.y + area.height {
        buf[(sep_x, y)].set_symbol("│");
        buf[(sep_x, y)].set_style(sep_style);
    }

    let ws_area = app.spaces_body();
    render_workspace_list(app, terminal_runtimes, frame, ws_area, is_navigating);
    render_section_headers(app, frame);
    integrations::render(app, frame, area);
    render_sidebar_toggle(app, frame, area, app.sidebar_collapsed, p);
}

fn render_section_headers(app: &AppState, frame: &mut Frame) {
    use sections::SectionId;
    let sources = app.integration_views.configured_sources();
    let content_width = app.view.sidebar_rect.width.saturating_sub(1);
    let compact = (content_width <= 3).then(|| sections::compact_labels(sources, content_width));
    for section in &app.sidebar_sections.sections {
        let label = match &section.id {
            SectionId::Spaces => continue,
            SectionId::Integration(id) if id == "coven" => {
                if app
                    .integration_views
                    .configured_sources()
                    .iter()
                    .any(|id| id == "Coven")
                {
                    "Coven [coven]".into()
                } else {
                    "Coven".into()
                }
            }
            SectionId::Integration(id) if id == "Spaces" || id == "spaces" => {
                format!("{id} [source:{id}]")
            }
            SectionId::Integration(id) => id.clone(),
        };
        let marker = if app.collapsed_sidebar_sections.contains(&section.id) {
            "▸"
        } else {
            "▾"
        };
        let header = section.header;
        let text = if let Some(labels) = &compact {
            let index = match &section.id {
                SectionId::Spaces => Some(0),
                SectionId::Integration(id) => sources
                    .iter()
                    .position(|source| source == id)
                    .map(|i| i + 1),
            };
            let Some(short) = index.and_then(|i| labels.get(i)) else {
                continue;
            };
            if header.width == 1 {
                short.clone()
            } else {
                format!("{marker}{short}")
            }
        } else {
            format!("{marker} {label}")
        };
        frame.render_widget(
            Paragraph::new(crate::annotations::render_text(
                &text,
                header.width as usize,
            ))
            .style(Style::default().fg(app.palette.overlay0)),
            header,
        );
    }
}

fn resolved_token_spans(
    resolved: &[ResolvedToken],
    state_icon: (&str, Style),
    state_text_style: Style,
    workspace_style: Style,
    secondary_style: Style,
    custom_style: Style,
    p: &Palette,
    max_width: usize,
) -> Vec<Span<'static>> {
    let fixed_widths = resolved
        .iter()
        .map(|token| match &token.kind {
            ResolvedTokenKind::StateIcon => display_width(state_icon.0),
            ResolvedTokenKind::GitStatus { ahead, behind } => {
                usize::from(*ahead > 0) * display_width(&format!("↑{ahead}"))
                    + usize::from(*behind > 0) * display_width(&format!("↓{behind}"))
                    + usize::from(*ahead > 0 && *behind > 0)
            }
            _ => 0,
        })
        .collect::<Vec<_>>();
    let flexible_widths = resolved
        .iter()
        .map(|token| match &token.kind {
            ResolvedTokenKind::StateText(text)
            | ResolvedTokenKind::Workspace(text)
            | ResolvedTokenKind::Branch(text)
            | ResolvedTokenKind::Custom(text) => display_width(text),
            #[cfg(test)]
            ResolvedTokenKind::Tab(text)
            | ResolvedTokenKind::Pane(text)
            | ResolvedTokenKind::Agent(text)
            | ResolvedTokenKind::TerminalTitle(text) => display_width(text),
            _ => 0,
        })
        .collect::<Vec<_>>();
    let minimum_width = |active: &[bool]| {
        let indices = active
            .iter()
            .enumerate()
            .filter_map(|(index, active)| active.then_some(index))
            .collect::<Vec<_>>();
        let content = indices
            .iter()
            .map(|index| fixed_widths[*index] + usize::from(flexible_widths[*index] > 0))
            .sum::<usize>();
        let separators = indices
            .windows(2)
            .map(|pair| display_width(tokens::separator(&resolved[pair[0]], &resolved[pair[1]])))
            .sum::<usize>();
        content + separators
    };
    let mut active = resolved.iter().map(|_| true).collect::<Vec<_>>();
    if minimum_width(&active) > max_width {
        for (index, width) in flexible_widths.iter().enumerate() {
            if *width > 0 {
                active[index] = false;
            }
        }
        for index in (0..resolved.len()).rev() {
            if flexible_widths[index] == 0 {
                continue;
            }
            active[index] = true;
            if minimum_width(&active) > max_width {
                active[index] = false;
            }
        }
    }
    let visible_indices = active
        .iter()
        .enumerate()
        .filter_map(|(index, active)| active.then_some(index))
        .collect::<Vec<_>>();
    let separator_width = visible_indices
        .windows(2)
        .map(|pair| display_width(tokens::separator(&resolved[pair[0]], &resolved[pair[1]])))
        .sum::<usize>();
    let fixed_width = visible_indices
        .iter()
        .map(|index| fixed_widths[*index])
        .sum::<usize>();
    let mut budgets = flexible_widths
        .iter()
        .enumerate()
        .map(|(index, width)| usize::from(active[index] && *width > 0))
        .collect::<Vec<_>>();
    let minimum = budgets.iter().sum::<usize>();
    let mut remaining = max_width
        .saturating_sub(separator_width + fixed_width)
        .saturating_sub(minimum);
    while remaining > 0 {
        let mut grew = false;
        for (budget, width) in budgets.iter_mut().zip(&flexible_widths) {
            if *budget > 0 && *budget < *width {
                *budget += 1;
                remaining -= 1;
                grew = true;
                if remaining == 0 {
                    break;
                }
            }
        }
        if !grew {
            break;
        }
    }
    let mut spans = Vec::new();
    for (position, index) in visible_indices.iter().copied().enumerate() {
        let token = &resolved[index];
        if position > 0 {
            let previous = &resolved[visible_indices[position - 1]];
            spans.push(Span::styled(
                tokens::separator(previous, token),
                Style::default().fg(p.overlay0).add_modifier(Modifier::DIM),
            ));
        }
        match &token.kind {
            ResolvedTokenKind::StateIcon => {
                spans.push(Span::styled(
                    state_icon.0.to_string(),
                    apply_token_style(state_icon.1, token.style),
                ));
            }
            ResolvedTokenKind::StateText(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(state_text_style, token.style),
                ));
            }
            ResolvedTokenKind::Workspace(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(workspace_style, token.style),
                ));
            }
            ResolvedTokenKind::Branch(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(secondary_style, token.style),
                ));
            }
            ResolvedTokenKind::GitStatus { ahead, behind } => {
                if *ahead > 0 {
                    spans.push(Span::styled(
                        format!("↑{ahead}"),
                        apply_token_style(Style::default().fg(p.green), token.style),
                    ));
                }
                if *ahead > 0 && *behind > 0 {
                    spans.push(Span::styled(
                        " ",
                        apply_token_style(Style::default(), token.style),
                    ));
                }
                if *behind > 0 {
                    spans.push(Span::styled(
                        format!("↓{behind}"),
                        apply_token_style(Style::default().fg(p.red), token.style),
                    ));
                }
            }
            ResolvedTokenKind::Custom(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(custom_style, token.style),
                ));
            }
            #[cfg(test)]
            ResolvedTokenKind::Pane(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(workspace_style, token.style),
                ));
            }
            #[cfg(test)]
            ResolvedTokenKind::Tab(text) | ResolvedTokenKind::Agent(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(secondary_style, token.style),
                ));
            }
            #[cfg(test)]
            ResolvedTokenKind::TerminalTitle(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(custom_style, token.style),
                ));
            }
        }
    }
    spans
}

fn apply_token_style(mut style: Style, patch: crate::config::SidebarTokenStyle) -> Style {
    if let Some(fg) = patch.fg {
        style = style.fg(fg.ratatui());
    }
    if let Some(bold) = patch.bold {
        style = if bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style.remove_modifier(Modifier::BOLD)
        };
    }
    if let Some(dim) = patch.dim {
        style = if dim {
            style.add_modifier(Modifier::DIM)
        } else {
            style.remove_modifier(Modifier::DIM)
        };
    }
    style
}

fn render_workspace_list(
    app: &AppState,
    _terminal_runtimes: &TerminalRuntimeRegistry,
    frame: &mut Frame,
    area: Rect,
    is_navigating: bool,
) {
    let p = &app.palette;
    let dragged_ws_idx = match app.drag.as_ref().map(|drag| &drag.target) {
        Some(crate::app::state::DragTarget::WorkspaceReorder { source_ws_idx, .. }) => {
            Some(*source_ws_idx)
        }
        _ => None,
    };
    let insertion_row = match app.drag.as_ref().map(|drag| &drag.target) {
        Some(crate::app::state::DragTarget::WorkspaceReorder {
            source_ws_idx,
            insert_idx: Some(insert_idx),
            ..
        }) => workspace_drop_indicator_row(app, area, *source_ws_idx, *insert_idx),
        _ => None,
    };

    let list_bottom = area.bottom();

    let metrics = workspace_list_scroll_metrics(app, area);
    let scrollbar_rect = workspace_list_scrollbar_rect(app, area);
    let geometry = &app.view.machine_geometry;

    if let Some(track) = scrollbar_rect {
        render_scrollbar(frame, metrics, track, p.surface_dim, p.overlay0, "▕");
    }

    for card in &geometry.rows {
        let (intent, summary, number) = match &card.row.kind {
            machines::RowKind::Header {
                label,
                folded,
                active,
                runtime,
                ..
            } => {
                let mut rect = card.rect;
                for x in rect.x..rect.right() {
                    frame.buffer_mut()[(x, rect.y)]
                        .set_symbol(" ")
                        .set_style(Style::default());
                }
                if *runtime == machines::RuntimeId::Local {
                    rect.width = rect
                        .width
                        .saturating_sub(app.sidebar_new_button_rect().width);
                }
                let marker = if *folded { "▸" } else { "▾" };
                let label = if rect.width <= 3 {
                    label
                        .chars()
                        .take(if rect.width == 1 {
                            1
                        } else {
                            rect.width.saturating_sub(1)
                        } as usize)
                        .collect::<String>()
                } else {
                    label.clone()
                };
                let text = if rect.width == 1 {
                    label
                } else if rect.width <= 3 {
                    format!("{marker}{label}")
                } else {
                    format!("{marker} {label}{}", if *active { " *" } else { "" })
                };
                frame.render_widget(
                    Paragraph::new(crate::annotations::render_text(&text, rect.width as usize))
                        .style(Style::default().fg(if *active { p.accent } else { p.overlay0 })),
                    rect,
                );
                continue;
            }
            machines::RowKind::Status { message, .. } => {
                frame.render_widget(
                    Paragraph::new(crate::annotations::render_text(
                        message,
                        card.rect.width as usize,
                    ))
                    .style(Style::default().fg(p.overlay0)),
                    card.rect,
                );
                continue;
            }
            machines::RowKind::Workspace {
                intent,
                summary,
                number,
            } => (intent, summary, number),
        };
        let local_index = machines::resolve_local(app, intent);
        let row_y = card.rect.y;
        let row_height = card.rect.height;
        let selected = summary.selected && is_navigating;
        let is_active = summary.active;
        let is_dragged = local_index.is_some() && dragged_ws_idx == local_index;
        let highlighted = selected || is_active || is_dragged;

        if highlighted {
            let bg = if selected {
                p.surface0
            } else if is_dragged {
                p.surface1
            } else {
                p.surface_dim
            };
            let buf = frame.buffer_mut();
            for y in row_y..row_y + row_height {
                if y >= list_bottom {
                    break;
                }
                for x in card.rect.x..card.rect.x + card.rect.width {
                    buf[(x, y)].set_style(Style::default().bg(bg));
                }
            }
        }

        let name_style = if selected || is_active || is_dragged {
            Style::default().fg(p.text).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.subtext0)
        };
        let parent_group = &summary.parent_group;

        if card.rect.width <= 3 {
            // Compact rows must identify even indented/inactive children, never
            // spend the entire clickable width on indentation or status tokens.
            // Numbers match shortcuts in the full visual order, not this viewport.
            let prefix = if card.rect.width < 2 {
                ""
            } else if let Some((_, collapsed)) = parent_group {
                if *collapsed {
                    "▸"
                } else {
                    "▾"
                }
            } else if is_active {
                ">"
            } else {
                " "
            };
            frame.render_widget(
                Paragraph::new(truncate_end(
                    &format!(
                        "{prefix}{}",
                        number
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| summary.label.clone())
                    ),
                    card.rect.width as usize,
                ))
                .style(name_style),
                Rect::new(card.rect.x, row_y, card.rect.width, 1),
            );
            continue;
        }

        let display_label = &summary.label;
        let (display_state, display_seen) = (summary.state, summary.seen);
        let state_icon = state_dot(display_state, display_seen, p);
        let state_text_style = Style::default()
            .fg(state_label_color(display_state, display_seen, p))
            .add_modifier(Modifier::DIM);
        let branch_style = Style::default().fg(if selected || is_active {
            p.mauve
        } else {
            p.overlay0
        });
        let rows = tokens::space_rows(
            &app.sidebar_spaces,
            SpaceTokenContext {
                workspace: display_label,
                branch: summary.branch.as_deref(),
                state_text: state_label(display_state, display_seen),
                ahead_behind: summary.ahead_behind,
                tokens: &summary.tokens,
                suppress_git_details: summary.indented,
            },
        );

        for (row_index, resolved) in rows.iter().enumerate() {
            if row_index as u16 >= row_height || row_y + row_index as u16 >= list_bottom {
                break;
            }
            let mut spans = Vec::new();
            if row_index == 0 {
                if summary.indented {
                    spans.push(Span::raw("   "));
                } else if let Some((_, collapsed)) = parent_group.as_ref() {
                    spans.push(Span::styled(
                        if *collapsed { "▸" } else { "▾" },
                        Style::default().fg(p.accent),
                    ));
                    spans.push(Span::raw(" "));
                } else {
                    spans.push(Span::raw(" "));
                }
            } else {
                spans.push(Span::raw(if summary.indented { "     " } else { "   " }));
            }
            let prefix_width = if row_index == 0 {
                if summary.indented {
                    3
                } else if parent_group.is_some() {
                    2
                } else {
                    1
                }
            } else if summary.indented {
                5
            } else {
                3
            };
            spans.extend(resolved_token_spans(
                resolved,
                state_icon,
                state_text_style,
                name_style,
                branch_style,
                branch_style,
                p,
                card.rect.width.saturating_sub(prefix_width) as usize,
            ));
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(card.rect.x, row_y + row_index as u16, card.rect.width, 1),
            );
        }
    }

    if let Some(y) = insertion_row.filter(|y| *y < list_bottom) {
        let indicator_right = scrollbar_rect
            .map(|rect| rect.x)
            .unwrap_or(area.x + area.width);
        let buf = frame.buffer_mut();
        for x in area.x..indicator_right {
            buf[(x, y)].set_symbol("─");
            buf[(x, y)].set_style(Style::default().fg(p.accent));
        }
    }

    if app.mouse_capture {
        let new_rect = app.sidebar_new_button_rect();
        if new_rect != Rect::default() {
            frame.render_widget(
                Paragraph::new(Span::styled("new", Style::default().fg(p.overlay0)))
                    .alignment(Alignment::Right),
                new_rect,
            );
        }

        let menu_rect = app.global_launcher_rect();
        if menu_rect != Rect::default() {
            let menu_line = if menu_rect.width <= 3 {
                Line::from(vec![Span::styled(
                    "m",
                    Style::default().fg(if app.global_menu_attention_badge_visible() {
                        p.accent
                    } else {
                        p.overlay0
                    }),
                )])
            } else if app.global_menu_attention_badge_visible() {
                Line::from(vec![
                    Span::styled(
                        "● ",
                        Style::default().fg(p.accent).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("menu", Style::default().fg(p.overlay0)),
                ])
            } else {
                Line::from(vec![Span::styled("menu", Style::default().fg(p.overlay0))])
            };
            frame.render_widget(Paragraph::new(menu_line), menu_rect);
        }
    }
}

pub(crate) fn collapsed_sidebar_toggle_rect(area: Rect) -> Rect {
    let bottom_y = area.y + area.height.saturating_sub(1);
    let content_w = area.width.saturating_sub(1);
    if content_w == 0 || area.height < 2 {
        return Rect::default();
    }
    let x = area.x + content_w / 2;
    Rect::new(x, bottom_y, 1, 1)
}

pub(crate) fn expanded_sidebar_toggle_rect(area: Rect) -> Rect {
    if area.width <= 1 || area.height < 2 {
        return Rect::default();
    }
    Rect::new(
        area.x + area.width.saturating_sub(2),
        area.y + area.height.saturating_sub(1),
        1,
        1,
    )
}

fn render_sidebar_toggle(
    app: &AppState,
    frame: &mut Frame,
    area: Rect,
    collapsed: bool,
    p: &Palette,
) {
    let toggle_area = if collapsed {
        collapsed_sidebar_toggle_rect(area)
    } else {
        expanded_sidebar_toggle_rect(area)
    };
    if toggle_area == Rect::default() {
        return;
    }
    let icon = if collapsed { "»" } else { "«" };
    let icon_style = if collapsed && app.global_menu_attention_badge_visible() {
        Style::default().fg(p.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(p.overlay0)
    };
    frame.render_widget(Paragraph::new(Span::styled(icon, icon_style)), toggle_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{detect::Agent, workspace::Workspace};
    use ratatui::{backend::TestBackend, Terminal};

    fn project_sidebar(app: &mut AppState, area: Rect) {
        app.view.sidebar_rect = area;
        app.compute_sidebar_sections(area);
        app.view.machine_geometry = machines::geometry(app);
        app.view.workspace_card_areas = app.view.machine_geometry.local_cards(app);
    }

    fn assert_generic_empty_lower_panel(app: &mut AppState, area: Rect) {
        project_sidebar(app, area);
        app.compute_integration_views_snapshot(std::time::Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                if app.sidebar_collapsed {
                    render_sidebar_collapsed(app, frame, area);
                } else {
                    render_sidebar(app, &TerminalRuntimeRegistry::new(), frame, area);
                }
            })
            .unwrap();
        let lower = app.integration_views_area();
        let text = (lower.y..lower.bottom())
            .map(|y| row_text(terminal.backend().buffer(), y, lower.width))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(app.sidebar_sections.sections.len(), 1);
        assert_eq!(
            app.sidebar_sections.sections[0].id,
            sections::SectionId::Spaces
        );
        assert!(!text.contains("Integrations"));
        assert!(!text.contains("agents"));
        assert!(!text.contains("pi"));
        assert!(!text.contains("claude"));
        assert!(!text.contains("No integrations configured"));
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16, width: u16) -> String {
        (0..width)
            .map(|x| buffer[(x, row)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn find_symbol_x(buffer: &ratatui::buffer::Buffer, row: u16, width: u16, symbol: &str) -> u16 {
        (0..width)
            .find(|x| buffer[(*x, row)].symbol() == symbol)
            .unwrap_or_else(|| {
                panic!(
                    "missing symbol {symbol:?} in row {}",
                    row_text(buffer, row, width)
                )
            })
    }

    #[test]
    fn workspace_header_places_menu_above_spaces_and_new_without_padding() {
        let mut app = crate::app::state::AppState::test_new();
        app.mouse_capture = true;
        app.view.sidebar_rect = Rect::new(0, 0, 16, 12);
        let area = app.view.sidebar_rect;
        project_sidebar(&mut app, area);
        let ws_area = app.spaces_body();
        let mut terminal = Terminal::new(TestBackend::new(16, 12)).unwrap();

        terminal
            .draw(|frame| {
                render_sidebar(
                    &app,
                    &TerminalRuntimeRegistry::new(),
                    frame,
                    app.view.sidebar_rect,
                )
            })
            .unwrap();

        assert!(row_text(terminal.backend().buffer(), 0, ws_area.width).starts_with("menu"));
        let spaces_row = row_text(terminal.backend().buffer(), 1, ws_area.width);
        assert!(spaces_row.starts_with("▾ Local"));
        assert!(spaces_row.ends_with("new"));
        assert_eq!(app.global_launcher_rect().y, 0);
        assert_eq!(app.sidebar_new_button_rect().y, 1);
        assert_eq!(ws_area.y, 1);
    }

    #[test]
    fn detected_working_agent_does_not_populate_integrations() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        app.active = Some(0);
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal_state = app.terminals.get_mut(&terminal_id).unwrap();
        terminal_state.set_fallback_agent_for_test(Some(Agent::Pi));
        terminal_state.state = AgentState::Working;

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 26, 20));
    }

    #[test]
    fn legacy_agent_occurrence_styles_do_not_populate_integrations() {
        let config: crate::config::Config = toml::from_str(
            r##"
[ui.sidebar.agents]
rows = [[{ token = "workspace", bold = false }, { token = "agent", dim = false }]]
"##,
        )
        .unwrap();
        let mut app = crate::app::state::AppState::test_new();
        app.sidebar_agents = config.ui.sidebar.agents;
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        app.active = Some(0);
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.terminals
            .get_mut(&terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 26, 20));
    }

    #[test]
    fn default_space_workspace_style_tracks_active_state() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.active = Some(0);
        app.mode = Mode::Terminal;
        let area = Rect::new(0, 0, 26, 20);
        project_sidebar(&mut app, area);
        let first_row = app.view.workspace_card_areas[0].rect.y;
        let second_row = app.view.workspace_card_areas[1].rect.y;
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();

        let active = buffer[(find_symbol_x(buffer, first_row, 25, "o"), first_row)].style();
        assert_eq!(active.fg, Some(app.palette.text));
        assert!(active.add_modifier.contains(Modifier::BOLD));
        assert!(!active.add_modifier.contains(Modifier::DIM));
        assert_eq!(active.bg, Some(app.palette.surface_dim));

        let inactive = buffer[(find_symbol_x(buffer, second_row, 25, "t"), second_row)].style();
        assert_eq!(inactive.fg, Some(app.palette.subtext0));
        assert!(!inactive
            .add_modifier
            .intersects(Modifier::BOLD | Modifier::DIM));
        assert_eq!(inactive.bg, Some(ratatui::style::Color::Reset));
    }

    #[test]
    fn space_occurrence_style_applies_without_styling_separator() {
        let config: crate::config::Config = toml::from_str(
            r##"
[ui.sidebar.spaces]
rows = [[{ token = "$hype", fg = "#abcdef", bold = true, dim = false }, "workspace"]]
"##,
        )
        .unwrap();
        let mut app = crate::app::state::AppState::test_new();
        app.sidebar_spaces = config.ui.sidebar.spaces;
        app.workspaces = vec![Workspace::test_new("one")];
        app.active = Some(0);
        app.mode = Mode::Terminal;
        app.workspaces[0].metadata_tokens.patch(
            std::collections::HashMap::from([("hype".into(), Some("HI".into()))]),
            None,
            std::time::Instant::now(),
        );

        let area = Rect::new(0, 0, 26, 20);
        project_sidebar(&mut app, area);
        let row = app.view.workspace_card_areas[0].rect.y;
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let h = buffer[(find_symbol_x(buffer, row, 25, "H"), row)].style();
        let i = buffer[(find_symbol_x(buffer, row, 25, "I"), row)].style();
        let separator = buffer[(find_symbol_x(buffer, row, 25, "·"), row)].style();

        for style in [h, i] {
            assert_eq!(style.fg, Some(ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)));
            assert!(style.add_modifier.contains(Modifier::BOLD));
            assert!(!style.add_modifier.contains(Modifier::DIM));
            assert_eq!(style.bg, Some(app.palette.surface_dim));
        }
        assert_eq!(separator.fg, Some(app.palette.overlay0));
        assert!(separator.add_modifier.contains(Modifier::DIM));
        assert!(!separator.add_modifier.contains(Modifier::BOLD));
        assert_eq!(separator.bg, Some(app.palette.surface_dim));
    }

    #[test]
    fn occurrence_foreground_flattens_composite_git_status_colors() {
        let config: crate::config::Config = toml::from_str(
            r##"[ui.sidebar.spaces]
rows = [[{ token = "git_status", fg = "#123456" }]]
"##,
        )
        .unwrap();
        let spans = resolved_token_spans(
            &[ResolvedToken {
                kind: ResolvedTokenKind::GitStatus {
                    ahead: 2,
                    behind: 1,
                },
                style: config.ui.sidebar.spaces.rows[0][0].parts().1,
            }],
            ("", Style::default()),
            Style::default(),
            Style::default(),
            Style::default(),
            Style::default(),
            &crate::app::state::AppState::test_new().palette,
            20,
        );

        assert_eq!(
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "↑2 ↓1"
        );
        assert!(spans
            .iter()
            .all(|span| { span.style.fg == Some(ratatui::style::Color::Rgb(0x12, 0x34, 0x56)) }));
    }

    #[test]
    fn legacy_agent_row_gap_does_not_populate_integrations() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.ensure_test_terminals();
        for (workspace, agent) in app.workspaces.iter().zip([Agent::Pi, Agent::Claude]) {
            let pane_id = workspace.tabs[0].root_pane;
            let terminal_id = workspace.tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(agent));
        }
        app.sidebar_agents.rows = vec![vec![crate::config::AgentSidebarToken::Agent]];
        assert_eq!(app.sidebar_agents.row_gap, 0);

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 26, 20));
    }

    #[test]
    fn legacy_agent_tab_tokens_do_not_populate_integrations() {
        let mut app = crate::app::state::AppState::test_new();
        let mut workspace = Workspace::test_new("very-long-workspace-name");
        let tab_idx = workspace.test_add_tab(Some("logs"));
        let pane_id = workspace.tabs[tab_idx].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[tab_idx].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.terminals
            .get_mut(&terminal_id)
            .unwrap()
            .set_fallback_agent_for_test(Some(Agent::Pi));
        app.sidebar_agents.rows = vec![vec![
            crate::config::AgentSidebarToken::StateIcon,
            crate::config::AgentSidebarToken::Workspace,
            crate::config::AgentSidebarToken::Tab,
        ]];

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 26, 20));
    }

    #[test]
    fn native_pane_labels_do_not_populate_integrations() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("workspace-name");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_fallback_agent_for_test(Some(Agent::Claude));
        terminal.set_manual_label("reviewer".into());

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 26, 20));
    }

    #[test]
    fn native_title_stays_out_of_integrations_and_token_truncation_is_bounded() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.terminals.get_mut(&terminal_id).unwrap();
        terminal.set_fallback_agent_for_test(Some(Agent::Claude));
        terminal.set_terminal_title(Some("⠋ 修复🙂标题很长".into()));
        app.sidebar_agents.rows = vec![vec![
            crate::config::AgentSidebarToken::TerminalTitleStripped,
        ]];

        assert_generic_empty_lower_panel(&mut app, Rect::new(0, 0, 10, 12));

        let spans = resolved_token_spans(
            &[ResolvedToken::unstyled(ResolvedTokenKind::TerminalTitle(
                "修复🙂标题很长".into(),
            ))],
            ("", Style::default()),
            Style::default(),
            Style::default(),
            Style::default(),
            Style::default(),
            &app.palette,
            8,
        );
        let text = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(display_width(&text) <= 8, "resolved title: {text:?}");
    }

    #[test]
    fn oversized_space_layout_is_clipped_to_the_section_body() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]; 20];
        let area = Rect::new(0, 0, 20, 12);
        project_sidebar(&mut app, area);
        let workspace_area = app.spaces_body();
        let body = workspace_list_body_rect(workspace_area, false);

        let metrics = workspace_list_scroll_metrics(&app, workspace_area);
        let (cards, _) = compute_workspace_list_areas(&app, area);

        // Both the Local heading and the clipped first card occupy the stream.
        assert_eq!(metrics.viewport_rows, 2);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].ws_idx, 0);
        assert_eq!(cards[0].rect.y, body.y + 1);
        assert_eq!(cards[0].rect.height, body.height - 1);
        assert_eq!(cards[0].rect.bottom(), body.bottom());
        assert_eq!(metrics.max_offset_from_bottom, 2);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        for y in cards[0].rect.y..cards[0].rect.bottom() {
            assert!(row_text(terminal.backend().buffer(), y, area.width).contains("one"));
        }
        assert!(!row_text(
            terminal.backend().buffer(),
            cards[0].rect.bottom(),
            area.width
        )
        .contains("one"));
        for (scroll, expected_workspace) in [(1, 0), (2, 1)] {
            app.workspace_scroll = normalized_workspace_scroll(&app, area, scroll);
            let scrolled = compute_workspace_card_areas(&app, area);
            assert_eq!(scrolled.len(), 1);
            assert_eq!(scrolled[0].ws_idx, expected_workspace);
            assert_eq!(scrolled[0].rect.y, body.y);
            assert_eq!(scrolled[0].rect.height, body.height);
            assert_eq!(
                workspace_list_scroll_metrics(&app, workspace_area).viewport_rows,
                1
            );
        }
    }

    #[test]
    fn compact_machine_header_keeps_identity_cells_and_active_color_above_scrollbar() {
        for (content_width, expected) in [(1, "L"), (2, "▾L"), (3, "▾Lo")] {
            for active in [false, true] {
                let mut app = AppState::test_new();
                app.workspaces = (0..12)
                    .map(|n| Workspace::test_new(&format!("workspace-{n}")))
                    .collect();
                app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
                app.sidebar_spaces.row_gap = 0;
                app.sidebar_collapsed = true;
                app.active = active.then_some(0);
                let area = Rect::new(0, 0, content_width + 1, 5);
                project_sidebar(&mut app, area);
                let geometry = &app.view.machine_geometry;
                let header = &geometry.rows[0];
                assert_eq!(header.rect.width, content_width);
                assert!(matches!(
                    geometry.hit(header.rect.right() - 1, header.rect.y),
                    Some(machines::RowKind::Header { .. })
                ));
                let mut terminal =
                    Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
                terminal
                    .draw(|frame| {
                        render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area)
                    })
                    .unwrap();
                assert_eq!(
                    row_text(terminal.backend().buffer(), header.rect.y, content_width),
                    expected
                );
                assert_eq!(
                    terminal.backend().buffer()[(header.rect.x, header.rect.y)].fg,
                    if active {
                        app.palette.accent
                    } else {
                        app.palette.overlay0
                    }
                );
                let track = workspace_list_scrollbar_rect(&app, app.spaces_body());
                assert_eq!(track.is_some(), content_width > 1);
                if let Some(track) = track {
                    assert_eq!(geometry.rows[1].rect.right(), track.x);
                    assert_eq!(
                        terminal.backend().buffer()[(track.x, header.rect.bottom())].symbol(),
                        "▕"
                    );
                }
            }
        }
    }

    #[test]
    fn render_sidebar_toggle_draws_expanded_collapse_icon() {
        let app = crate::app::state::AppState::test_new();
        let area = Rect::new(0, 0, 26, 20);
        let mut terminal =
            Terminal::new(TestBackend::new(26, 20)).expect("test terminal should initialize");

        terminal
            .draw(|frame| render_sidebar_toggle(&app, frame, area, false, &app.palette))
            .expect("sidebar toggle should render");

        let toggle = expanded_sidebar_toggle_rect(area);
        assert_eq!(
            terminal.backend().buffer()[(toggle.x, toggle.y)].symbol(),
            "«"
        );
    }

    #[test]
    fn expanded_sidebar_toggle_sits_inside_sidebar_content() {
        let area = Rect::new(0, 0, 26, 20);
        let toggle = expanded_sidebar_toggle_rect(area);

        assert_eq!(toggle.x, area.x + area.width - 2);
        assert_eq!(toggle.y, area.y + area.height - 1);
    }

    #[test]
    fn collapsed_sidebar_does_not_number_native_agents() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.ensure_test_terminals();

        for ws_idx in 0..app.workspaces.len() {
            let pane = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            app.terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(Agent::Claude));
        }

        let area = Rect::new(0, 0, 4, 12);
        app.sidebar_collapsed = true;
        assert_generic_empty_lower_panel(&mut app, area);
    }

    #[test]
    fn collapsed_sidebar_does_not_show_native_status_for_ten_agents() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = (1..=10)
            .map(|idx| Workspace::test_new(&format!("workspace-{idx}")))
            .collect();
        app.ensure_test_terminals();

        for ws_idx in 0..app.workspaces.len() {
            let pane = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            app.terminals
                .get_mut(&terminal_id)
                .unwrap()
                .set_fallback_agent_for_test(Some(Agent::Claude));
        }

        let area = Rect::new(0, 0, 4, 25);
        app.sidebar_collapsed = true;
        assert_generic_empty_lower_panel(&mut app, area);
    }

    #[test]
    fn section_layout_reserves_global_rows_at_tiny_heights() {
        let ids = sections::identities(&["coven".into()]);
        let layout = sections::compute(Rect::new(0, 0, 20, 5), &ids, &Default::default(), 1);
        assert_eq!(layout.menu, Rect::new(0, 0, 19, 1));
        assert_eq!(layout.toggle, Rect::new(0, 4, 19, 1));
        assert_eq!(
            layout.sections[0].id,
            sections::SectionId::Integration("coven".into())
        );
        assert_eq!(layout.sections[0].body, Rect::new(0, 2, 19, 2));
    }

    #[test]
    fn sidebar_section_divider_is_hidden_for_tiny_heights() {
        let layout = sections::compute(
            Rect::new(0, 0, 20, 5),
            &[sections::SectionId::Spaces],
            &Default::default(),
            0,
        );
        assert_eq!(layout.sections[0].body.height, 2);
    }

    #[test]
    fn grouped_child_label_keeps_custom_workspace_name() {
        assert_eq!(
            grouped_child_display_label("renamed issue", Some("worktree/issue-137"), true),
            "renamed issue"
        );
    }

    #[test]
    fn grouped_child_label_uses_short_branch_for_auto_named_workspace() {
        assert_eq!(
            grouped_child_display_label("kitsune-issue", Some("worktree/issue-137"), false),
            "issue-137"
        );
    }

    #[test]
    fn workspace_list_truncates_cjk_branch_without_panic() {
        let mut app = crate::app::state::AppState::test_new();
        let mut ws = Workspace::test_new("repo");
        ws.cached_git_branch = Some("feature/中文-分支-644".into());
        app.workspaces = vec![ws];
        app.active = Some(0);
        app.selected = 0;
        app.mode = Mode::Terminal;
        project_sidebar(&mut app, Rect::new(0, 0, 15, 6));
        assert_eq!(app.view.workspace_card_areas.len(), 1);

        let mut terminal = Terminal::new(TestBackend::new(15, 6)).expect("test terminal");
        let runtimes = crate::terminal::TerminalRuntimeRegistry::new();

        terminal
            .draw(|frame| {
                render_workspace_list(&app, &runtimes, frame, Rect::new(0, 0, 15, 6), false)
            })
            .expect("workspace list should render");
        let card = app.view.workspace_card_areas[0];
        assert!(row_text(terminal.backend().buffer(), card.rect.y, 15).contains("repo"));
    }

    fn workspace_with_worktree_space(
        name: &str,
        key: Option<&str>,
        checkout_key: &str,
    ) -> crate::workspace::Workspace {
        let mut ws = crate::workspace::Workspace::test_new(name);
        if let Some(key) = key {
            ws.worktree_space = Some(crate::workspace::WorktreeSpaceMembership {
                key: key.into(),
                label: "kitsune".into(),
                repo_root: std::path::PathBuf::from("/repo/kitsune"),
                checkout_path: std::path::PathBuf::from(checkout_key),
                is_linked_worktree: name != "main",
            });
        }
        ws
    }

    fn workspace_with_git_space(name: &str, key: &str) -> crate::workspace::Workspace {
        let mut ws = crate::workspace::Workspace::test_new(name);
        ws.cached_git_space = Some(crate::workspace::GitSpaceMetadata {
            key: key.into(),
            checkout_key: format!("/repo/{name}"),
            label: "kitsune".into(),
            repo_root: std::path::PathBuf::from(format!("/repo/{name}")),
            is_linked_worktree: false,
        });
        ws
    }

    #[test]
    fn parent_workspace_row_stays_clickable_when_grouped() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];
        app.sidebar_spaces.row_gap = 1;

        app.compute_sidebar_sections(Rect::new(0, 0, 30, 20));
        let (cards, headers) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 20));

        assert!(headers.is_empty());
        assert_eq!(cards[0].ws_idx, 0);
        assert!(!cards[0].indented);
        assert_eq!(cards[1].ws_idx, 1);
        assert!(cards[1].indented);
        assert_eq!(cards[1].rect.y, cards[0].rect.y + cards[0].rect.height + 1);
    }

    #[test]
    fn space_row_gap_preserves_compact_worktree_children() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
            workspace_with_worktree_space("review", Some("repo-key"), "/repo/kitsune-review"),
            Workspace::test_new("notes"),
        ];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.sidebar_spaces.row_gap = 2;

        app.compute_sidebar_sections(Rect::new(0, 0, 30, 30));
        let (spacious, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 30));
        assert_eq!(
            spacious[1].rect.y,
            spacious[0].rect.y + spacious[0].rect.height + 2
        );
        assert_eq!(
            spacious[2].rect.y,
            spacious[1].rect.y + spacious[1].rect.height
        );
        assert_eq!(
            spacious[3].rect.y,
            spacious[2].rect.y + spacious[2].rect.height + 2
        );
        let spacious_metrics = workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 2));
        // The two-line viewport holds Local + parent; the trailing parent gap
        // consumes the remaining budget only after both entries are visible.
        assert_eq!(spacious_metrics.viewport_rows, 2);
        assert_eq!(spacious_metrics.max_offset_from_bottom, 4);
        app.workspace_scroll = 1;
        assert_eq!(
            workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 2)).viewport_rows,
            1
        );
        app.workspace_scroll = 0;

        app.sidebar_spaces.row_gap = 0;
        let (packed, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 30));
        assert!(packed
            .windows(2)
            .all(|pair| pair[1].rect.y == pair[0].rect.y + pair[0].rect.height));
        let packed_metrics = workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 2));
        assert_eq!(packed_metrics.viewport_rows, 2);
        assert_eq!(packed_metrics.max_offset_from_bottom, 3);
        app.workspace_scroll = 1;
        assert_eq!(
            workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 2)).viewport_rows,
            2
        );
    }

    #[test]
    fn packed_workspace_drag_indicator_overlays_an_internal_boundary() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            Workspace::test_new("a"),
            Workspace::test_new("b"),
            Workspace::test_new("c"),
        ];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.sidebar_spaces.row_gap = 0;
        let area = Rect::new(0, 0, 30, 20);
        project_sidebar(&mut app, area);
        let list_area = app.spaces_body();
        let indicator_row = workspace_drop_indicator_row(&app, list_area, 0, 2).unwrap();
        assert_eq!(indicator_row, app.view.workspace_card_areas[1].rect.y);
        app.drag = Some(crate::app::state::DragState {
            target: crate::app::state::DragTarget::WorkspaceReorder {
                source_ws_idx: 0,
                insert_idx: Some(2),
            },
        });

        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                render_workspace_list(
                    &app,
                    &TerminalRuntimeRegistry::new(),
                    frame,
                    list_area,
                    false,
                )
            })
            .unwrap();

        assert_eq!(
            terminal.backend().buffer()[(list_area.x, indicator_row)].symbol(),
            "─"
        );
    }

    #[test]
    fn linked_only_worktree_members_do_not_form_parentless_group() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
            workspace_with_worktree_space("review", Some("repo-key"), "/repo/kitsune-review"),
        ];

        let entries = workspace_list_entries(&app);

        assert_eq!(
            entries,
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false
                },
            ]
        );
    }

    #[test]
    fn compact_space_group_scroll_clamps_when_all_entries_fit() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("one", Some("repo-key"), "/repo/kitsune-one"),
            workspace_with_worktree_space("two", Some("repo-key"), "/repo/kitsune-two"),
        ];
        let area = Rect::new(0, 0, 30, 20);
        app.compute_sidebar_sections(area);
        app.workspace_scroll = normalized_workspace_scroll(&app, area, 2);

        let (cards, headers) = compute_workspace_list_areas(&app, area);

        assert!(headers.is_empty());
        assert_eq!(app.workspace_scroll, 0);
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[2].ws_idx, 2);
    }

    #[test]
    fn workspace_scroll_metrics_count_display_entries_not_raw_workspaces() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
            Workspace::test_new("notes"),
        ];
        for workspace in &mut app.workspaces {
            workspace.cached_git_branch = Some("main".into());
        }
        app.collapsed_space_keys.insert("repo-key".into());
        app.active = None;
        app.mode = Mode::Terminal;

        let ws_area = Rect::new(0, 0, 30, 1);
        let metrics = workspace_list_scroll_metrics(&app, ws_area);

        assert_eq!(metrics.viewport_rows, 1);
        // Local + parent + notes are three display entries. The collapsed
        // worktree child contributes no entry, but the machine heading does.
        assert_eq!(workspace_list_entries(&app).len(), 2);
        assert_eq!(metrics.max_offset_from_bottom, 2);
        assert_eq!(metrics.offset_from_bottom, 2);
    }

    #[test]
    fn workspace_scroll_offset_applies_to_group_children() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
            Workspace::test_new("notes"),
        ];
        app.active = None;
        app.mode = Mode::Terminal;
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.sidebar_spaces.row_gap = 0;

        // A one-row native viewport makes each offset observable: heading,
        // parent, child, then notes. Offsets are stream entries, not raw indices.
        let area = Rect::new(0, 0, 30, 3);
        app.compute_sidebar_sections(area);
        assert_eq!(app.spaces_body().height, 1);
        assert!(compute_workspace_card_areas(&app, area).is_empty());
        for (scroll, expected_workspace) in [(1, 0), (2, 1), (3, 2)] {
            app.workspace_scroll = normalized_workspace_scroll(&app, area, scroll);
            assert_eq!(app.workspace_scroll, scroll);
            let (cards, headers) = compute_workspace_list_areas(&app, area);
            assert!(headers.is_empty());
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].ws_idx, expected_workspace);
            assert_eq!(cards[0].indented, expected_workspace == 1);
        }

        app.collapsed_space_keys.insert("repo-key".into());
        app.workspace_scroll = normalized_workspace_scroll(&app, area, 2);
        let (cards, headers) = compute_workspace_list_areas(&app, area);
        assert!(headers.is_empty());
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].ws_idx, 2);
    }

    #[test]
    fn workspace_list_entries_group_multiple_workspaces_in_same_git_space() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_group_non_contiguous_explicit_members() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_git_space("normal", "other-key"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 2,
                    indented: true,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_do_not_group_normal_git_workspaces() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_git_space("one", "repo-key"),
            workspace_with_git_space("two", "repo-key"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_do_not_auto_attach_normal_git_workspace_to_group() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_git_space("scratch", "repo-key"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 2,
                    indented: true,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_leave_single_git_and_non_git_workspaces_flat() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_git_space("one", "repo-key"),
            workspace_with_worktree_space("notes", None, "/notes"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn collapsed_group_hides_inactive_children_but_keeps_active_visible() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];
        app.active = Some(1);
        app.mode = Mode::Terminal;
        app.collapsed_space_keys.insert("repo-key".into());

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );

        app.active = None;
        app.mode = Mode::Terminal;
        assert_eq!(
            workspace_list_entries(&app),
            vec![WorkspaceListEntry::Workspace {
                ws_idx: 0,
                indented: false,
            }]
        );
    }

    #[test]
    fn collapsed_group_keeps_selected_child_visible_in_navigate_mode() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/kitsune"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/kitsune-issue"),
        ];
        app.mode = Mode::Navigate;
        app.selected = 1;
        app.active = Some(1);
        app.collapsed_space_keys.insert("repo-key".into());

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );
    }
}
