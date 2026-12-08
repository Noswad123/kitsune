use super::*;
use crate::app::test_support::app_from_state;
use crate::raw_input::{RawInputEnvelope, RawInputFramer};
use std::time::{Duration, Instant};

fn raw(app: &mut App, source: u64, bytes: &[u8]) {
    let mut framer = RawInputFramer::default();
    app.route_client_envelopes_from(source, framer.push_preserving(bytes), false);
}

fn mouse(app: &mut App, source: u64, x: u16, y: u16, kind: MouseEventKind) {
    app.route_client_envelopes_from(
        source,
        vec![RawInputEnvelope {
            event: RawInputEvent::Mouse(crossterm::event::MouseEvent {
                column: x,
                row: y,
                kind,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }),
            bytes: None,
        }],
        false,
    );
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    app.prepare_managed_view(false);
    let (buffer, _) = crate::server::render_stream::render_virtual_with_runtime_registry(
        &mut app.state,
        &app.terminal_runtimes,
        Rect::new(0, 0, width, height),
        true,
        Default::default(),
    );
    app.state.commit_integration_views_render();
    app.state.commit_managed_render();
    buffer
}

fn outer_control_app(mode: Mode) -> App {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.project_managed_client(1, &ClientPresentation::default(), false);
    app.select_content(
        1,
        SelectedContent::Managed(ManagedAttachmentTarget {
            target: AttachmentTarget {
                attachment_id: "no-transport".into(),
                generation: 1,
            },
            runtime: RuntimeId::Remote {
                endpoint: "fixture".into(),
                session: "default".into(),
                incarnation: "owner".into(),
            },
        }),
    );
    app.state.mode = mode;
    app.state.managed_view.presentation.outer_control = true;
    app
}

#[test]
fn outer_control_allowlist_consumes_unmatched_pane_tab_and_custom_bindings() {
    for mode in [Mode::Terminal, Mode::Navigate] {
        let mut app = outer_control_app(mode);
        let config: crate::config::Config = toml::from_str(
            r#"
[[keys.command]]
key = "prefix+g"
command = "must-not-run"
type = "pane"
"#,
        )
        .unwrap();
        app.state.keybinds = config.keybinds();
        assert_eq!(app.state.keybinds.custom_commands.len(), 1);
        let before = crate::app::test_support::legacy_control_snapshot(&app);
        // New tab, split, indexed tab, custom command, unmatched key, zoom and prefix.
        for bytes in [b"c".as_slice(), b"v", b"1", b"g", b"~", b"z", b"\x02"] {
            let mut framer = RawInputFramer::default();
            let input = framer.push_preserving(bytes).remove(0);
            assert!(!app.route_managed_input(1, &input.event, input.bytes.as_deref()));
            assert!(app.handle_outer_dialog_input(1, &input.event));
            assert_eq!(
                before,
                crate::app::test_support::legacy_control_snapshot(&app)
            );
            raw(&mut app, 1, bytes);
            assert_eq!(
                before,
                crate::app::test_support::legacy_control_snapshot(&app)
            );
        }
        assert!(app.route_managed_outer_input(1, &RawInputEvent::Paste("cvg".into())));
        assert!(!app.route_managed_outer_input(2, &RawInputEvent::Paste("cvg".into())));
        app.state.assert_invariants_for_test();
    }
}

#[test]
fn outer_control_terminal_mode_dispatches_connect_help_and_safe_global() {
    let mut app = outer_control_app(Mode::Terminal);
    let sidebar = app.state.sidebar_collapsed;
    raw(&mut app, 1, b"b");
    assert_ne!(app.state.sidebar_collapsed, sidebar);
    assert_eq!(app.state.mode, Mode::Terminal);
    raw(&mut app, 1, b"C");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    assert!(
        app.state
            .managed_view
            .presentation
            .connect_dialog
            .as_ref()
            .unwrap()
            .input_released
    );
    app.state.managed_view.presentation.connect_dialog = None;
    raw(&mut app, 1, b"?");
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert!(app.state.managed_active());
}

#[test]
fn connect_dialog_passes_focus_reports_and_clears_pending_pointer() {
    for managed in [false, true] {
        let mut app = outer_control_app(Mode::Terminal);
        if !managed {
            app.select_content(1, SelectedContent::Native);
        }
        app.state.open_connect_dialog();
        app.state.managed_view.presentation.remote_press = Some(WorkspaceIntent {
            target: machines::WorkspaceRef {
                runtime: RuntimeId::Local,
                workspace: "pending".into(),
            },
            generation: 1,
        });
        let before = crate::app::test_support::legacy_control_snapshot(&app);
        for event in [
            RawInputEvent::OuterFocusGained,
            RawInputEvent::OuterFocusLost,
        ] {
            assert!(!app.handle_outer_dialog_input(1, &event));
            assert!(app.state.managed_view.presentation.connect_dialog.is_some());
        }
        assert!(app.state.managed_view.presentation.remote_press.is_none());
        assert_eq!(
            before,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
    }
}

#[test]
fn managed_global_menu_allows_disconnect_and_local_return() {
    let mut app = outer_control_app(Mode::GlobalMenu);
    for forbidden in ["settings", "what's new"] {
        assert!(!app.state.global_menu_labels().contains(&forbidden));
    }
    let disconnect = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "disconnect machine")
        .unwrap();
    app.state.global_menu.highlighted = disconnect;
    raw(&mut app, 1, b"\r");
    assert!(app.state.managed_active());
    assert!(!app.state.managed_view.request_disconnect);
    assert!(app.state.managed_view.presentation.notice.is_some());

    app.state.mode = Mode::GlobalMenu;
    let local = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "return to Local")
        .unwrap();
    app.state.global_menu.highlighted = local;
    raw(&mut app, 1, b"\r");
    assert!(!app.state.managed_active());
    assert_eq!(
        app.state.managed_view.presentation.content,
        SelectedContent::Native
    );
    app.state.assert_invariants_for_test();
}

#[test]
fn configured_prefix_and_launcher_open_client_owned_connect_dialog() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.mode = Mode::Terminal;
    draw(&mut app, 120, 36);
    raw(&mut app, 1, b"\x02C");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    raw(&mut app, 1, b"fixture");
    assert_eq!(
        app.state
            .managed_view
            .presentation
            .connect_dialog
            .as_ref()
            .unwrap()
            .host,
        "fixture"
    );
    assert!(app.handle_outer_dialog_input(
        1,
        &RawInputEvent::Key(crate::input::TerminalKey::from(
            crossterm::event::KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE)
        ))
    ));
    let launcher = app.state.global_launcher_rect();
    mouse(
        &mut app,
        1,
        launcher.x,
        launcher.y,
        MouseEventKind::Down(MouseButton::Left),
    );
    assert_eq!(app.state.mode, Mode::GlobalMenu);
    let index = app
        .state
        .global_menu_labels()
        .iter()
        .position(|label| *label == "connect machine")
        .unwrap();
    app.state.global_menu.highlighted = index;
    raw(&mut app, 1, b"\r");
    assert!(app.state.managed_view.presentation.connect_dialog.is_some());
    app.state.assert_invariants_for_test();
}

#[test]
fn native_promotion_preserves_modal_and_embedded_projection_never_manages() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    app.state.mode = Mode::RenameWorkspace;
    app.project_managed_client(1, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::RenameWorkspace);
    let selected = ManagedAttachmentTarget {
        target: AttachmentTarget {
            attachment_id: "connection".into(),
            generation: 8,
        },
        runtime: RuntimeId::Remote {
            endpoint: "host".into(),
            session: "default".into(),
            incarnation: "owner".into(),
        },
    };
    app.select_content(1, SelectedContent::Managed(selected.clone()));
    let managed = app.capture_managed_client();
    assert!(app.state.managed_active());
    assert_eq!(
        app.state.managed_view.presentation.native_mode,
        Some(Mode::RenameWorkspace)
    );
    let saved = app.state.save_sidebar_presentation();
    app.project_managed_client(2, &managed, true);
    draw(&mut app, 120, 36);
    assert!(!app.state.managed_active());
    assert!(app.managed_input_context(2).is_none());
    app.select_content(2, SelectedContent::Managed(selected));
    assert_eq!(
        app.state.managed_view.presentation.content,
        SelectedContent::Native
    );
    app.state.open_connect_dialog();
    assert!(app.state.managed_view.presentation.connect_dialog.is_none());
    app.state.restore_sidebar_presentation(saved);
    assert_eq!(app.state.managed_view.presentation.content, managed.content);
    app.project_managed_client(3, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::RenameWorkspace);
    assert!(!app.state.managed_active());
    app.state.mode = Mode::KeybindHelp;
    app.state.keybind_help.query = "native query".into();
    app.project_managed_client(1, &managed, false);
    app.state.keybind_help.query = "remote query".into();
    app.project_managed_client(3, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert_eq!(app.state.keybind_help.query, "native query");
    app.project_managed_client(4, &ClientPresentation::default(), false);
    assert_eq!(app.state.mode, Mode::KeybindHelp);
    assert_eq!(app.state.keybind_help.query, "native query");
    app.state.assert_invariants_for_test();
}

#[test]
fn isolated_vt_preserves_cells_and_denies_host_effects_without_pane_identity() {
    let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
    let before = crate::app::test_support::legacy_control_snapshot(&app);
    let target = AttachmentTarget {
        attachment_id: "connection".into(),
        generation: 1,
    };
    app.consume_managed_frame(&target, &AttachmentFrame { cursor: 1, seq: 1, cols: 20, rows: 4, full: true,
        data_base64: STANDARD.encode(b"\x1b[38;2;1;2;3mR\x1b[38;5;42mI\x1b[1mB\x1b]52;c;SG9zdA==\x07\x1b]7;file://host/private\x07\x1b[6n"),
    }).unwrap();
    let terminal = &mut app.managed_terminals[0];
    assert_eq!(terminal.snapshot[(0, 0)].symbol(), "R");
    assert_eq!(
        terminal.snapshot[(0, 0)].fg,
        ratatui::style::Color::Rgb(1, 2, 3)
    );
    assert_eq!(
        terminal.snapshot[(1, 0)].fg,
        ratatui::style::Color::Indexed(42)
    );
    assert!(terminal.snapshot[(2, 0)]
        .modifier
        .contains(ratatui::style::Modifier::BOLD));
    assert!(terminal.parser.take_clipboard_writes().is_empty());
    assert!(terminal.parser.take_pwd_changes().is_empty());
    assert_eq!(
        before,
        crate::app::test_support::legacy_control_snapshot(&app)
    );
    app.state.assert_invariants_for_test();
}

#[cfg(unix)]
pub(super) mod live {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) struct Fixture(pub(crate) std::path::PathBuf);
    impl Fixture {
        pub(crate) fn new() -> Self {
            let root = std::path::PathBuf::from(
                std::env::var_os("TMPDIR")
                    .expect("validation must supply verified disk-backed TMPDIR"),
            );
            assert!(!root.starts_with("/tmp") && !root.starts_with("/dev/shm"));
            let fixture = Self(root.join(format!("managed-ui-{}", uuid::Uuid::new_v4().simple())));
            std::fs::create_dir(&fixture.0).unwrap();
            let program = fixture.0.join("fake-ssh");
            std::fs::write(&program, FAKE_SSH).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            fixture
        }
    }

    #[test]
    fn monolith_consumes_before_prepare_and_preserves_later_publications() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        let info = app
            .attachments
            .connect(AttachmentConnectParams {
                target: "private-fixture".into(),
                session: "default".into(),
                binary: "kitsune".into(),
                cols: 80,
                rows: 24,
            })
            .unwrap();
        let target = target(&info);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.attachments.poll();
            if app.consume_attachment_changes() {
                app.prepare_managed_view(false);
            }
            if app
                .state
                .machine_inventories
                .first()
                .is_some_and(|inventory| inventory.status == ConnectionStatus::Ready)
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.state.managed_active());
        assert!(!app.render_dirty.load(std::sync::atomic::Ordering::Acquire));
        // A publication after consumption must survive preparation of an older turn.
        app.consume_attachment_changes();
        app.attachments.close(&target).unwrap();
        app.prepare_managed_view(false);
        assert!(app.consume_attachment_changes());
        app.state.assert_invariants_for_test();
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            // App is declared after this fixture, so Manager has joined all private children first.
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("managed UI fixture cleanup {}: {error}", self.0.display());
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
            assert!(Instant::now() < deadline, "managed UI path timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn real_dialog_manager_inventory_qualified_click_vt_pixels_and_raw_input_chain() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        app.state.mode = Mode::Terminal;
        draw(&mut app, 120, 36);
        raw(&mut app, 1, b"\x02C");
        let dialog = app
            .state
            .managed_view
            .presentation
            .connect_dialog
            .as_mut()
            .unwrap();
        dialog.host = "private-fixture".into();
        assert_eq!(dialog.session, "default");
        assert_eq!(dialog.binary, "kitsune");
        raw(&mut app, 1, b"\r");
        assert!(app.state.managed_view.presentation.connect_dialog.is_none());
        assert_eq!(app.state.managed_view.catalog.len(), 1);
        assert!(app.state.machine_presentation.expanded.is_empty());
        until(&mut app, |app| {
            app.state
                .machine_inventories
                .first()
                .is_some_and(|inventory| inventory.status == ConnectionStatus::Ready)
        });
        let generation = app.state.machine_inventories[0].generation;
        draw(&mut app, 120, 36);
        let header = app.state.view.machine_geometry.rows.iter().find(|area| matches!(&area.row.kind, machines::RowKind::Header { runtime, .. } if *runtime != RuntimeId::Local)).unwrap().rect;
        mouse(
            &mut app,
            1,
            header.x,
            header.y,
            MouseEventKind::Down(MouseButton::Left),
        );
        draw(&mut app, 120, 36);
        let row = app.state.view.machine_geometry.rows.iter().find(|area| matches!(&area.row.kind, machines::RowKind::Workspace { intent, .. } if intent.target.runtime != RuntimeId::Local)).unwrap().rect;
        mouse(
            &mut app,
            1,
            row.x + 1,
            row.y,
            MouseEventKind::Down(MouseButton::Left),
        );
        mouse(
            &mut app,
            1,
            row.x + 1,
            row.y,
            MouseEventKind::Up(MouseButton::Left),
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_some());
        until(&mut app, |app| {
            app.state.managed_active() && app.state.managed_view.snapshot.is_some()
        });
        let native = crate::app::test_support::legacy_control_snapshot(&app);
        let buffer = draw(&mut app, 120, 36);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("REMOTE PIXELS"));
        assert!(app.state.view.pane_infos.is_empty());
        assert!(app.state.view.tab_hit_areas.is_empty());
        assert_eq!(app.state.machine_inventories[0].generation, generation);
        assert!(app.managed_input_context(1).unwrap().writable);
        assert!(app.managed_input_context(2).is_none());
        let displayed = app.state.managed_view.presentation.displayed.take();
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.presentation.displayed = displayed;
        app.state.managed_view.presentation.selection_sequence += 1;
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.presentation.selection_sequence -= 1;
        let inventory = app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap();
        inventory.stale = true;
        assert!(
            app.managed_input_context(1).unwrap().writable,
            "stale metadata does not revoke a known live control surface"
        );
        let runtime = app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap();
        let owner = std::mem::replace(&mut runtime.incarnation, "replacement".into());
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.managed_view.catalog[0]
            .inventory
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .incarnation = owner;
        raw(&mut app, 1, b"\x02x");
        until(&mut app, |_| {
            std::fs::read_to_string(fixture.0.join("input"))
                .is_ok_and(|records| records.contains("Ag==") && records.contains("eA=="))
        });
        raw(&mut app, 1, b"\x1f");
        assert!(app.state.managed_view.presentation.outer_control);
        raw(&mut app, 1, b"\x1f");
        assert!(!app.state.managed_view.presentation.outer_control);
        until(&mut app, |_| {
            std::fs::read_to_string(fixture.0.join("input"))
                .is_ok_and(|records| records.contains("Hw=="))
        });
        assert_eq!(
            native,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
        let selected = app.state.managed_view.presentation.content.clone();
        draw(&mut app, 30, 12);
        assert_eq!(app.state.managed_view.presentation.content, selected);
        assert!(!app.managed_input_context(1).unwrap().writable);
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn control_without_input_fence_is_unavailable_and_never_writes_hidden_local() {
        let fixture = Fixture::new();
        std::fs::write(fixture.0.join("no-fence"), "").unwrap();
        let mut app = app_from_state(AppState::test_with_adversarial_identity_state());
        app.attachments.set_ssh_program(fixture.0.join("fake-ssh"));
        app.project_managed_client(1, &ClientPresentation::default(), false);
        let info = app
            .attachments
            .connect(AttachmentConnectParams {
                target: "private-fixture".into(),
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
        let entry = &app.state.managed_view.catalog[0];
        let runtime = entry.inventory.as_ref().unwrap().runtime.as_ref().unwrap();
        assert_eq!(runtime.attachment_control.as_ref().unwrap().version, 1);
        assert!(runtime.attachment_input_fence.is_none());
        let selected = ManagedAttachmentTarget {
            target: target(&info),
            runtime: runtime_id(&info, runtime),
        };
        let intent = WorkspaceIntent {
            target: machines::WorkspaceRef {
                runtime: selected.runtime.clone(),
                workspace: "w-remote".into(),
            },
            generation: info.generation,
        };
        draw(&mut app, 120, 36);
        assert_eq!(
            app.state.managed_view.catalog[0].info.phase,
            AttachmentPhase::Ready
        );
        assert!(matches!(&app.state.machine_inventories[0].status,
            ConnectionStatus::Unavailable(message) if message.contains("attachment_input_fence version 1") && message.contains("upgrade and reconnect")));
        app.state.managed_view.request_focus = Some(intent.clone());
        app.process_managed_requests(1);
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Native
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_none());
        assert!(app
            .state
            .managed_view
            .presentation
            .notice
            .as_ref()
            .unwrap()
            .contains("upgrade and reconnect"));

        // A restored/previous selection must stay remote and inert, never fall back to Local.
        app.select_content(1, SelectedContent::Managed(selected.clone()));
        let buffer = draw(&mut app, 120, 36);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("REMOTE PIXELS"));
        assert!(app
            .state
            .managed_view
            .presentation
            .displayed
            .as_ref()
            .unwrap()
            .geometry
            .is_some());
        assert!(!app.managed_input_context(1).unwrap().writable);
        let native = crate::app::test_support::legacy_control_snapshot(&app);
        app.state.managed_view.request_focus = Some(intent);
        app.process_managed_requests(1);
        raw(&mut app, 1, b"cvgz");
        assert_eq!(
            app.state.managed_view.presentation.content,
            SelectedContent::Managed(selected)
        );
        assert!(app.state.managed_view.presentation.pending_focus.is_none());
        assert!(!app.managed_input_context(1).unwrap().writable);
        assert!(app.state.view.pane_infos.is_empty());
        assert!(app.state.view.tab_hit_areas.is_empty());
        assert_eq!(
            native,
            crate::app::test_support::legacy_control_snapshot(&app)
        );
        drop(app);
        assert!(!fixture.0.join("focus").exists());
        assert!(!fixture.0.join("input").exists());
    }

    const FAKE_SSH: &str = r#"#!/usr/bin/env python3
import base64, json, os, shlex, sys
root = os.path.dirname(__file__)
args = shlex.split(sys.argv[-1])
def emit(kind, **fields):
    print(json.dumps(dict(version=1, type=kind, **fields)), flush=True)
if 'client-bridge' not in args:
    if 'focus-workspace' in args:
        workspace = args[-1]
        with open(os.path.join(root, 'focus'), 'w') as out: out.write(workspace)
        print(json.dumps(dict(id='cli:api:focus-workspace', result=dict(type='runtime_workspace_focused', incarnation='ui-owner', workspace_id=workspace))), flush=True)
    else:
        path = os.path.join(root, 'focus')
        focused = open(path).read() if os.path.exists(path) else None
        runtime = dict(runtime_control=dict(version=1), embedded_attachment=dict(version=1), attachment_stream=dict(version=1), attachment_control=dict(version=1), incarnation='ui-owner', session='default', version='fixture', protocol=9999, focused_workspace_id=focused, workspaces=[dict(workspace_id='w-remote', label='Remote workspace')])
        if not os.path.exists(os.path.join(root, 'no-fence')):
            runtime['attachment_input_fence'] = dict(version=1)
        print(json.dumps(dict(id='cli:api:describe', result=dict(type='runtime_description', runtime=runtime))), flush=True)
    raise SystemExit(0)
def value(prefix): return next(a[len(prefix):] for a in args if a.startswith(prefix))
emit('ready', nonce=value('--nonce='), owner=value('--expected-incarnation='), session='default', encoding='terminal-ansi')
cols, rows, seq = int(value('--cols=')), int(value('--rows=')), 0
def frame(full):
    global seq
    seq += 1
    emit('frame', seq=seq, cols=cols, rows=rows, full=full, data_base64=base64.b64encode(b'\x1b[2J\x1b[HREMOTE PIXELS').decode())
frame(True)
for line in sys.stdin:
    message = json.loads(line)
    if message['type'] == 'ping': emit('pong')
    elif message['type'] == 'input_fence': emit('input_fence_ack', id=message['id'])
    elif message['type'] == 'input':
        with open(os.path.join(root, 'input'), 'a') as out: out.write(message['data_base64'] + '\n')
        frame(False)
    elif message['type'] == 'resize':
        cols, rows = message['cols'], message['rows']
        frame(True)
    elif message['type'] == 'detach':
        emit('closed', reason='detached')
        break
"#;
}
