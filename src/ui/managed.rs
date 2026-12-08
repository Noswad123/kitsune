use crate::app::{
    managed_view::{connect_rects, DisplayedManaged, SelectedContent},
    state::ViewLayout,
    AppState,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Clear, Paragraph},
    Frame,
};

pub(super) fn compute(app: &mut AppState, area: Rect) {
    let mobile = super::is_mobile_width(area, app.mobile_width_threshold);
    let width = if mobile {
        0
    } else if app.sidebar_collapsed {
        super::COLLAPSED_WIDTH
    } else {
        app.sidebar_width
            .clamp(app.sidebar_min_width, app.sidebar_max_width)
    };
    let [sidebar, main] =
        Layout::horizontal([Constraint::Length(width), Constraint::Min(1)]).areas(area);
    app.view.layout = if mobile {
        ViewLayout::Mobile
    } else {
        ViewLayout::Desktop
    };
    app.view.sidebar_rect = sidebar;
    app.view.terminal_area = main;
    app.view.tab_bar_rect = Rect::default();
    app.view.tab_hit_areas.clear();
    app.view.tab_scroll_left_hit_area = Rect::default();
    app.view.tab_scroll_right_hit_area = Rect::default();
    app.view.new_tab_hit_area = Rect::default();
    app.view.mobile_header_rect = Rect::default();
    app.view.mobile_menu_hit_area = Rect::default();
    app.view.pane_infos.clear();
    app.view.split_borders.clear();
    app.compute_sidebar_sections(sidebar);
    app.workspace_scroll = super::normalized_workspace_scroll(app, sidebar, app.workspace_scroll);
    app.view.machine_geometry = super::sidebar::machines::geometry(app);
    app.view.workspace_card_areas = app.view.machine_geometry.local_cards(app);
    app.compute_integration_views_snapshot(std::time::Instant::now());
    app.managed_view.computed = if mobile {
        None
    } else if let SelectedContent::Managed(selected) = &app.managed_view.presentation.content {
        let geometry = app.managed_view.snapshot.as_ref().map(|snapshot| {
            crate::api::schema::AttachmentGeometry {
                cols: snapshot.area.width,
                rows: snapshot.area.height,
            }
        });
        Some(DisplayedManaged {
            selected: selected.clone(),
            rect: main,
            geometry,
            sequence: app.managed_view.presentation.selection_sequence,
        })
    } else {
        None
    };
}

pub(super) fn render(app: &AppState, frame: &mut Frame) {
    let sidebar = app.view.sidebar_rect;
    if sidebar.width > 0 {
        if app.sidebar_collapsed {
            super::render_sidebar_collapsed(app, frame, sidebar);
        } else {
            super::render_sidebar(
                app,
                &crate::terminal::TerminalRuntimeRegistry::new(),
                frame,
                sidebar,
            );
        }
    }
    let area = app.view.terminal_area;
    frame.render_widget(Clear, area);
    if app.view.layout == ViewLayout::Mobile {
        frame.render_widget(Paragraph::new("Managed content requires desktop width. Connection remains open; widen this client to continue."), area);
    } else if let Some(snapshot) = &app.managed_view.snapshot {
        let width = area.width.min(snapshot.area.width);
        let height = area.height.min(snapshot.area.height);
        for y in 0..height {
            for x in 0..width {
                frame.buffer_mut()[(area.x + x, area.y + y)] = snapshot[(x, y)].clone();
                if unicode_width::UnicodeWidthStr::width(snapshot[(x, y)].symbol())
                    > usize::from(width - x)
                {
                    frame.buffer_mut()[(area.x + x, area.y + y)].set_symbol(" ");
                }
            }
        }
        if !app.managed_view.presentation.outer_control
            && app.managed_view.presentation.connect_dialog.is_none()
        {
            if let Some(cursor) = app
                .managed_view
                .cursor
                .filter(|cursor| cursor.x < width && cursor.y < height)
            {
                frame.set_cursor_position((area.x + cursor.x, area.y + cursor.y));
            }
        }
    } else {
        frame.render_widget(Paragraph::new("Waiting for remote display"), area);
    }
    if app.managed_view.presentation.outer_control && area.height > 0 {
        frame.render_widget(
            Paragraph::new(" OUTER CONTROLS | Esc: remote | Ctrl+/: send literal ").style(
                Style::default()
                    .fg(app.palette.accent)
                    .add_modifier(Modifier::REVERSED),
            ),
            Rect::new(area.x, area.y, area.width, 1),
        );
    }
    if let Some(message) = &app.managed_view.presentation.notice {
        frame.render_widget(
            Paragraph::new(message.as_str()).style(Style::default().fg(app.palette.accent)),
            Rect::new(
                area.x,
                area.bottom().saturating_sub(1),
                area.width,
                area.height.min(1),
            ),
        );
    }
}

pub(super) fn render_connect(app: &AppState, frame: &mut Frame) {
    if app.embedded_app {
        return;
    }
    if !app.managed_active() {
        if let Some(notice) = &app.managed_view.presentation.notice {
            let area = frame.area();
            frame.render_widget(
                Paragraph::new(notice.as_str()).style(Style::default().fg(app.palette.accent)),
                Rect::new(
                    area.x,
                    area.bottom().saturating_sub(1),
                    area.width,
                    area.height.min(1),
                ),
            );
        }
    }
    let Some(dialog) = &app.managed_view.presentation.connect_dialog else {
        return;
    };
    let Some(popup) = super::centered_popup_rect(frame.area(), 64, 13) else {
        return;
    };
    super::dim_background(frame, frame.area());
    let Some(inner) = super::widgets::render_modal_shell(frame, frame.area(), 64, 13, &app.palette)
    else {
        return;
    };
    super::widgets::render_modal_header(
        frame,
        Rect::new(inner.x, inner.y, inner.width, 1),
        "connect machine",
        &app.palette,
    );
    let (fields, connect, cancel) = connect_rects(frame.area());
    for (index, (label, text)) in [
        ("Host", &dialog.host),
        ("Session", &dialog.session),
        ("Binary", &dialog.binary),
    ]
    .into_iter()
    .enumerate()
    {
        frame.render_widget(
            Paragraph::new(format!("{label}: {text}")).style(if index == dialog.field {
                Style::default()
                    .fg(app.palette.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            }),
            fields[index],
        );
    }
    super::widgets::render_action_button(
        frame,
        connect,
        Some("enter"),
        "connect",
        Style::default()
            .fg(super::widgets::panel_contrast_fg(&app.palette))
            .bg(app.palette.accent),
    );
    super::widgets::render_action_button(
        frame,
        cancel,
        Some("esc"),
        "cancel",
        Style::default()
            .fg(app.palette.text)
            .bg(app.palette.surface0),
    );
    if let Some(error) = &dialog.error {
        frame.render_widget(
            Paragraph::new(error.as_str()),
            Rect::new(popup.x + 2, popup.y + 11, popup.width.saturating_sub(4), 1),
        );
    }
}
