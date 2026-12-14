//! Managed input is a client-side owner, not another Native key encoder.
use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use crossterm::event::{
    KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::api::schema::{AttachmentGeometry, AttachmentTarget, AttachmentWriteParams};
use crate::app::{App, InputSourceId};
use crate::config::{normalize_key_combo, ActionKeybinds};
use crate::input::TerminalKey;
use crate::raw_input::{RawInputEnvelope, RawInputEvent};

const MAX_KEYS: usize = 512;
const MAX_INPUT: usize = 65_536;
const MAX_PREFIX_EVENTS: usize = 32;
const MAX_PREFIX_BYTES: usize = 8_192;

#[derive(Default)]
pub(crate) struct ManagedInputState {
    sources: HashMap<InputSourceId, Source>,
    native_pointer_source: Option<InputSourceId>,
}

#[derive(Default)]
struct Source {
    prefix: Option<PrefixCandidate>,
    keys: HashMap<KeyCode, Option<AttachmentTarget>>,
    mouse: Vec<Pointer>,
    targets: Vec<AttachmentTarget>,
    exhausted: bool,
}

struct PrefixCandidate {
    // None reserves goto while Native typing is blocked by a pending remote
    // focus. Such candidates must never replay into either content surface.
    target: Option<AttachmentTarget>,
    selection_sequence: u64,
    prefix: (KeyCode, KeyModifiers),
    goto: ActionKeybinds,
    events: Vec<RawInputEnvelope>,
    bytes: usize,
}

#[derive(Clone)]
struct Pointer {
    button: MouseButton,
    target: Option<AttachmentTarget>,
    selection_sequence: u64,
    rect: Rect,
    geometry: AttachmentGeometry,
}

// Legacy text and legacy chords have no release lifecycle. Enhanced CSI keys
// do, even when their semantic key happens to carry committed text.
fn has_key_lifecycle(key: TerminalKey, bytes: Option<&[u8]>) -> bool {
    key.kind != KeyEventKind::Press
        || bytes.is_some_and(|bytes| {
            bytes.starts_with(b"\x1b[") && (bytes.ends_with(b"u") || bytes.contains(&b':'))
        })
}

impl App {
    pub(crate) fn cancel_managed_input_source(&mut self, source: InputSourceId) {
        if self.managed_input.native_pointer_source == Some(source) {
            self.managed_input.native_pointer_source = None;
            self.state.drag = None;
            self.state.workspace_press = None;
            self.state.tab_press = None;
        }
        let targets = if let Some(owner) = self.managed_input.sources.get_mut(&source) {
            owner.prefix = None;
            for target in owner.keys.values_mut() {
                *target = None;
            }
            for pointer in &mut owner.mouse {
                pointer.target = None;
            }
            std::mem::take(&mut owner.targets)
        } else {
            Vec::new()
        };
        for target in targets {
            if let Err(error) = self.attachments.release_input(&target) {
                let _ = self.attachments.close(&target);
                self.managed_notice(
                    source,
                    &format!(
                        "Remote input release failed; connection closed: {}",
                        error.message
                    ),
                );
            }
        }
    }

    fn remember_managed_target(&mut self, source: InputSourceId, target: &AttachmentTarget) {
        let owner = self.managed_input.sources.entry(source).or_default();
        if !owner.targets.contains(target) {
            owner.targets.push(target.clone());
        }
    }

    fn write_managed_bytes(
        &mut self,
        source: InputSourceId,
        target: &AttachmentTarget,
        bytes: Option<&[u8]>,
    ) -> bool {
        let Some(bytes) = bytes else {
            self.managed_notice(source, "Managed keyboard input requires original terminal bytes; structured keyboard input was not sent");
            self.cancel_managed_input_source(source);
            return false;
        };
        if bytes.len() > MAX_INPUT {
            self.managed_notice(source, "Remote input exceeds 64 KiB; nothing sent");
            self.cancel_managed_input_source(source);
            return false;
        }
        let result = self.attachments.write(AttachmentWriteParams {
            attachment_id: target.attachment_id.clone(),
            generation: target.generation,
            data_base64: STANDARD.encode(bytes),
        });
        if let Err(error) = result {
            self.managed_notice(
                source,
                &format!("Remote input not accepted: {}", error.message),
            );
            self.cancel_managed_input_source(source);
            return false;
        }
        self.remember_managed_target(source, target);
        true
    }

    pub(crate) fn route_managed_input(
        &mut self,
        source: InputSourceId,
        event: &RawInputEvent,
        bytes: Option<&[u8]>,
    ) -> bool {
        self.route_managed_input_inner(source, event, bytes, None)
    }

    // Replays use the ordinary write/ownership path, never the Native dispatcher
    // or the shortcut recognizer. The target is checked again for every envelope.
    fn route_managed_input_inner(
        &mut self,
        source: InputSourceId,
        event: &RawInputEvent,
        bytes: Option<&[u8]>,
        replay_target: Option<&AttachmentTarget>,
    ) -> bool {
        if matches!(
            event,
            RawInputEvent::HostDefaultColor { .. }
                | RawInputEvent::HostPaletteColors { .. }
                | RawInputEvent::HostColorSchemeChanged(_)
        ) {
            return false;
        }
        if matches!(event, RawInputEvent::OuterFocusLost) {
            self.cancel_managed_input_source(source);
            return false; // Native path retains host focus bookkeeping, not hidden pane focus.
        }

        if let Some(target) = replay_target {
            if !self.managed_input_context(source).is_some_and(|context| {
                context.target == *target && !context.outer_dialog_active && !context.outer_control
            }) {
                self.cancel_managed_input_source(source);
                self.managed_notice(
                    source,
                    "Remote prefix replay cancelled; original content changed",
                );
                return true;
            }
        } else if self.recognize_managed_goto(source, event, bytes) {
            return true;
        }

        // Resolve owners before consulting the currently selected view or dialog.
        if let RawInputEvent::Key(key) = event {
            if key.kind != KeyEventKind::Press {
                let owned = self
                    .managed_input
                    .sources
                    .get(&source)
                    .and_then(|owner| owner.keys.get(&key.code))
                    .cloned();
                if let Some(target) = owned {
                    if let Some(target) = target {
                        let writable = self
                            .managed_input_context(source)
                            .is_some_and(|context| context.writable && context.target == target);
                        if !writable {
                            self.cancel_managed_input_source(source);
                            self.managed_notice(
                                source,
                                "Remote key owner is no longer writable; held input cancelled",
                            );
                            return true;
                        }
                        let sent = self.write_managed_bytes(source, &target, bytes);
                        if sent && key.kind == KeyEventKind::Release {
                            if let Some(owner) = self.managed_input.sources.get_mut(&source) {
                                owner.keys.remove(&key.code);
                            }
                        }
                    }
                    return true;
                }
            } else if let Some(owner) = self.managed_input.sources.get_mut(&source) {
                owner.keys.remove(&key.code);
            }
        }
        if let RawInputEvent::Mouse(mouse) = event {
            if let MouseEventKind::Drag(button) | MouseEventKind::Up(button) = mouse.kind {
                let pointer = self
                    .managed_input
                    .sources
                    .get(&source)
                    .and_then(|owner| owner.mouse.iter().find(|p| p.button == button))
                    .cloned();
                if let Some(pointer) = pointer {
                    if let Some(target) = &pointer.target {
                        let valid = self.managed_input_context(source).is_some_and(|context| {
                            context.writable
                                && context.target == *target
                                && context.selection_sequence == pointer.selection_sequence
                                && context.displayed_content_rect == pointer.rect
                                && context.observed_geometry == Some(pointer.geometry)
                        });
                        if valid {
                            let encoded = encode_mouse(*mouse, pointer.rect, pointer.geometry);
                            self.write_managed_bytes(source, target, encoded.as_deref());
                        } else {
                            self.cancel_managed_input_source(source);
                            self.managed_notice(
                                source,
                                "Remote pointer gesture cancelled after display changed",
                            );
                        }
                    }
                    if matches!(mouse.kind, MouseEventKind::Up(_)) {
                        if let Some(owner) = self.managed_input.sources.get_mut(&source) {
                            owner.mouse.retain(|p| p.button != button);
                        }
                    }
                    return true;
                }
            }
        }

        if matches!(event, RawInputEvent::Key(_))
            && self
                .managed_input
                .sources
                .get(&source)
                .is_some_and(|owner| owner.exhausted)
        {
            self.managed_notice(
                source,
                "Remote key ownership limit reached; reconnect this input source",
            );
            return true;
        }
        let Some(context) = self.managed_input_context(source) else {
            if let RawInputEvent::Mouse(mouse) = event {
                match mouse.kind {
                    MouseEventKind::Down(_) => {
                        self.managed_input.native_pointer_source = Some(source)
                    }
                    MouseEventKind::Up(_)
                        if self.managed_input.native_pointer_source == Some(source) =>
                    {
                        self.managed_input.native_pointer_source = None
                    }
                    _ => {}
                }
            }
            return false;
        };
        if matches!(event, RawInputEvent::OuterFocusGained) {
            if context.writable {
                self.write_managed_bytes(source, &context.target, Some(b"\x1b[I"));
            }
            return false;
        }
        if matches!(event, RawInputEvent::Unsupported) {
            self.managed_notice(
                source,
                "Unsupported terminal input was not forwarded: key lifecycle is unknown",
            );
            return true;
        }
        if let RawInputEvent::Key(key) = event {
            if key.kind == KeyEventKind::Press {
                let owner = self.managed_input.sources.entry(source).or_default();
                owner.keys.remove(&key.code);
                if owner.keys.len() >= MAX_KEYS {
                    owner.exhausted = true;
                    self.cancel_managed_input_source(source);
                    let _ = self.attachments.close(&context.target);
                    self.managed_notice(
                        source,
                        "Remote key ownership limit reached; connection closed",
                    );
                    return true;
                }
            }
        }
        if context.outer_dialog_active {
            if let RawInputEvent::Key(key) = event {
                if key.kind == KeyEventKind::Press && has_key_lifecycle(*key, bytes) {
                    self.managed_input
                        .sources
                        .entry(source)
                        .or_default()
                        .keys
                        .insert(key.code, None);
                }
            }
            return false;
        }
        if matches!(event, RawInputEvent::Key(_)) && bytes.is_none() {
            self.managed_notice(source, "Managed keyboard input requires original terminal bytes; structured keyboard input was not sent");
            self.cancel_managed_input_source(source);
            return true;
        }

        match event {
            RawInputEvent::Key(key) => {
                let lifecycle = has_key_lifecycle(*key, bytes);
                let chord =
                    replay_target.is_none() && self.state.keybinds.is_outer_control(*key, bytes);
                if key.kind != KeyEventKind::Press {
                    // No matching owned press: never invent a new remote key owner.
                    return true;
                }
                if chord || context.outer_control && key.code == KeyCode::Esc {
                    if lifecycle {
                        self.managed_input
                            .sources
                            .entry(source)
                            .or_default()
                            .keys
                            .insert(key.code, None);
                    }
                    if chord && context.outer_control {
                        if context.writable
                            && self.write_managed_bytes(source, &context.target, bytes)
                            && lifecycle
                        {
                            self.managed_input
                                .sources
                                .entry(source)
                                .or_default()
                                .keys
                                .insert(key.code, Some(context.target.clone()));
                        } else if !context.writable {
                            self.managed_notice(
                                source,
                                "Remote content is not writable; literal chord was not sent",
                            );
                        }
                        self.leave_outer_control(source);
                    } else if context.outer_control {
                        self.leave_outer_control(source);
                    } else {
                        self.enter_outer_control(source);
                    }
                    return true;
                }
                if context.outer_control {
                    if lifecycle {
                        self.managed_input
                            .sources
                            .entry(source)
                            .or_default()
                            .keys
                            .insert(key.code, None);
                    }
                    return false;
                }
                if lifecycle {
                    self.managed_input
                        .sources
                        .entry(source)
                        .or_default()
                        .keys
                        .insert(key.code, None);
                }
                if !context.writable {
                    self.managed_notice(
                        source,
                        "Remote content is not writable; input was not sent",
                    );
                } else if self.write_managed_bytes(source, &context.target, bytes) && lifecycle {
                    self.managed_input
                        .sources
                        .entry(source)
                        .or_default()
                        .keys
                        .insert(key.code, Some(context.target));
                }
                true
            }
            RawInputEvent::Paste(text) => {
                if context.outer_control {
                    return true;
                }
                if !context.writable {
                    self.managed_notice(
                        source,
                        "Remote content is not writable; paste was not sent",
                    );
                } else if text.len() > MAX_INPUT {
                    self.managed_notice(source, "Remote paste exceeds 64 KiB UTF-8; nothing sent");
                } else if let Err(error) = self.attachments.paste(&context.target, text) {
                    self.managed_notice(
                        source,
                        &format!("Remote paste not accepted: {}", error.message),
                    );
                    self.cancel_managed_input_source(source);
                } else {
                    self.remember_managed_target(source, &context.target);
                }
                true
            }
            RawInputEvent::Mouse(mouse) => {
                let rect = context.displayed_content_rect;
                if context.outer_pointer_active
                    || self.managed_input.native_pointer_source == Some(source)
                {
                    if matches!(mouse.kind, MouseEventKind::Up(_)) {
                        self.managed_input.native_pointer_source = None;
                    }
                    return false;
                }
                if !rect.contains((mouse.column, mouse.row).into()) {
                    if matches!(mouse.kind, MouseEventKind::Down(_)) {
                        self.managed_input.native_pointer_source = Some(source);
                    }
                    // Only new outer gestures may begin outside content. Unowned
                    // drag/release cannot acquire an unrelated Native hit target.
                    return matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_));
                }
                if let MouseEventKind::Down(button) = mouse.kind {
                    let owner = self.managed_input.sources.entry(source).or_default();
                    owner.mouse.retain(|p| p.button != button);
                    owner.mouse.push(Pointer {
                        button,
                        target: None,
                        selection_sequence: context.selection_sequence,
                        rect,
                        geometry: context
                            .observed_geometry
                            .unwrap_or(AttachmentGeometry { cols: 0, rows: 0 }),
                    });
                }
                if !context.writable || context.observed_geometry.is_none() {
                    self.managed_notice(
                        source,
                        "Remote pointer input requires a writable displayed geometry",
                    );
                    return true;
                }
                let Some(geometry) = context.observed_geometry else {
                    return true;
                };
                if geometry.cols != rect.width || geometry.rows != rect.height {
                    self.managed_notice(
                        source,
                        "Remote pointer geometry does not match the displayed content",
                    );
                    return true;
                }
                if let MouseEventKind::Down(button) = mouse.kind {
                    let owner = self.managed_input.sources.entry(source).or_default();
                    if let Some(pointer) = owner.mouse.iter_mut().find(|p| p.button == button) {
                        pointer.target = Some(context.target.clone());
                    }
                }
                let encoded = encode_mouse(*mouse, rect, geometry);
                self.write_managed_bytes(source, &context.target, encoded.as_deref());
                true
            }
            _ => false,
        }
    }

    fn recognize_managed_goto(
        &mut self,
        source: InputSourceId,
        event: &RawInputEvent,
        bytes: Option<&[u8]>,
    ) -> bool {
        let context = self.managed_input_context(source);
        let reservation = context
            .as_ref()
            .filter(|context| !context.outer_dialog_active && !context.outer_control)
            .map(|context| (Some(context.target.clone()), context.selection_sequence))
            .or_else(|| {
                let presentation = &self.state.managed_view.presentation;
                (!self.state.embedded_app
                    && source == self.state.managed_view.source
                    && presentation.content == crate::app::managed_view::SelectedContent::Native
                    && presentation.pending_focus.is_some()
                    && presentation.connect_dialog.is_none()
                    && matches!(
                        self.state.mode,
                        crate::app::Mode::Terminal | crate::app::Mode::Navigate
                    ))
                .then_some((None, presentation.selection_sequence))
            });
        let candidate = self
            .managed_input
            .sources
            .get_mut(&source)
            .and_then(|owner| owner.prefix.take());
        if let Some(mut candidate) = candidate {
            let valid = reservation.as_ref().is_some_and(|(target, sequence)| {
                *target == candidate.target && *sequence == candidate.selection_sequence
            }) && candidate.prefix
                == normalize_key_combo((self.state.prefix_code, self.state.prefix_mods))
                && candidate.goto == self.state.keybinds.goto;
            if !valid {
                self.cancel_managed_input_source(source);
            } else {
                if let RawInputEvent::Key(key) = event {
                    if key.kind != KeyEventKind::Press {
                        let size = bytes.map_or(0, <[u8]>::len);
                        if bytes.is_none()
                            || candidate.events.len() >= MAX_PREFIX_EVENTS
                            || candidate.bytes.saturating_add(size) > MAX_PREFIX_BYTES
                        {
                            self.cancel_managed_input_source(source);
                            self.managed_notice(source, "Remote prefix buffer limit reached or original bytes unavailable; input cancelled");
                        } else {
                            candidate.bytes += size;
                            candidate.events.push(RawInputEnvelope {
                                event: event.clone(),
                                bytes: bytes.map(<[u8]>::to_vec),
                            });
                            self.managed_input.sources.entry(source).or_default().prefix =
                                Some(candidate);
                        }
                        return true;
                    }
                    // Prefix-prefix never starts another candidate, even if it
                    // also matches goto. Managed input replays it literally.
                    if !self.state.is_prefix_key(*key)
                        && self.state.keybinds.goto.matches_prefix_key(*key)
                        && bytes.is_some()
                    {
                        if self.suppress_managed_goto_key(source, *key, bytes) {
                            self.open_outer_navigator(source);
                        }
                        return true;
                    }
                }
                let Some(target) = candidate.target else {
                    if let RawInputEvent::Key(key) = event {
                        self.suppress_managed_goto_key(source, *key, bytes);
                        return true;
                    }
                    // The Native pending-focus gate still owns paste; pointer
                    // and host focus keep their existing routing.
                    return false;
                };
                for envelope in candidate.events {
                    self.route_managed_input_inner(
                        source,
                        &envelope.event,
                        envelope.bytes.as_deref(),
                        Some(&target),
                    );
                }
                if !matches!(event, RawInputEvent::Key(_)) {
                    // Paste, pointer and host focus retain their normal routing
                    // after the speculative keyboard bytes have been resolved.
                    return false;
                }
                // Include the disambiguating event in the bypass, so a second
                // prefix or a direct goto cannot acquire a new local meaning.
                return self.route_managed_input_inner(source, event, bytes, Some(&target));
            }
        }

        let Some((target, selection_sequence)) = reservation else {
            return false;
        };
        let RawInputEvent::Key(key) = event else {
            return false;
        };
        if key.kind != KeyEventKind::Press || bytes.is_none() {
            return false;
        }
        if self.state.keybinds.goto.matches_direct_key(*key) {
            if self.suppress_managed_goto_key(source, *key, bytes) {
                self.open_outer_navigator(source);
            }
            return true;
        }
        if !self.state.is_prefix_key(*key)
            || !self
                .state
                .keybinds
                .goto
                .bindings
                .iter()
                .any(|binding| binding.trigger.is_prefix())
        {
            return false;
        }
        if !self.suppress_managed_goto_key(source, *key, bytes) {
            return true;
        }
        if bytes.is_some_and(|bytes| bytes.len() > MAX_PREFIX_BYTES) {
            self.cancel_managed_input_source(source);
            self.managed_notice(
                source,
                "Remote prefix buffer limit reached; input cancelled",
            );
            return true;
        }
        self.managed_input.sources.entry(source).or_default().prefix = Some(PrefixCandidate {
            target,
            selection_sequence,
            prefix: normalize_key_combo((self.state.prefix_code, self.state.prefix_mods)),
            goto: self.state.keybinds.goto.clone(),
            events: vec![RawInputEnvelope {
                event: event.clone(),
                bytes: bytes.map(<[u8]>::to_vec),
            }],
            bytes: bytes.map_or(0, <[u8]>::len),
        });
        true
    }

    fn suppress_managed_goto_key(
        &mut self,
        source: InputSourceId,
        key: TerminalKey,
        bytes: Option<&[u8]>,
    ) -> bool {
        let owner = self.managed_input.sources.entry(source).or_default();
        if owner.exhausted || (!owner.keys.contains_key(&key.code) && owner.keys.len() >= MAX_KEYS)
        {
            owner.exhausted = true;
            self.cancel_managed_input_source(source);
            self.managed_notice(
                source,
                "Remote key ownership limit reached; input cancelled",
            );
            return false;
        }
        if has_key_lifecycle(key, bytes) {
            owner.keys.insert(key.code, None);
        }
        true
    }
}

// The embedded Kitsune consumes SGR input independently of its focused pane's
// mouse protocol. Coordinates are clamped for an already pinned drag/release.
fn encode_mouse(mouse: MouseEvent, rect: Rect, geometry: AttachmentGeometry) -> Option<Vec<u8>> {
    if geometry.cols == 0 || geometry.rows == 0 {
        return None;
    }
    let button = |button| match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let mut cb = match mouse.kind {
        MouseEventKind::Down(b) | MouseEventKind::Up(b) => button(b),
        MouseEventKind::Drag(b) => 32 + button(b),
        MouseEventKind::Moved => 35,
        MouseEventKind::ScrollUp => 64,
        MouseEventKind::ScrollDown => 65,
        MouseEventKind::ScrollLeft => 66,
        MouseEventKind::ScrollRight => 67,
    };
    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        cb += 4;
    }
    if mouse.modifiers.contains(KeyModifiers::ALT) {
        cb += 8;
    }
    if mouse.modifiers.contains(KeyModifiers::CONTROL) {
        cb += 16;
    }
    let col = mouse.column.saturating_sub(rect.x).min(geometry.cols - 1) + 1;
    let row = mouse.row.saturating_sub(rect.y).min(geometry.rows - 1) + 1;
    let suffix = if matches!(mouse.kind, MouseEventKind::Up(_)) {
        'm'
    } else {
        'M'
    };
    Some(format!("\x1b[<{cb};{col};{row}{suffix}").into_bytes())
}

#[cfg(test)]
mod tests {
    mod goto;

    use super::*;
    use crate::app::managed_view::{ConnectDialog, ManagedAttachmentTarget, SelectedContent};
    use crate::ui::sidebar::machines::RuntimeId;

    const SOURCE: InputSourceId = 7;

    fn target() -> AttachmentTarget {
        AttachmentTarget {
            attachment_id: "fixture-only-no-transport".into(),
            generation: 9,
        }
    }

    fn app() -> App {
        let mut app = App::new(
            &crate::config::Config::default(),
            true,
            None,
            tokio::sync::mpsc::unbounded_channel().1,
            crate::api::EventHub::default(),
        );
        app.state.mode = crate::app::Mode::Terminal;
        app.state.managed_view.source = SOURCE;
        app.state.managed_view.presentation.content =
            SelectedContent::Managed(ManagedAttachmentTarget {
                target: target(),
                runtime: RuntimeId::Remote {
                    endpoint: "fixture".into(),
                    session: "default".into(),
                    incarnation: "fixture-owner".into(),
                },
            });
        app
    }

    fn raw(bytes: &[u8]) -> crate::raw_input::RawInputEnvelope {
        let mut framer = crate::raw_input::RawInputFramer::default();
        framer
            .push_preserving(bytes)
            .into_iter()
            .next()
            .expect("complete fixture event")
    }

    #[test]
    fn reserved_press_repeat_release_and_escape_have_no_timeout() {
        let mut app = app();
        for bytes in [b"\x1b[47;5:1u".as_slice(), b"\x1b[47;5:2u", b"\x1b[47;5:3u"] {
            let input = raw(bytes);
            assert!(app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref()));
            assert!(app.state.managed_view.presentation.outer_control);
        }
        let escape = RawInputEvent::Key(TerminalKey::new(KeyCode::Esc, KeyModifiers::empty()));
        assert!(app.route_managed_input(SOURCE, &escape, Some(b"\x1b")));
        assert!(!app.state.managed_view.presentation.outer_control);
    }

    #[test]
    fn structured_keyboard_and_unknown_protocol_fail_closed() {
        let mut app = app();
        let key = RawInputEvent::Key(TerminalKey::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(app.route_managed_input(SOURCE, &key, None));
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_deref()
            .unwrap()
            .contains("original terminal bytes"));
        assert!(!app.state.managed_view.presentation.outer_control);
        assert!(app.route_managed_input(SOURCE, &RawInputEvent::Unsupported, Some(b"\x1b[999z")));
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_deref()
            .unwrap()
            .contains("lifecycle is unknown"));
    }

    #[test]
    fn paste_control_characters_never_enter_outer_control() {
        let mut app = app();
        let paste = raw(b"\x1b[200~\x1f\x1b[47;5u\x1b[201~");
        assert!(app.route_managed_input(SOURCE, &paste.event, paste.bytes.as_deref()));
        assert!(!app.state.managed_view.presentation.outer_control);
        app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
        assert!(!app.route_managed_input(SOURCE, &paste.event, paste.bytes.as_deref()));
    }

    #[cfg(unix)]
    mod writable_paste {
        mod goto;

        use super::*;
        use crate::api::schema::AttachmentConnectParams;
        use crate::app::managed_view::DisplayedManaged;
        use crate::app::test_support::{app_from_state, legacy_control_snapshot};
        use crate::app::{AppState, Mode};
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        struct Fixture(std::path::PathBuf);

        impl Fixture {
            fn new() -> Self {
                let root = std::path::PathBuf::from(
                    std::env::var_os("TMPDIR")
                        .expect("validation must supply verified disk-backed TMPDIR"),
                );
                assert!(!root.starts_with("/tmp") && !root.starts_with("/dev/shm"));
                let fixture = Self(root.join(format!("managed-paste-{}", uuid::Uuid::new_v4())));
                std::fs::create_dir(&fixture.0).unwrap();
                let program = fixture.0.join("fake-ssh");
                std::fs::write(&program, FAKE_SSH).unwrap();
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
                fixture
            }

            fn records(&self) -> Vec<serde_json::Value> {
                match std::fs::read_to_string(self.0.join("records")) {
                    Ok(text) => text
                        .lines()
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    Err(error) => panic!("cannot read remote records: {error}"),
                }
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                // The later-declared App drops and joins its manager before fixture cleanup.
                if let Err(error) = std::fs::remove_dir_all(&self.0) {
                    eprintln!(
                        "managed paste fixture cleanup {}: {error}",
                        self.0.display()
                    );
                    assert!(
                        std::thread::panicking(),
                        "managed paste fixture cleanup failed"
                    );
                }
            }
        }

        fn until(app: &mut App, mut condition: impl FnMut(&App) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.attachments.poll();
                app.prepare_managed_view(false);
                if condition(app) {
                    return;
                }
                assert!(Instant::now() < deadline, "managed paste fixture timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn route(app: &mut App, bytes: &[u8]) {
            let mut framer = crate::raw_input::RawInputFramer::default();
            let mut events = framer.push_preserving(bytes);
            events.extend(framer.flush_preserving());
            app.route_client_envelopes_from(SOURCE, events, false);
        }

        fn connected(fixture: &Fixture) -> App {
            let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
            app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
            app.state.managed_view.source = SOURCE;
            let info = app
                .attachments
                .connect(AttachmentConnectParams {
                    target: "fixture".into(),
                    session: "default".into(),
                    binary: "kitsune".into(),
                    cols: 80,
                    rows: 24,
                })
                .unwrap();
            until(&mut app, |app| {
                app.state.managed_view.catalog.first().is_some_and(|entry| {
                    entry.info.cache_valid
                        && entry
                            .inventory
                            .as_ref()
                            .is_some_and(|inventory| inventory.runtime.is_some())
                })
            });
            let selected = ManagedAttachmentTarget {
                target: AttachmentTarget {
                    attachment_id: info.attachment_id,
                    generation: info.generation,
                },
                runtime: RuntimeId::Remote {
                    endpoint: "fixture".into(),
                    session: "default".into(),
                    incarnation: "paste-owner".into(),
                },
            };
            app.select_content(SOURCE, SelectedContent::Managed(selected.clone()));
            app.state.managed_view.presentation.displayed = Some(DisplayedManaged {
                selected,
                rect: Rect::new(20, 4, 80, 24),
                geometry: Some(AttachmentGeometry { cols: 80, rows: 24 }),
                sequence: app.state.managed_view.presentation.selection_sequence,
            });
            app.state.mode = Mode::Terminal;
            assert!(app.managed_input_context(SOURCE).unwrap().writable);
            app
        }

        #[test]
        fn outer_control_consumes_paste_and_exit_restores_atomic_remote_paste() {
            for mode in [Mode::Terminal, Mode::Navigate] {
                let fixture = Fixture::new();
                let mut app = connected(&fixture);
                app.state.mode = mode;
                assert!(app.managed_input_context(SOURCE).unwrap().writable);
                route(&mut app, b"\x1f");
                assert!(app.state.managed_view.presentation.outer_control);
                let native = legacy_control_snapshot(&app);

                app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
                let dialog_paste = raw(b"\x1b[200~dialog-host\x1b[201~");
                assert!(!app.route_managed_input(
                    SOURCE,
                    &dialog_paste.event,
                    dialog_paste.bytes.as_deref()
                ));
                route(&mut app, b"\x1b[200~dialog-host\x1b[201~");
                assert_eq!(
                    app.state
                        .managed_view
                        .presentation
                        .connect_dialog
                        .as_ref()
                        .unwrap()
                        .host,
                    "dialog-host"
                );
                app.state.managed_view.presentation.connect_dialog = None;
                assert!(fixture.records().is_empty());
                assert_eq!(native, legacy_control_snapshot(&app));
                assert!(app.state.managed_view.presentation.outer_control);

                let paste = b"\x1b[200~cvgzC?\r\n\x02\x1f\x1b[47;5u\x1b[201~";
                let input = raw(paste);
                assert!(
                    matches!(&input.event, RawInputEvent::Paste(text) if text == "cvgzC?\r\n\x02\x1f\x1b[47;5u")
                );
                assert!(app.route_managed_input(SOURCE, &input.event, input.bytes.as_deref()));
                route(&mut app, paste);
                assert!(fixture.records().is_empty());
                assert_eq!(native, legacy_control_snapshot(&app));
                assert_eq!(app.state.mode, mode);
                assert!(app.state.managed_view.presentation.outer_control);
                assert!(app.managed_input_context(SOURCE).unwrap().writable);

                route(&mut app, b"\x1b");
                assert!(!app.state.managed_view.presentation.outer_control);
                assert!(app.managed_input_context(SOURCE).unwrap().writable);
                let restored = "restored:cvgzC?\r\n\x02\x1f\x1b[47;5u";
                route(&mut app, format!("\x1b[200~{restored}\x1b[201~").as_bytes());
                let encoded = STANDARD.encode(restored);
                until(&mut app, |_| {
                    std::fs::read_to_string(fixture.0.join("records"))
                        .is_ok_and(|text| text.ends_with('\n') && text.contains(&encoded))
                });
                assert_eq!(native, legacy_control_snapshot(&app));
                app.state.assert_invariants_for_test();
                drop(app);
                // FIFO delivery plus manager shutdown makes this also check for delayed leaks.
                let records = fixture.records();
                assert_eq!(records.len(), 1);
                assert_eq!(records[0]["type"], "paste");
                assert_eq!(
                    STANDARD
                        .decode(records[0]["data_base64"].as_str().unwrap())
                        .unwrap(),
                    restored.as_bytes()
                );
            }
        }

        const FAKE_SSH: &str = r#"#!/usr/bin/env python3
import base64, json, os, shlex, sys
root = os.path.dirname(__file__)
args = shlex.split(sys.argv[-1])
def emit(kind, **fields):
    print(json.dumps(dict(version=1, type=kind, **fields)), flush=True)
if 'client-bridge' not in args:
    runtime = dict(runtime_control=dict(version=1), embedded_attachment=dict(version=1), attachment_stream=dict(version=1), attachment_control=dict(version=1), attachment_input_fence=dict(version=1), incarnation='paste-owner', session='default', version='fixture', protocol=9999, focused_workspace_id=None, workspaces=[])
    print(json.dumps(dict(id='cli:api:describe', result=dict(type='runtime_description', runtime=runtime))), flush=True)
    raise SystemExit(0)
def value(prefix): return next(a[len(prefix):] for a in args if a.startswith(prefix))
emit('ready', nonce=value('--nonce='), owner=value('--expected-incarnation='), session='default', encoding='terminal-ansi')
emit('frame', seq=1, cols=int(value('--cols=')), rows=int(value('--rows=')), full=True, data_base64=base64.b64encode(b'REMOTE').decode())
for line in sys.stdin:
    message = json.loads(line)
    if message['type'] == 'ping': emit('pong')
    elif message['type'] == 'input_fence': emit('input_fence_ack', id=message['id'])
    elif message['type'] == 'detach':
        emit('closed', reason='detached')
        break
    else:
        with open(os.path.join(root, 'records'), 'a') as out: out.write(json.dumps(message) + '\n')
"#;
    }

    #[test]
    fn source_cancellation_keeps_tombstones_before_native_and_dialog_fallback() {
        let mut app = app();
        let owner = app.managed_input.sources.entry(SOURCE).or_default();
        owner.keys.insert(KeyCode::Char('a'), Some(target()));
        owner.targets.push(target());
        app.cancel_managed_input_source(SOURCE);
        app.cancel_managed_input_source(SOURCE);
        assert!(app.managed_input.sources[&SOURCE].targets.is_empty());
        assert_eq!(
            app.managed_input.sources[&SOURCE].keys[&KeyCode::Char('a')],
            None
        );
        app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
        let release = raw(b"\x1b[97;1:3u");
        assert!(app.route_managed_input(SOURCE, &release.event, release.bytes.as_deref()));
        app.state.managed_view.presentation.content = SelectedContent::Native;
        let repeat = raw(b"\x1b[97;1:2u");
        assert!(app.route_managed_input(SOURCE, &repeat.event, repeat.bytes.as_deref()));
        assert!(!app.route_managed_input(SOURCE + 1, &repeat.event, repeat.bytes.as_deref()));
        let press = raw(b"\x1b[97;1:1u");
        assert!(!app.route_managed_input(SOURCE, &press.event, press.bytes.as_deref()));
        assert!(!app.route_managed_input(SOURCE, &repeat.event, repeat.bytes.as_deref()));
    }

    #[test]
    fn generation_transfer_cancels_old_held_owner_before_new_projection() {
        let mut app = app();
        app.managed_input
            .sources
            .entry(SOURCE)
            .or_default()
            .keys
            .insert(KeyCode::Char('a'), Some(target()));
        let SelectedContent::Managed(mut selected) =
            app.state.managed_view.presentation.content.clone()
        else {
            panic!("managed");
        };
        selected.target.generation += 1;
        app.select_content(SOURCE, SelectedContent::Managed(selected));
        assert_eq!(
            app.managed_input.sources[&SOURCE].keys[&KeyCode::Char('a')],
            None
        );
        let release = raw(b"\x1b[97;1:3u");
        assert!(app.route_managed_input(SOURCE, &release.event, release.bytes.as_deref()));
        assert_eq!(app.state.managed_view.presentation.selection_sequence, 1);
    }

    #[test]
    fn helper_blur_cancels_only_its_native_pointer_without_committing_drag() {
        let mut app = app();
        app.state.managed_view.presentation.content = SelectedContent::Native;
        let down = RawInputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::empty(),
        });
        assert!(!app.route_managed_input(SOURCE, &down, None));
        app.state.drag = Some(crate::app::state::DragState {
            target: crate::app::state::DragTarget::SidebarDivider,
        });
        app.state.workspace_press = Some(crate::app::state::WorkspacePressState {
            workspace_id: "exact-workspace".into(),
            start_col: 1,
            start_row: 1,
        });
        app.state.tab_press = Some(crate::app::state::TabPressState {
            ws_idx: 0,
            tab_idx: 0,
            start_col: 1,
            start_row: 1,
        });
        assert!(!app.route_managed_input(
            SOURCE + 1,
            &RawInputEvent::OuterFocusLost,
            Some(b"\x1b[O")
        ));
        assert!(app.state.drag.is_some());
        assert!(!app.route_managed_input(SOURCE, &RawInputEvent::OuterFocusLost, Some(b"\x1b[O")));
        assert!(app.state.drag.is_none());
        assert!(app.state.workspace_press.is_none());
        assert!(app.state.tab_press.is_none());
    }

    #[test]
    fn held_remote_release_precedes_dialog_and_unwritable_owner_stays_suppressed() {
        let mut app = app();
        app.managed_input
            .sources
            .entry(SOURCE)
            .or_default()
            .keys
            .insert(KeyCode::Char('/'), Some(target()));
        app.state.managed_view.presentation.connect_dialog = Some(ConnectDialog::default());
        let release = raw(b"\x1b[47;5:3u");
        assert!(app.route_managed_input(SOURCE, &release.event, release.bytes.as_deref()));
        assert_eq!(
            app.managed_input.sources[&SOURCE].keys[&KeyCode::Char('/')],
            None
        );
        assert!(app.state.managed_view.presentation.connect_dialog.is_some());
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_deref()
            .unwrap()
            .contains("held input cancelled"));
    }

    #[test]
    fn rejected_remote_pointer_down_cannot_release_into_native_content() {
        let mut app = app();
        use crate::app::managed_view::DisplayedManaged;
        let SelectedContent::Managed(selected) =
            app.state.managed_view.presentation.content.clone()
        else {
            panic!("managed");
        };
        app.state.managed_view.presentation.displayed = Some(DisplayedManaged {
            selected,
            rect: Rect::new(20, 4, 80, 24),
            geometry: None,
            sequence: 0,
        });
        let mouse = |kind, column| {
            RawInputEvent::Mouse(MouseEvent {
                kind,
                column,
                row: 6,
                modifiers: KeyModifiers::empty(),
            })
        };
        assert!(app.route_managed_input(
            SOURCE,
            &mouse(MouseEventKind::Down(MouseButton::Left), 25),
            None
        ));
        app.state.managed_view.presentation.content = SelectedContent::Native;
        assert!(app.route_managed_input(
            SOURCE,
            &mouse(MouseEventKind::Drag(MouseButton::Left), 0),
            None
        ));
        assert!(app.route_managed_input(
            SOURCE,
            &mouse(MouseEventKind::Up(MouseButton::Left), 0),
            None
        ));
    }

    #[test]
    fn key_owner_limit_fails_closed_without_unbounded_tombstones() {
        let mut app = app();
        let owner = app.managed_input.sources.entry(SOURCE).or_default();
        for value in 0..MAX_KEYS {
            owner.keys.insert(
                KeyCode::Char(char::from_u32(0x1000 + value as u32).unwrap()),
                None,
            );
        }
        let key = RawInputEvent::Key(TerminalKey::new(KeyCode::Char('z'), KeyModifiers::empty()));
        assert!(app.route_managed_input(SOURCE, &key, Some(b"\x1b[122u")));
        assert!(app.managed_input.sources[&SOURCE].exhausted);
        assert_eq!(app.managed_input.sources[&SOURCE].keys.len(), MAX_KEYS);
    }

    #[test]
    fn native_undo_is_not_owned_and_host_reports_keep_local_classification() {
        let mut app = app();
        app.state.managed_view.presentation.content = SelectedContent::Native;
        let undo = raw(b"\x1f");
        assert!(!app.route_managed_input(SOURCE, &undo.event, undo.bytes.as_deref()));
        assert!(app.managed_input.sources.is_empty());
        let report = raw(b"\x1b]10;#112233\x07");
        assert!(!app.route_managed_input(SOURCE, &report.event, report.bytes.as_deref()));
    }

    #[test]
    fn enhanced_committed_keys_still_have_physical_ownership() {
        let key = TerminalKey::new(KeyCode::Char('a'), KeyModifiers::empty()).as_text_commit();
        assert!(key.is_text_commit);
        assert!(has_key_lifecycle(key, Some(b"\x1b[97;1:1u")));
        assert!(!has_key_lifecycle(key, Some(b"a")));
        assert!(!has_key_lifecycle(
            TerminalKey::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
            Some(b"\x1f")
        ));
    }

    #[test]
    fn semantic_mouse_translation_clamps_pinned_release() {
        let rect = Rect::new(20, 4, 80, 24);
        let geometry = AttachmentGeometry { cols: 80, rows: 24 };
        let mouse = MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 500,
            row: 0,
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(
            encode_mouse(mouse, rect, geometry),
            Some(b"\x1b[<16;80;1m".to_vec())
        );
        assert_eq!(
            encode_mouse(mouse, rect, AttachmentGeometry { cols: 0, rows: 24 }),
            None
        );
    }

    #[test]
    fn semantic_mouse_does_not_depend_on_local_pane_protocol() {
        let rect = Rect::new(20, 4, 80, 24);
        let geometry = AttachmentGeometry { cols: 80, rows: 24 };
        let mouse = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Right),
            column: 23,
            row: 6,
            modifiers: KeyModifiers::ALT | KeyModifiers::SHIFT,
        };
        assert_eq!(
            encode_mouse(mouse, rect, geometry),
            Some(b"\x1b[<46;4;3M".to_vec())
        );
    }
}
