//! Client-local managed presentation. Runtime facts are copied from the manager before drawing.
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use crossterm::event::{KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{buffer::Buffer, layout::Rect};

use super::{App, AppState, InputSourceId, Mode};
use crate::api::schema::*;
use crate::raw_input::RawInputEvent;
use crate::ui::sidebar::machines::{
    self, ConnectionStatus, MachineInventory, RuntimeId, WorkspaceIntent, WorkspaceSummary,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManagedAttachmentTarget {
    pub target: AttachmentTarget,
    pub runtime: RuntimeId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SelectedContent {
    #[default]
    Native,
    Managed(ManagedAttachmentTarget),
}

#[derive(Clone, Debug)]
pub(crate) struct PendingFocus {
    pub operation: AttachmentOperationRef,
    pub selected: ManagedAttachmentTarget,
    pub sequence: u64,
    pub focus: Option<RuntimeFocusTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayedManaged {
    pub selected: ManagedAttachmentTarget,
    pub rect: Rect,
    pub geometry: Option<AttachmentGeometry>,
    pub sequence: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ConnectDialog {
    pub host: String,
    pub session: String,
    pub binary: String,
    pub field: usize,
    pub error: Option<String>,
    pub input_released: bool,
}

impl Default for ConnectDialog {
    fn default() -> Self {
        Self {
            host: String::new(),
            session: "default".into(),
            binary: "kitsune".into(),
            field: 0,
            error: None,
            input_released: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ClientPresentation {
    pub content: SelectedContent,
    pub outer_control: bool,
    pub selection_sequence: u64,
    pub pending_focus: Option<PendingFocus>,
    pub connect_dialog: Option<ConnectDialog>,
    pub displayed: Option<DisplayedManaged>,
    pub remote_press: Option<WorkspaceIntent>,
    pub notice: Option<String>,
    pub native_mode: Option<Mode>,
    pub outer_mode: Option<Mode>,
    pub dialogs: DialogPresentation,
}

#[derive(Clone, Debug)]
pub(crate) struct DialogPresentation {
    help_scroll: u16,
    help_query: String,
    help_search: bool,
    menu: super::state::MenuListState,
    navigator: super::state::NavigatorState,
}

impl Default for DialogPresentation {
    fn default() -> Self {
        Self {
            help_scroll: 0,
            help_query: String::new(),
            help_search: false,
            menu: super::state::MenuListState::new(0),
            navigator: Default::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NativePresentation {
    mode: Mode,
    dialogs: DialogPresentation,
}

#[derive(Clone, Debug)]
pub(crate) struct CatalogEntry {
    pub info: AttachmentInfo,
    pub inventory: Option<AttachmentInventory>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ManagedView {
    pub presentation: ClientPresentation,
    pub source: InputSourceId,
    pub catalog: Vec<CatalogEntry>,
    pub snapshot: Option<Arc<Buffer>>,
    pub cursor: Option<crate::pane::TerminalCursorState>,
    pub computed: Option<DisplayedManaged>,
    pub request_focus: Option<WorkspaceIntent>,
    pub request_navigate: Option<super::state::NavigatorTarget>,
    pub request_disconnect: bool,
    pub native_presentation: Option<NativePresentation>,
    /// Shared Native presentation temporarily covered by a client-local Navigator.
    pub native_navigator_base: Option<NativePresentation>,
}

#[derive(Clone, Debug)]
pub(crate) struct ManagedInputContext {
    pub target: AttachmentTarget,
    pub selection_sequence: u64,
    pub displayed_content_rect: Rect,
    pub observed_geometry: Option<AttachmentGeometry>,
    pub modes: AttachmentModes,
    pub writable: bool,
    pub outer_control: bool,
    pub outer_dialog_active: bool,
    pub outer_pointer_active: bool,
}

pub(crate) struct ManagedTerminal {
    target: AttachmentTarget,
    cursor: Option<u64>,
    parser: crate::ghostty::Terminal,
    snapshot: Arc<Buffer>,
    position: Option<crate::pane::TerminalCursorState>,
}

impl AppState {
    pub(crate) fn capture_dialog_presentation(&self) -> DialogPresentation {
        DialogPresentation {
            help_scroll: self.keybind_help.scroll,
            help_query: self.keybind_help.query.clone(),
            help_search: self.keybind_help.search_focused,
            menu: self.global_menu,
            navigator: self.navigator.clone(),
        }
    }

    pub(crate) fn restore_dialog_presentation(&mut self, saved: DialogPresentation) {
        self.keybind_help.scroll = saved.help_scroll;
        self.keybind_help.query = saved.help_query;
        self.keybind_help.search_focused = saved.help_search;
        self.global_menu = saved.menu;
        self.navigator = saved.navigator;
    }

    pub(crate) fn managed_active(&self) -> bool {
        !self.embedded_app
            && matches!(
                self.managed_view.presentation.content,
                SelectedContent::Managed(_)
            )
    }

    pub(crate) fn open_connect_dialog(&mut self) {
        if !self.embedded_app {
            self.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
        }
    }

    pub(crate) fn commit_managed_render(&mut self) {
        self.managed_view.presentation.displayed = self.managed_view.computed.clone();
    }
}

impl App {
    pub(crate) fn open_outer_navigator(&mut self, source: InputSourceId) {
        if source != self.state.managed_view.source {
            return;
        }
        self.cancel_managed_input_source(source);
        self.release_input_source_headless(source);
        let presentation = &mut self.state.managed_view.presentation;
        presentation.selection_sequence = presentation.selection_sequence.wrapping_add(1);
        presentation.pending_focus = None;
        presentation.remote_press = None;
        self.state.managed_view.request_focus = None;
        self.state.managed_view.request_navigate = None;
        if !self.state.managed_active() && self.state.mode != Mode::Navigator {
            self.state.managed_view.native_navigator_base = Some(NativePresentation {
                mode: self.state.mode,
                dialogs: self.state.capture_dialog_presentation(),
            });
        }
        self.state.open_navigator_from(&self.terminal_runtimes);
        self.state.navigator.app_owned = true;
        self.request_repaint();
    }

    pub(crate) fn presentation_keyboard_report_all_requested(&self) -> bool {
        match self.managed_input_context(self.state.managed_view.source) {
            Some(context) => context.modes.kitty_report_all,
            None => self.host_keyboard_report_all_requested(),
        }
    }

    pub(crate) fn presentation_mouse_capture_requested(&self) -> bool {
        match self.managed_input_context(self.state.managed_view.source) {
            Some(context) => {
                self.state.mouse_capture
                    || context.modes.mouse_capture
                    || context.outer_control
                    || context.outer_dialog_active
            }
            None => self
                .state
                .should_capture_host_mouse_from(&self.terminal_runtimes),
        }
    }

    pub(crate) fn native_presentation_host_modes(&mut self) -> (bool, bool) {
        let mode = self.state.mode;
        if self.state.managed_active() {
            self.state.mode = self
                .state
                .managed_view
                .native_presentation
                .as_ref()
                .map(|native| native.mode)
                .or(self.state.managed_view.presentation.native_mode)
                .unwrap_or(Mode::Terminal);
        }
        let modes = (
            self.state
                .should_capture_host_mouse_from(&self.terminal_runtimes),
            self.host_keyboard_report_all_requested(),
        );
        self.state.mode = mode;
        modes
    }

    pub(crate) fn capture_managed_client(&self) -> ClientPresentation {
        let mut presentation = self.state.managed_view.presentation.clone();
        presentation.outer_mode = Some(self.state.mode);
        presentation.dialogs = self.state.capture_dialog_presentation();
        presentation
    }

    fn restore_native_navigator_base(&mut self) {
        if let Some(base) = self.state.managed_view.native_navigator_base.take() {
            // Cancel/accept has already committed a new mode; do not resurrect its old modal.
            if !self.state.managed_active() && self.state.mode == Mode::Navigator {
                self.state.mode = base.mode;
                self.state.restore_dialog_presentation(base.dialogs);
            }
        }
    }

    pub(crate) fn project_managed_client(
        &mut self,
        source: InputSourceId,
        presentation: &ClientPresentation,
        embedded: bool,
    ) {
        self.restore_native_navigator_base();
        let previous = self.state.managed_active();
        let next = !embedded && matches!(presentation.content, SelectedContent::Managed(_));
        if !previous && next {
            self.state.managed_view.native_presentation = Some(NativePresentation {
                mode: self.state.mode,
                dialogs: self.state.capture_dialog_presentation(),
            });
        }
        if next {
            self.state.mode = presentation.outer_mode.unwrap_or(Mode::Terminal);
            self.state
                .restore_dialog_presentation(presentation.dialogs.clone());
        }
        if previous != next && !next {
            if let Some(native) = self.state.managed_view.native_presentation.take() {
                self.state.mode = native.mode;
                self.state.restore_dialog_presentation(native.dialogs);
            } else if let Some(mode) = self.state.managed_view.presentation.native_mode {
                self.state.mode = mode;
            }
        }
        if !next && !embedded {
            if presentation.outer_mode == Some(Mode::Navigator) {
                self.state.managed_view.native_navigator_base = Some(NativePresentation {
                    mode: self.state.mode,
                    dialogs: self.state.capture_dialog_presentation(),
                });
                self.state.mode = Mode::Navigator;
                self.state
                    .restore_dialog_presentation(presentation.dialogs.clone());
            } else {
                self.state.navigator = presentation.dialogs.navigator.clone();
            }
        }
        if embedded {
            self.state.navigator = Default::default();
            if self.state.mode == Mode::Navigator {
                self.state.mode = Mode::Terminal;
            }
        }
        self.state.managed_view.presentation = if embedded {
            ClientPresentation::default()
        } else {
            presentation.clone()
        };
        self.state.managed_view.source = source;
        self.state.embedded_app = embedded;
        self.state.managed_view.snapshot = None;
        self.state.managed_view.computed = None;
    }

    pub(crate) fn managed_input_context(
        &self,
        source: InputSourceId,
    ) -> Option<ManagedInputContext> {
        if self.state.embedded_app || source != self.state.managed_view.source {
            return None;
        }
        let view = &self.state.managed_view;
        let presentation = &view.presentation;
        let SelectedContent::Managed(selected) = &presentation.content else {
            return None;
        };
        let entry = view
            .catalog
            .iter()
            .find(|entry| target(&entry.info) == selected.target);
        let info = entry.map(|entry| &entry.info);
        let displayed = presentation.displayed.as_ref().filter(|frame| {
            frame.selected == *selected && frame.sequence == presentation.selection_sequence
        });
        let capable = entry.is_some_and(|entry| {
            entry
                .inventory
                .as_ref()
                .and_then(|inventory| inventory.runtime.as_ref())
                .is_some_and(|runtime| {
                    runtime
                        .attachment_control
                        .as_ref()
                        .is_some_and(|control| control.version == 1)
                        && runtime
                            .attachment_input_fence
                            .as_ref()
                            .is_some_and(|fence| fence.version == 1)
                        && selected.runtime == runtime_id(&entry.info, runtime)
                })
        });
        Some(ManagedInputContext {
            target: selected.target.clone(),
            selection_sequence: presentation.selection_sequence,
            displayed_content_rect: displayed.map_or(Rect::default(), |frame| frame.rect),
            observed_geometry: displayed.and_then(|frame| frame.geometry),
            modes: info.map(|info| info.modes.clone()).unwrap_or_default(),
            writable: capable
                && info
                    .is_some_and(|info| info.phase == AttachmentPhase::Ready && info.cache_valid)
                && displayed.is_some_and(|frame| {
                    frame.geometry.is_some()
                        && info.is_some_and(|info| info.observed_geometry == frame.geometry)
                })
                && presentation.pending_focus.is_none()
                && presentation.connect_dialog.is_none()
                && matches!(self.state.mode, Mode::Terminal | Mode::Navigate)
                && self.state.view.layout == super::state::ViewLayout::Desktop,
            outer_control: presentation.outer_control,
            outer_dialog_active: presentation.connect_dialog.is_some()
                || !matches!(self.state.mode, Mode::Terminal | Mode::Navigate),
            outer_pointer_active: presentation.remote_press.is_some()
                || self.state.workspace_press.is_some()
                || self.state.tab_press.is_some()
                || self.state.drag.is_some(),
        })
    }

    pub(crate) fn enter_outer_control(&mut self, source: InputSourceId) {
        if self.managed_input_context(source).is_some() {
            self.cancel_managed_input_source(source);
            self.state.managed_view.presentation.outer_control = true;
            self.request_repaint();
        }
    }

    pub(crate) fn leave_outer_control(&mut self, source: InputSourceId) {
        if source == self.state.managed_view.source {
            self.state.managed_view.presentation.outer_control = false;
            self.request_repaint();
        }
    }

    pub(crate) fn select_content(&mut self, source: InputSourceId, content: SelectedContent) {
        if self.state.embedded_app && content != SelectedContent::Native {
            return;
        }
        if source != self.state.managed_view.source {
            return;
        }
        let previous = self.state.managed_view.presentation.content.clone();
        if let SelectedContent::Managed(selected) = &content {
            if self
                .state
                .machine_presentation
                .expanded
                .insert(selected.runtime.clone())
            {
                self.request_repaint();
            }
        }
        if previous == content && self.state.managed_view.presentation.pending_focus.is_none() {
            return;
        }
        self.cancel_managed_input_source(source);
        self.release_input_source_headless(source);
        self.restore_native_navigator_base();
        if previous == SelectedContent::Native && content != SelectedContent::Native {
            self.state.managed_view.native_presentation = Some(NativePresentation {
                mode: self.state.mode,
                dialogs: self.state.capture_dialog_presentation(),
            });
            self.state
                .restore_dialog_presentation(DialogPresentation::default());
        } else if previous != SelectedContent::Native && content == SelectedContent::Native {
            if let Some(native) = self.state.managed_view.native_presentation.take() {
                self.state.mode = native.mode;
                self.state.restore_dialog_presentation(native.dialogs);
            }
        }
        let presentation = &mut self.state.managed_view.presentation;
        if previous == SelectedContent::Native && content != SelectedContent::Native {
            presentation.native_mode = Some(self.state.mode);
            self.state.mode = Mode::Terminal;
        } else if previous != SelectedContent::Native && content == SelectedContent::Native {
            presentation.native_mode = None;
        }
        presentation.content = content;
        presentation.selection_sequence = presentation.selection_sequence.wrapping_add(1);
        presentation.pending_focus = None;
        presentation.displayed = None;
        presentation.remote_press = None;
        presentation.outer_control = false;
        presentation.notice = None;
        presentation.outer_mode = None;
        self.state.managed_view.snapshot = None;
        self.state.managed_view.computed = None;
        self.request_repaint();
    }

    pub(crate) fn managed_notice(&mut self, source: InputSourceId, message: &str) {
        if source == self.state.managed_view.source {
            self.state.managed_view.presentation.notice = Some(message.chars().take(512).collect());
            self.request_repaint();
        }
    }

    pub(crate) fn handle_outer_dialog_input(
        &mut self,
        source: InputSourceId,
        event: &RawInputEvent,
    ) -> bool {
        if self.state.embedded_app {
            return false;
        }
        if matches!(event, RawInputEvent::OuterFocusLost) {
            self.state.managed_view.presentation.remote_press = None;
        }
        // Dialog ownership must not hide host focus bookkeeping from either client path.
        if matches!(
            event,
            RawInputEvent::OuterFocusGained | RawInputEvent::OuterFocusLost
        ) {
            return false;
        }
        if self
            .state
            .managed_view
            .presentation
            .connect_dialog
            .is_some()
        {
            self.cancel_managed_input_source(source);
            self.state.managed_view.presentation.remote_press = None;
            let screen = self.state.screen_rect();
            let mut submit = false;
            let mut close = false;
            if let Some(dialog) = self.state.managed_view.presentation.connect_dialog.as_mut() {
                let field = match dialog.field {
                    0 => &mut dialog.host,
                    1 => &mut dialog.session,
                    _ => &mut dialog.binary,
                };
                match event {
                    RawInputEvent::Key(key) if key.kind != KeyEventKind::Release => {
                        match key.code {
                            KeyCode::Esc => close = true,
                            KeyCode::Tab | KeyCode::Down => dialog.field = (dialog.field + 1) % 3,
                            KeyCode::BackTab | KeyCode::Up => dialog.field = (dialog.field + 2) % 3,
                            KeyCode::Enter => submit = true,
                            KeyCode::Backspace => {
                                field.pop();
                            }
                            KeyCode::Char(ch)
                                if !key.modifiers.intersects(
                                    crossterm::event::KeyModifiers::CONTROL
                                        | crossterm::event::KeyModifiers::ALT,
                                ) && field.len() < 1024 =>
                            {
                                field.push(ch)
                            }
                            _ => {}
                        }
                    }
                    RawInputEvent::Paste(text) => {
                        let remaining = 1024usize.saturating_sub(field.len());
                        field.extend(text.chars().filter(|ch| !ch.is_control()).take(remaining));
                    }
                    RawInputEvent::Mouse(mouse)
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
                    {
                        let (fields, connect, cancel) = connect_rects(screen);
                        let point = ratatui::layout::Position::new(mouse.column, mouse.row);
                        if let Some(index) = fields.iter().position(|rect| rect.contains(point)) {
                            dialog.field = index;
                        }
                        submit = connect.contains(point);
                        close = cancel.contains(point);
                    }
                    RawInputEvent::HostDefaultColor { .. }
                    | RawInputEvent::HostPaletteColors { .. }
                    | RawInputEvent::HostColorSchemeChanged(_) => return false,
                    _ => {}
                }
            }
            if close {
                self.state.managed_view.presentation.connect_dialog = None;
            }
            if submit {
                self.submit_managed_connect();
            }
            self.request_repaint();
            return true;
        }
        if self.state.managed_view.presentation.pending_focus.is_some()
            && !self.state.managed_active()
            && matches!(self.state.mode, Mode::Terminal | Mode::Navigate)
            && matches!(event, RawInputEvent::Key(_) | RawInputEvent::Paste(_))
        {
            self.managed_notice(source, "Waiting for checked workspace focus");
            return true;
        }
        if !matches!(self.state.mode, Mode::Terminal | Mode::Navigate) {
            return false;
        }
        if self.handle_managed_sidebar_pointer(event) {
            self.process_managed_requests(source);
            return true;
        }
        if self.state.managed_active() && matches!(self.state.mode, Mode::Terminal | Mode::Navigate)
        {
            if let RawInputEvent::Mouse(mouse) = event {
                let point = (mouse.column, mouse.row).into();
                if !self.state.global_launcher_rect().contains(point) {
                    // No agent focus, new Local pane or custom integration action behind a remote surface.
                    return true;
                }
            }
        }
        self.route_managed_outer_input(source, event)
    }

    /// Run after managed ownership/dialog routing and before any Native key dispatch.
    /// Unmatched keys are consumed too: Terminal mode is not permission to forward locally.
    pub(crate) fn route_managed_outer_input(
        &mut self,
        source: InputSourceId,
        event: &RawInputEvent,
    ) -> bool {
        if source == self.state.managed_view.source
            && self.state.managed_active()
            && self.state.managed_view.presentation.outer_control
            && matches!(self.state.mode, Mode::Terminal | Mode::Navigate)
        {
            if let RawInputEvent::Key(key) = event {
                if key.kind == KeyEventKind::Press {
                    // This resolves navigation bindings only and executes through the
                    // explicit Managed action allowlist, never custom/Native commands.
                    self.handle_managed_outer_key(*key);
                    self.process_managed_requests(source);
                    self.request_repaint();
                }
                return true;
            }
            if matches!(event, RawInputEvent::Paste(_)) {
                return true;
            }
        }
        false
    }

    fn submit_managed_connect(&mut self) {
        let Some(dialog) = self.state.managed_view.presentation.connect_dialog.clone() else {
            return;
        };
        let error = if dialog.host.trim().is_empty()
            || dialog.session.trim().is_empty()
            || dialog.binary.trim().is_empty()
        {
            Some("Host, Session and Binary are required".to_owned())
        } else if self.state.managed_view.catalog.len() >= 32
            && !self.state.managed_view.catalog.iter().any(|entry| {
                entry.info.target == dialog.host.trim()
                    && entry.info.session == dialog.session.trim()
                    && matches!(
                        entry.info.phase,
                        AttachmentPhase::Closed | AttachmentPhase::Failed
                    )
            })
        {
            Some("Connection catalog is full (32)".to_owned())
        } else {
            let area = self.state.view.terminal_area;
            match self.attachments.connect(AttachmentConnectParams {
                target: dialog.host.trim().into(),
                session: dialog.session.trim().into(),
                binary: dialog.binary.trim().into(),
                cols: area.width.max(1),
                rows: area.height.max(1),
            }) {
                Ok(info) => {
                    self.state.managed_view.catalog.retain(|entry| {
                        !(entry.info.target == info.target
                            && entry.info.session == info.session
                            && matches!(
                                entry.info.phase,
                                AttachmentPhase::Closed | AttachmentPhase::Failed
                            ))
                    });
                    self.state.managed_view.catalog.push(CatalogEntry {
                        info,
                        inventory: None,
                    });
                    self.state.managed_view.presentation.connect_dialog = None;
                    self.prepare_managed_view(false);
                    None
                }
                Err(error) => Some(error.message),
            }
        };
        if let Some(dialog) = self.state.managed_view.presentation.connect_dialog.as_mut() {
            dialog.error = error;
        }
    }

    fn handle_managed_sidebar_pointer(&mut self, event: &RawInputEvent) -> bool {
        let RawInputEvent::Mouse(mouse) = event else {
            return false;
        };
        let row = self
            .state
            .displayed_machine_frame()
            .and_then(|frame| frame.geometry.hit(mouse.column, mouse.row))
            .cloned();
        if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
            if let Some(machines::RowKind::Header {
                runtime,
                generation,
                ..
            }) = &row
            {
                if machines::valid_header(&self.state, runtime, *generation) {
                    if let Some(entry) = self.state.managed_view.catalog.iter().find(|entry| {
                        entry.info.generation == *generation
                            && match runtime {
                                RuntimeId::Pending(pending) => {
                                    pending.attachment_id == entry.info.attachment_id
                                }
                                _ => entry
                                    .inventory
                                    .as_ref()
                                    .and_then(|inventory| inventory.runtime.as_ref())
                                    .is_some_and(|facts| {
                                        runtime_id(&entry.info, facts) == *runtime
                                    }),
                            }
                    }) {
                        self.state.managed_view.presentation.connect_dialog = Some(ConnectDialog {
                            host: entry.info.target.clone(),
                            session: entry.info.session.clone(),
                            binary: entry.info.binary.clone(),
                            ..Default::default()
                        });
                        return true;
                    }
                }
            }
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            match row {
                Some(machines::RowKind::Workspace { intent, .. })
                    if intent.target.runtime != RuntimeId::Local =>
                {
                    self.state.managed_view.presentation.remote_press = Some(intent);
                    return true;
                }
                Some(machines::RowKind::Workspace { .. })
                    if self.state.managed_active()
                        || self.state.managed_view.presentation.pending_focus.is_some() =>
                {
                    self.select_content(self.state.managed_view.source, SelectedContent::Native);
                    return false;
                }
                Some(machines::RowKind::Header {
                    runtime,
                    generation,
                    ..
                }) if machines::valid_header(&self.state, &runtime, generation) => {
                    machines::toggle(&mut self.state, &runtime);
                    return true;
                }
                _ => {}
            }
        }
        if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            if let Some(pressed) = self.state.managed_view.presentation.remote_press.take() {
                if matches!(row, Some(machines::RowKind::Workspace { intent, .. }) if intent == pressed)
                {
                    self.state.managed_view.request_focus = Some(pressed);
                }
                return true;
            }
        }
        false
    }

    pub(crate) fn process_managed_requests(&mut self, source: InputSourceId) {
        if self
            .state
            .managed_view
            .presentation
            .connect_dialog
            .as_ref()
            .is_some_and(|dialog| !dialog.input_released)
        {
            self.release_input_source_headless(source);
            if let Some(dialog) = self.state.managed_view.presentation.connect_dialog.as_mut() {
                dialog.input_released = true;
            }
        }
        if self
            .state
            .managed_view
            .presentation
            .connect_dialog
            .is_some()
            || self.state.managed_active()
                && !matches!(self.state.mode, Mode::Terminal | Mode::Navigate)
        {
            self.cancel_managed_input_source(source);
        }
        if self.state.embedded_app {
            self.state.managed_view.request_focus = None;
            self.state.managed_view.request_navigate = None;
            self.state.managed_view.request_disconnect = false;
            return;
        }
        if self.state.managed_view.request_disconnect {
            self.state.managed_view.request_disconnect = false;
            if let SelectedContent::Managed(selected) =
                self.state.managed_view.presentation.content.clone()
            {
                self.cancel_managed_input_source(source);
                if let Err(error) = self.attachments.close(&selected.target) {
                    self.managed_notice(source, &error.message);
                }
            }
        }
        if let Some(intent) = self.state.managed_view.request_navigate.take() {
            self.process_navigator_intent(source, intent);
            return;
        }
        let Some(intent) = self.state.managed_view.request_focus.take() else {
            return;
        };
        if intent.target.runtime == RuntimeId::Local {
            self.select_content(source, SelectedContent::Native);
            return;
        }
        if self.state.view.layout != super::state::ViewLayout::Desktop {
            self.managed_notice(source, "Managed content requires a desktop-width client");
            return;
        }
        if !machines::validate_remote(&self.state.machine_inventories, &intent) {
            let unavailable = self.state.machine_inventories.iter().find_map(|inventory| {
                if inventory.runtime == intent.target.runtime
                    && inventory.generation == intent.generation
                {
                    if let ConnectionStatus::Unavailable(message) = &inventory.status {
                        return Some(message.clone());
                    }
                }
                None
            });
            if let Some(message) = unavailable {
                self.managed_notice(source, &message);
            }
            return;
        }
        let Some(entry) = self.state.managed_view.catalog.iter().find(|entry| {
            entry.info.generation == intent.generation
                && entry
                    .inventory
                    .as_ref()
                    .and_then(|i| i.runtime.as_ref())
                    .is_some_and(|runtime| {
                        runtime_id(&entry.info, runtime) == intent.target.runtime
                    })
        }) else {
            return;
        };
        let selected = ManagedAttachmentTarget {
            target: target(&entry.info),
            runtime: intent.target.runtime.clone(),
        };
        let RuntimeId::Remote { incarnation, .. } = &selected.runtime else {
            return;
        };
        match self.attachments.focus(AttachmentFocusParams {
            target: selected.target.clone(),
            expected_incarnation: incarnation.clone(),
            workspace_id: intent.target.workspace,
        }) {
            Ok(operation) => {
                self.cancel_managed_input_source(source);
                let presentation = &mut self.state.managed_view.presentation;
                presentation.selection_sequence = presentation.selection_sequence.wrapping_add(1);
                presentation.pending_focus = Some(PendingFocus {
                    operation,
                    selected,
                    sequence: presentation.selection_sequence,
                    focus: None,
                });
            }
            Err(error) => self.managed_notice(source, &error.message),
        }
    }

    fn process_navigator_intent(
        &mut self,
        source: InputSourceId,
        intent: super::state::NavigatorTarget,
    ) {
        use super::state::NavigatorTarget;
        let NavigatorTarget::Remote {
            attachment,
            incarnation,
            focus,
            legacy,
        } = &intent
        else {
            let Some(resolved) = self
                .state
                .resolve_navigator_local_target(&intent, &self.terminal_runtimes)
            else {
                self.managed_notice(
                    source,
                    "Navigator target changed; close and reopen to refresh",
                );
                return;
            };
            // Resolve before restoring Native presentation, which replaces dialog state.
            self.select_content(source, SelectedContent::Native);
            self.state.focus_navigator_target(resolved);
            return;
        };
        if self.state.view.layout != super::state::ViewLayout::Desktop {
            self.managed_notice(source, "Managed content requires a desktop-width client");
            return;
        }
        let Some(entry) = valid_navigator_remote(&self.state.managed_view.catalog, &intent) else {
            self.managed_notice(
                source,
                "Navigator target changed; close and reopen to refresh",
            );
            return;
        };
        let Some(runtime) = entry
            .inventory
            .as_ref()
            .and_then(|inventory| inventory.runtime.as_ref())
        else {
            return;
        };
        let selected = ManagedAttachmentTarget {
            target: attachment.clone(),
            runtime: runtime_id(&entry.info, runtime),
        };
        let operation = if *legacy {
            let RuntimeFocusTarget::Workspace { workspace_id } = focus else {
                return;
            };
            self.attachments.focus(AttachmentFocusParams {
                target: attachment.clone(),
                expected_incarnation: incarnation.clone(),
                workspace_id: workspace_id.clone(),
            })
        } else {
            self.attachments.focus_target(AttachmentFocusTargetParams {
                target: attachment.clone(),
                expected_incarnation: incarnation.clone(),
                focus: focus.clone(),
            })
        };
        match operation {
            Ok(operation) => {
                self.cancel_managed_input_source(source);
                self.release_input_source_headless(source);
                self.state.mode = Mode::Terminal;
                let presentation = &mut self.state.managed_view.presentation;
                presentation.selection_sequence = presentation.selection_sequence.wrapping_add(1);
                presentation.displayed = None;
                presentation.pending_focus = Some(PendingFocus {
                    operation,
                    selected,
                    sequence: presentation.selection_sequence,
                    focus: (!*legacy).then(|| focus.clone()),
                });
            }
            Err(error) => self.managed_notice(source, &error.message),
        }
    }

    /// Consume before preparation; later publications belong to the next turn.
    pub(crate) fn consume_attachment_changes(&self) -> bool {
        let changes = self.attachments.take_changes();
        changes.metadata_changed
            || (!self.state.embedded_app
                && matches!(&self.state.managed_view.presentation.content,
                    SelectedContent::Managed(selected)
                        if changes.pending_frames.contains(&selected.target)))
    }

    /// Bounded cached work only; neither inventory nor focus status performs network I/O here.
    pub(crate) fn prepare_managed_view(&mut self, resize: bool) {
        let source = self.state.managed_view.source;
        for info in self.attachments.list() {
            if self.state.managed_view.catalog.len() < 32
                && !matches!(
                    info.phase,
                    AttachmentPhase::Closed | AttachmentPhase::Failed
                )
                && !self
                    .state
                    .managed_view
                    .catalog
                    .iter()
                    .any(|entry| target(&entry.info) == target(&info))
            {
                self.state.managed_view.catalog.push(CatalogEntry {
                    info,
                    inventory: None,
                });
            }
        }
        for entry in &mut self.state.managed_view.catalog {
            if let Ok(info) = self.attachments.inspect(&target(&entry.info)) {
                entry.info = info;
            }
            if let Ok(inventory) = self.attachments.inventory(&target(&entry.info)) {
                entry.inventory = Some(inventory);
            }
        }
        if let Some(pending) = self.state.managed_view.presentation.pending_focus.clone() {
            let status = if let Some(focus) = &pending.focus {
                self.attachments.focus_target_status(&pending.operation).map(|status| {
                    let exact = status.focus == *focus
                        && status.operation == pending.operation
                        && matches!(&pending.selected.runtime, RuntimeId::Remote { incarnation, .. } if *incarnation == status.expected_incarnation);
                    (if exact { status.state } else { AttachmentFocusState::Failed }, status.error)
                })
            } else {
                self.attachments
                    .focus_status(&pending.operation)
                    .map(|status| (status.state, status.error))
            };
            if let Ok(status) = status {
                if pending.sequence == self.state.managed_view.presentation.selection_sequence {
                    match status.0 {
                        AttachmentFocusState::Succeeded => {
                            self.select_content(source, SelectedContent::Managed(pending.selected))
                        }
                        AttachmentFocusState::Failed | AttachmentFocusState::Superseded => {
                            self.state.managed_view.presentation.pending_focus = None;
                            self.managed_notice(
                                source,
                                status
                                    .1
                                    .as_ref()
                                    .map_or("Workspace selection was superseded", |error| {
                                        error.message.as_str()
                                    }),
                            );
                        }
                        _ => {}
                    }
                }
            } else if let Err(error) = status {
                self.state.managed_view.presentation.pending_focus = None;
                self.managed_notice(source, &error.message);
            }
        }
        self.state.machine_inventories = self
            .state
            .managed_view
            .catalog
            .iter()
            .map(|entry| {
                let inventory = entry.inventory.as_ref();
                let runtime = inventory.and_then(|inventory| inventory.runtime.as_ref());
                let id = runtime
                    .map(|runtime| runtime_id(&entry.info, runtime))
                    .unwrap_or_else(|| {
                        RuntimeId::Pending(machines::PendingAttachmentTarget {
                            attachment_id: entry.info.attachment_id.clone(),
                            generation: entry.info.generation,
                        })
                    });
                let active = matches!(&self.state.managed_view.presentation.content,
                SelectedContent::Managed(selected) if selected.target == target(&entry.info));
                let capable = runtime.is_some_and(|runtime| {
                    runtime
                        .attachment_control
                        .as_ref()
                        .is_some_and(|control| control.version == 1)
                        && runtime
                            .attachment_input_fence
                            .as_ref()
                            .is_some_and(|fence| fence.version == 1)
                });
                let ready = entry.info.phase == AttachmentPhase::Ready
                    && inventory
                        .is_some_and(|inventory| !inventory.stale && inventory.error.is_none())
                    && capable;
                let status = if ready {
                    ConnectionStatus::Ready
                } else if matches!(
                    entry.info.phase,
                    AttachmentPhase::Opening | AttachmentPhase::AwaitingFrame
                ) {
                    ConnectionStatus::Opening
                } else {
                    let message = entry
                        .info
                        .error
                        .as_ref()
                        .or_else(|| inventory.and_then(|inventory| inventory.error.as_ref()))
                        .map(|error| error.message.clone())
                        .unwrap_or_else(|| {
                            if inventory.is_some_and(|inventory| inventory.stale) {
                                "metadata stale".into()
                            } else if runtime.is_some() && !capable {
                                "Interactive Managed content requires attachment_control version 1 and attachment_input_fence version 1; upgrade and reconnect".into()
                            } else {
                                format!("{:?}", entry.info.phase)
                            }
                        });
                    ConnectionStatus::Unavailable(message)
                };
                let label = if entry.info.session == "default" {
                    entry.info.target.clone()
                } else {
                    format!("{} / {}", entry.info.target, entry.info.session)
                };
                let workspaces = runtime
                    .map(|runtime| {
                        runtime
                            .workspaces
                            .iter()
                            .map(|workspace| WorkspaceSummary {
                                id: workspace.workspace_id.clone(),
                                label: workspace.label.clone(),
                                branch: workspace.git_branch.clone(),
                                state: crate::detect::AgentState::Unknown,
                                seen: false,
                                ahead_behind: None,
                                tokens: workspace.tokens.clone(),
                                indented: false,
                                parent_group: None,
                                active: active
                                    && runtime.focused_workspace_id.as_ref()
                                        == Some(&workspace.workspace_id),
                                selected: false,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                MachineInventory {
                    runtime: id,
                    generation: entry.info.generation,
                    label,
                    status,
                    active,
                    workspaces,
                }
            })
            .collect();
        self.state.managed_view.snapshot = None;
        self.state.managed_view.cursor = None;
        if !self.state.managed_active() {
            return;
        }
        let SelectedContent::Managed(selected) =
            self.state.managed_view.presentation.content.clone()
        else {
            return;
        };
        let area = self.state.view.terminal_area;
        if resize
            && self.state.view.layout == super::state::ViewLayout::Desktop
            && area.width > 0
            && area.height > 0
            && self
                .attachments
                .inspect(&selected.target)
                .is_ok_and(|info| {
                    info.requested_geometry
                        != AttachmentGeometry {
                            cols: area.width,
                            rows: area.height,
                        }
                })
        {
            let _ = self.attachments.resize(AttachmentResizeParams {
                attachment_id: selected.target.attachment_id.clone(),
                generation: selected.target.generation,
                cols: area.width,
                rows: area.height,
            });
        }
        let index = self
            .managed_terminals
            .iter()
            .position(|terminal| terminal.target == selected.target);
        let cursor = index.and_then(|index| self.managed_terminals[index].cursor);
        let result = self.attachments.read(AttachmentReadParams {
            attachment_id: selected.target.attachment_id.clone(),
            generation: selected.target.generation,
            after_cursor: cursor,
            max_bytes: 4 * 1024 * 1024,
        });
        if let Ok(ResponseResult::AttachmentRead {
            frames,
            reset_required,
            ..
        }) = result
        {
            if reset_required {
                self.managed_terminals
                    .retain(|terminal| terminal.target != selected.target);
            }
            for frame in frames {
                if let Err(error) = self.consume_managed_frame(&selected.target, &frame) {
                    self.managed_terminals
                        .retain(|terminal| terminal.target != selected.target);
                    self.managed_notice(source, &error);
                    break;
                }
            }
        }
        if let Some(terminal) = self
            .managed_terminals
            .iter()
            .find(|terminal| terminal.target == selected.target)
        {
            self.state.managed_view.snapshot = Some(terminal.snapshot.clone());
            self.state.managed_view.cursor = terminal.position;
        }
    }

    fn consume_managed_frame(
        &mut self,
        target: &AttachmentTarget,
        frame: &AttachmentFrame,
    ) -> Result<(), String> {
        let bytes = STANDARD
            .decode(&frame.data_base64)
            .map_err(|error| error.to_string())?;
        if frame.full {
            let parser = crate::ghostty::Terminal::new_isolated(frame.cols, frame.rows)
                .map_err(|error| error.to_string())?;
            self.managed_terminals
                .retain(|terminal| &terminal.target != target);
            if self.managed_terminals.len() >= 32 {
                self.managed_terminals.remove(0);
            }
            self.managed_terminals.push(ManagedTerminal {
                target: target.clone(),
                cursor: None,
                parser,
                snapshot: Arc::new(Buffer::empty(Rect::new(0, 0, frame.cols, frame.rows))),
                position: None,
            });
        }
        let terminal = self
            .managed_terminals
            .iter_mut()
            .find(|terminal| &terminal.target == target)
            .ok_or("Missing full managed baseline")?;
        for chunk in bytes.chunks(8192) {
            terminal.parser.write(chunk);
            drop(terminal.parser.take_clipboard_writes());
            drop(terminal.parser.take_pwd_changes());
        }
        let (buffer, position) = crate::pane::generic_vt_snapshot(&terminal.parser)
            .map_err(|error| error.to_string())?;
        terminal.snapshot = Arc::new(buffer);
        terminal.position = position;
        terminal.cursor = Some(frame.cursor);
        Ok(())
    }
}

fn valid_navigator_remote<'a>(
    catalog: &'a [CatalogEntry],
    intent: &super::state::NavigatorTarget,
) -> Option<&'a CatalogEntry> {
    let super::state::NavigatorTarget::Remote {
        attachment,
        incarnation,
        focus,
        legacy,
    } = intent
    else {
        return None;
    };
    if !focus.valid_tokens() {
        return None;
    }
    let entry = catalog
        .iter()
        .find(|entry| target(&entry.info) == *attachment)?;
    if entry.info.phase != AttachmentPhase::Ready {
        return None;
    }
    let inventory = entry.inventory.as_ref().filter(|inventory| {
        inventory.target == *attachment && !inventory.stale && inventory.error.is_none()
    })?;
    let runtime = inventory.runtime.as_ref()?;
    if runtime.incarnation != *incarnation
        || runtime
            .attachment_control
            .as_ref()
            .is_none_or(|cap| cap.version != 1)
        || runtime
            .attachment_input_fence
            .as_ref()
            .is_none_or(|cap| cap.version != 1)
        || !*legacy
            && runtime
                .runtime_navigation
                .as_ref()
                .is_none_or(|cap| cap.version != 1)
    {
        return None;
    }
    let workspace_id = match focus {
        RuntimeFocusTarget::Workspace { workspace_id }
        | RuntimeFocusTarget::Tab { workspace_id, .. }
        | RuntimeFocusTarget::Pane { workspace_id, .. } => workspace_id,
    };
    let workspace = runtime
        .workspaces
        .iter()
        .find(|workspace| workspace.workspace_id == *workspace_id)?;
    match focus {
        RuntimeFocusTarget::Workspace { .. } => {}
        RuntimeFocusTarget::Tab { tab_id, .. } => {
            if *legacy || !workspace.tabs.iter().any(|tab| tab.tab_id == *tab_id) {
                return None;
            }
        }
        RuntimeFocusTarget::Pane {
            tab_id,
            pane_id,
            terminal_id,
            expected_runtime_generation,
            ..
        } => {
            if *legacy {
                return None;
            }
            let tab = workspace.tabs.iter().find(|tab| tab.tab_id == *tab_id)?;
            if !tab.panes.iter().any(|pane| {
                pane.pane_id == *pane_id
                    && pane.terminal_id == *terminal_id
                    && pane.runtime_generation.as_ref() == Some(expected_runtime_generation)
            }) {
                return None;
            }
        }
    }
    Some(entry)
}

fn target(info: &AttachmentInfo) -> AttachmentTarget {
    AttachmentTarget {
        attachment_id: info.attachment_id.clone(),
        generation: info.generation,
    }
}

fn runtime_id(info: &AttachmentInfo, runtime: &RuntimeDescription) -> RuntimeId {
    RuntimeId::Remote {
        endpoint: info.target.clone(),
        session: runtime.session.clone(),
        incarnation: runtime.incarnation.clone(),
    }
}

#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
pub(crate) use tests::live::Fixture as TestAttachmentFixture;

pub(crate) fn connect_rects(area: Rect) -> ([Rect; 3], Rect, Rect) {
    let popup = crate::ui::centered_popup_rect(area, 64, 13).unwrap_or(area);
    let fields = std::array::from_fn(|index| {
        Rect::new(
            popup.x + 2,
            popup.y + 2 + index as u16 * 2,
            popup.width.saturating_sub(4),
            1,
        )
    });
    (
        fields,
        Rect::new(
            popup.x + 2,
            popup.y + 9,
            12.min(popup.width.saturating_sub(4)),
            1,
        ),
        Rect::new(
            popup.x + 18.min(popup.width.saturating_sub(2)),
            popup.y + 9,
            10.min(popup.width.saturating_sub(20)),
            1,
        ),
    )
}
