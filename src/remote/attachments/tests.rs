use super::*;

fn manager() -> Manager {
    Manager::new(
        "parent".into(),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Notify::new()),
    )
}
fn params(owner: &str) -> AttachmentOpenParams {
    AttachmentOpenParams {
        target: "fixture".into(),
        session: "remote".into(),
        binary: "kitsune".into(),
        expected_incarnation: owner.into(),
        cols: 80,
        rows: 24,
    }
}
fn target(info: &AttachmentInfo) -> AttachmentTarget {
    AttachmentTarget {
        attachment_id: info.attachment_id.clone(),
        generation: info.generation,
    }
}

#[test]
fn admission_rejects_self_and_invalid_tokens_without_spawn() {
    let mut manager = manager();
    assert_eq!(
        manager.open(params("parent")).unwrap_err().code,
        "attachment_self_owner"
    );
    assert_eq!(
        manager.open(params("")).unwrap_err().code,
        "invalid_incarnation"
    );
    let mut invalid = params("other");
    invalid.target = "-option".into();
    assert_eq!(manager.open(invalid).unwrap_err().code, "invalid_target");
    assert!(manager.entries.is_empty());
    assert!(manager.next_deadline(Instant::now()).is_none());
}

#[test]
fn streaming_command_reuses_control_security_and_quotes_each_bridge_argument() {
    let endpoint = Endpoint::new("fixture".into(), "remote".into(), "kitsune".into()).unwrap();
    let command = endpoint.stream_command(&[
        "client-bridge".into(),
        "--expected-incarnation=owner' ; echo bad".into(),
        "--nonce=nonce".into(),
        "--cols=80".into(),
        "--rows=24".into(),
    ]);
    assert_eq!(command.get_program(), "ssh");
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args[0], "-T");
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "ControlMaster=no",
        "ForwardAgent=no",
        "PermitLocalCommand=no",
        "EscapeChar=none",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=3",
    ] {
        assert!(args.windows(2).any(|pair| pair == ["-o", option]));
    }
    assert_eq!(args[args.len() - 3], "--");
    assert_eq!(args[args.len() - 2], "fixture");
    let remote = args.last().unwrap();
    assert!(remote.contains("'--' 'kitsune' '--session=remote' 'client-bridge'"));
    assert!(remote.ends_with(
        "'--expected-incarnation=owner'\\'' ; echo bad' '--nonce=nonce' '--cols=80' '--rows=24'"
    ));
    for (key, _) in
        std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("KITSUNE_"))
    {
        assert!(command
            .get_envs()
            .any(|(removed, value)| removed == key && value.is_none()));
    }
}

fn synthetic(manager: &mut Manager) -> AttachmentInfo {
    let info = AttachmentInfo {
        attachment_id: "opaque".into(),
        generation: 7,
        phase: AttachmentPhase::Ready,
        status_revision: 1,
        target: "fixture".into(),
        session: "remote".into(),
        expected_incarnation: "owner".into(),
        discovered_incarnation: Some("owner".into()),
        requested_geometry: AttachmentGeometry { cols: 80, rows: 24 },
        observed_geometry: Some(AttachmentGeometry { cols: 80, rows: 24 }),
        modes: AttachmentModes::default(),
        cache_valid: true,
        first_cursor: Some(10),
        last_cursor: Some(11),
        error: None,
    };
    let frames = [
        AttachmentFrame {
            cursor: 10,
            seq: 1,
            cols: 80,
            rows: 24,
            full: true,
            data_base64: STANDARD.encode([b'x'; 1024]),
        },
        AttachmentFrame {
            cursor: 11,
            seq: 2,
            cols: 80,
            rows: 24,
            full: false,
            data_base64: STANDARD.encode([b'y'; 1024]),
        },
    ]
    .into_iter()
    .collect();
    manager.entries.push(Entry {
        shared: Arc::new(Mutex::new(Shared {
            info: info.clone(),
            frames,
            cache_bytes: 2048,
            next_cursor: 12,
            input: VecDeque::new(),
            pending_bytes: 0,
            pending_messages: 0,
            resize: None,
        })),
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
        terminal_at: None,
    });
    info
}

#[test]
fn exact_fencing_atomic_backpressure_and_resync_input_gate() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    let mut wrong = target(&info);
    wrong.generation += 1;
    assert_eq!(
        manager.inspect(&wrong).unwrap_err().code,
        "attachment_not_found"
    );
    let data = STANDARD.encode(vec![1; 64 * 1024]);
    let write = || AttachmentWriteParams {
        attachment_id: info.attachment_id.clone(),
        generation: info.generation,
        data_base64: data.clone(),
    };
    for _ in 0..4 {
        manager.write(write()).unwrap();
    }
    assert_eq!(
        manager.write(write()).unwrap_err().code,
        "attachment_backpressure"
    );
    {
        let mut state = lock(&manager.entries[0].shared);
        assert_eq!(state.pending_bytes, MAX_PENDING_BYTES);
        assert_eq!(state.pending_messages, 4);
        // Pop is not delivery: the worker's partial record still consumes its budget.
        state.input.pop_front();
    }
    assert_eq!(
        manager.write(write()).unwrap_err().code,
        "attachment_backpressure"
    );
    lock(&manager.entries[0].shared).info.phase = AttachmentPhase::Resyncing;
    assert_eq!(
        manager.write(write()).unwrap_err().code,
        "attachment_not_ready"
    );
}

#[test]
fn cache_reads_are_complete_nondestructive_and_stale_cursors_reset() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    let expected_frames: Vec<_> = lock(&manager.entries[0].shared)
        .frames
        .iter()
        .cloned()
        .collect();
    // Serialize actual frame arrays so brackets, commas and DTO field lengths
    // determine the boundary independently of the manager's accounting.
    let first_required =
        u32::try_from(serde_json::to_vec(&expected_frames[..1]).unwrap().len()).unwrap();
    let second_required =
        u32::try_from(serde_json::to_vec(&expected_frames[1..]).unwrap().len()).unwrap();
    let both_required = u32::try_from(serde_json::to_vec(&expected_frames).unwrap().len()).unwrap();
    assert!(first_required > 1024);
    assert!(second_required > 1024);
    let read = |after_cursor, max_bytes| AttachmentReadParams {
        attachment_id: info.attachment_id.clone(),
        generation: info.generation,
        after_cursor,
        max_bytes,
    };
    assert_eq!(
        manager.read(read(None, 1024)).unwrap_err().code,
        "attachment_read_budget"
    );
    for (after_cursor, required) in [
        (None, first_required),
        (Some(1), first_required),
        (Some(10), second_required),
    ] {
        let error = manager.read(read(after_cursor, required - 1)).unwrap_err();
        assert_eq!(error.code, "attachment_read_budget");
        assert_eq!(
            error.message,
            format!("complete next frame requires max_bytes of at least {required}")
        );
    }
    let baseline = manager.read(read(None, first_required)).unwrap();
    assert_eq!(manager.read(read(None, first_required)).unwrap(), baseline);
    match baseline {
        ResponseResult::AttachmentRead {
            frames,
            next_cursor,
            reset_required,
            ..
        } => {
            assert!(!reset_required);
            assert_eq!(frames, expected_frames[..1]);
            assert_eq!(next_cursor, Some(10));
        }
        _ => panic!("read response"),
    }
    let page = manager.read(read(Some(1), first_required)).unwrap();
    assert_eq!(manager.read(read(Some(1), first_required)).unwrap(), page);
    match page {
        ResponseResult::AttachmentRead {
            frames,
            next_cursor,
            reset_required,
            ..
        } => {
            assert!(reset_required);
            assert_eq!(frames, expected_frames[..1]);
            assert!(frames[0].full);
            assert_eq!(next_cursor, Some(10));
        }
        _ => panic!("read response"),
    }
    let successor = manager.read(read(Some(10), second_required)).unwrap();
    assert_eq!(
        manager.read(read(Some(10), second_required)).unwrap(),
        successor
    );
    match successor {
        ResponseResult::AttachmentRead {
            frames,
            next_cursor,
            reset_required,
            ..
        } => {
            assert!(!reset_required);
            assert_eq!(frames, expected_frames[1..]);
            assert_eq!(next_cursor, Some(11));
        }
        _ => panic!("read response"),
    }
    for (budget, count) in [(both_required - 1, 1), (both_required, 2)] {
        let page = manager.read(read(None, budget)).unwrap();
        assert_eq!(manager.read(read(None, budget)).unwrap(), page);
        match page {
            ResponseResult::AttachmentRead {
                frames,
                next_cursor,
                reset_required,
                ..
            } => {
                assert!(!reset_required);
                assert_eq!(frames, expected_frames[..count]);
                assert_eq!(next_cursor, Some(expected_frames[count - 1].cursor));
            }
            _ => panic!("read response"),
        }
    }
    assert_eq!(
        lock(&manager.entries[0].shared)
            .frames
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        expected_frames
    );
}

#[test]
fn zero_length_input_is_message_bounded_and_oversized_input_is_atomic() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    let write = |data_base64| AttachmentWriteParams {
        attachment_id: info.attachment_id.clone(),
        generation: info.generation,
        data_base64,
    };
    assert_eq!(
        manager
            .write(write(STANDARD.encode(vec![0; 64 * 1024 + 1])))
            .unwrap_err()
            .code,
        "attachment_input_limit"
    );
    assert_eq!(
        manager.write(write("not-base64".into())).unwrap_err().code,
        "invalid_base64"
    );
    for _ in 0..MAX_PENDING_MESSAGES {
        manager.write(write(String::new())).unwrap();
    }
    assert_eq!(
        manager.write(write(String::new())).unwrap_err().code,
        "attachment_backpressure"
    );
    let state = lock(&manager.entries[0].shared);
    assert_eq!(state.pending_bytes, 0);
    assert_eq!(state.pending_messages, MAX_PENDING_MESSAGES);
    assert_eq!(state.input.len(), MAX_PENDING_MESSAGES);
}

#[test]
fn terminal_retention_is_bounded_and_expired_metadata_is_removed() {
    let mut manager = manager();
    for _ in 0..40 {
        synthetic(&mut manager);
        let entry = manager.entries.last_mut().unwrap();
        entry.terminal_at = Some(Instant::now());
        lock(&entry.shared).clear_cache();
    }
    manager.poll();
    assert_eq!(manager.entries.len(), MAX_TERMINAL);
    for entry in &mut manager.entries {
        entry.terminal_at = Some(Instant::now() - RETENTION);
    }
    manager.poll();
    assert!(manager.entries.is_empty());
}

#[test]
fn closing_precedes_blocked_cleanup_and_terminal_state_requires_finished_worker_poll() {
    struct CleanupProbe {
        shared: Arc<Mutex<Shared>>,
        started: std::sync::mpsc::SyncSender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl Drop for CleanupProbe {
        fn drop(&mut self) {
            let state = self
                .shared
                .try_lock()
                .expect("closing guard must release the mutex before cleanup");
            assert_eq!(state.info.phase, AttachmentPhase::Closing);
            drop(state);
            self.started.send(()).unwrap();
            self.release
                .recv_timeout(Duration::from_secs(5))
                .expect("release simulated cleanup");
        }
    }
    struct ReleaseOnDrop(std::sync::mpsc::Sender<()>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    for failed in [false, true] {
        let mut manager = manager();
        let info = synthetic(&mut manager);
        let target = target(&info);
        let shared = manager.entries[0].shared.clone();
        let worker_shared = shared.clone();
        let wake = manager.wake.clone();
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        // Release cleanup before Manager joins, even when an assertion unwinds.
        let release = ReleaseOnDrop(release_tx);
        manager.entries[0].worker = Some(std::thread::spawn(move || {
            let _process = CleanupProbe {
                shared: worker_shared.clone(),
                started: started_tx,
                release: release_rx,
            };
            // Match run_inner's declaration order using the actual production guard.
            let _closing = ClosingOnDrop {
                shared: &worker_shared,
                wake: &wake,
            };
            if failed {
                Err(error(
                    "attachment_protocol",
                    "simulated terminal stream failure",
                ))
            } else {
                Ok(())
            }
        }));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(manager.wake.dirty.load(Ordering::Acquire));
        assert!(!manager.entries[0].worker.as_ref().unwrap().is_finished());
        manager.poll();
        let closing = manager.inspect(&target).unwrap();
        assert_eq!(closing.phase, AttachmentPhase::Closing);
        assert!(closing.error.is_none());
        assert!(
            closing.cache_valid,
            "terminal cache release waits for cleanup completion"
        );
        assert_eq!(
            manager
                .entries
                .iter()
                .filter(|entry| entry.worker.is_some())
                .count(),
            1
        );
        assert!(manager.entries[0].terminal_at.is_none());
        assert_eq!(
            manager.open(params("owner")).unwrap_err().code,
            "attachment_already_open"
        );
        assert_eq!(
            manager
                .write(AttachmentWriteParams {
                    attachment_id: target.attachment_id.clone(),
                    generation: target.generation,
                    data_base64: STANDARD.encode(b"not accepted during cleanup"),
                })
                .unwrap_err()
                .code,
            "attachment_not_ready"
        );
        assert_eq!(
            manager
                .resize(AttachmentResizeParams {
                    attachment_id: target.attachment_id.clone(),
                    generation: target.generation,
                    cols: 90,
                    rows: 30,
                })
                .unwrap_err()
                .code,
            "attachment_not_active"
        );
        assert_eq!(lock(&shared).pending_messages, 0);
        drop(release);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.entries[0].worker.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            manager.inspect(&target).unwrap().phase,
            AttachmentPhase::Closing
        );
        manager.poll();
        let terminal = manager.inspect(&target).unwrap();
        assert_eq!(
            terminal.phase,
            if failed {
                AttachmentPhase::Failed
            } else {
                AttachmentPhase::Closed
            }
        );
        assert_eq!(
            terminal.error.map(|error| error.code),
            failed.then(|| "attachment_protocol".to_owned())
        );
        assert!(!terminal.cache_valid);
        assert!(manager.entries[0].worker.is_none());
        assert!(manager.entries[0].terminal_at.is_some());
    }
}

#[test]
fn cleanup_guard_preserves_an_explicit_closing_phase_without_extra_revision_or_wake() {
    let mut manager = manager();
    synthetic(&mut manager);
    let mut state = lock(&manager.entries[0].shared);
    state.info.phase = AttachmentPhase::Closing;
    let revision = state.info.status_revision;
    drop(state);
    drop(ClosingOnDrop {
        shared: &manager.entries[0].shared,
        wake: &manager.wake,
    });
    assert_eq!(
        lock(&manager.entries[0].shared).info.status_revision,
        revision
    );
    assert!(!manager.wake.dirty.load(Ordering::Acquire));
}

#[cfg(unix)]
mod processes {
    use super::*;
    use crate::app::{test_support::app_from_state, AppState};
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        root: std::path::PathBuf,
        created: bool,
    }
    impl Fixture {
        fn new() -> Self {
            // The validation owner must supply a verified disk-backed TMPDIR.
            let parent = std::env::var_os("TMPDIR")
                .expect("supply disk-backed TMPDIR for attachment fixtures");
            let mut fixture = Self {
                root: std::path::PathBuf::from(parent)
                    .join(format!("attachment-{}", uuid::Uuid::new_v4())),
                created: false,
            };
            std::fs::create_dir(&fixture.root).unwrap();
            fixture.created = true;
            let program = fixture.root.join("fake-ssh");
            std::fs::write(&program, FAKE_SSH).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            fixture
        }
        fn install(&self, manager: &mut Manager) {
            manager.set_ssh_program(self.root.join("fake-ssh"));
        }
        fn assert_reaped(&self) {
            for entry in std::fs::read_dir(&self.root).unwrap().flatten() {
                let name = entry.file_name();
                if let Some(pid) = name
                    .to_string_lossy()
                    .strip_prefix("pid-")
                    .and_then(|pid| pid.parse::<i32>().ok())
                {
                    assert_ne!(
                        unsafe { libc::kill(pid, 0) },
                        0,
                        "terminal metadata preceded child cleanup for {pid}"
                    );
                }
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if !self.created {
                return;
            }
            // App/Manager is declared after the fixture, so its Drop has already
            // cancelled/joined every worker, including during assertion unwinding.
            let entries = match std::fs::read_dir(&self.root) {
                Ok(entries) => entries,
                Err(e) => {
                    eprintln!(
                        "cannot inspect owned fixture {} before cleanup: {e}",
                        self.root.display()
                    );
                    if !std::thread::panicking() {
                        panic!("fixture inspection failed");
                    }
                    return;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(pid) = name
                    .to_string_lossy()
                    .strip_prefix("pid-")
                    .and_then(|pid| pid.parse::<i32>().ok())
                {
                    // Signal zero observes only; it never terminates unrelated processes.
                    if unsafe { libc::kill(pid, 0) } == 0 {
                        eprintln!(
                            "owned fixture child {pid} is still live; retaining {}",
                            self.root.display()
                        );
                        if !std::thread::panicking() {
                            panic!("fixture child was not stopped and reaped");
                        }
                        return;
                    }
                }
            }
            if let Err(e) = std::fs::remove_dir_all(&self.root) {
                eprintln!(
                    "attachment fixture cleanup failed at {}: {e}",
                    self.root.display()
                );
                if !std::thread::panicking() {
                    panic!("fixture cleanup failed");
                }
            }
        }
    }
    fn wait(
        manager: &mut Manager,
        target: &AttachmentTarget,
        phase: AttachmentPhase,
    ) -> AttachmentInfo {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            manager.poll();
            let info = manager.inspect(target).unwrap();
            if info.phase == phase {
                return info;
            }
            assert!(Instant::now() < deadline, "wanted {phase:?}, got {info:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn call(app: &mut crate::app::App, method: Method) -> serde_json::Value {
        let request = Request {
            id: "attachment-test".into(),
            method,
        };
        let request = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        app.api_rx = receiver;
        let (respond_to, response) = std::sync::mpsc::channel();
        sender
            .send(crate::api::ApiRequestMessage {
                request,
                respond_to,
                response_write_complete: None,
            })
            .unwrap();
        assert!(
            !app.drain_api_requests(),
            "attachment facts must not request a local UI mutation"
        );
        serde_json::from_str(&response.try_recv().unwrap()).unwrap()
    }

    #[test]
    fn real_app_api_open_inspect_read_write_successor_resize_close_without_workspace() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_new());
        fixture.install(&mut app.attachments);
        let opened = call(&mut app, Method::AttachmentOpen(params("owner")));
        let info: AttachmentInfo =
            serde_json::from_value(opened["result"]["attachment"].clone()).unwrap();
        assert_eq!(info.phase, AttachmentPhase::Opening);
        let target = target(&info);
        wait(&mut app.attachments, &target, AttachmentPhase::Ready);
        let inspected = call(&mut app, Method::AttachmentInspect(target.clone()));
        assert_eq!(inspected["result"]["attachment"]["phase"], "ready");
        let read = |after_cursor| {
            Method::AttachmentRead(AttachmentReadParams {
                attachment_id: target.attachment_id.clone(),
                generation: target.generation,
                after_cursor,
                max_bytes: 4 * 1024 * 1024,
            })
        };
        let baseline = call(&mut app, read(None));
        assert_eq!(baseline["result"]["frames"][0]["full"], true);
        let cursor = baseline["result"]["next_cursor"].as_u64().unwrap();
        let written = call(
            &mut app,
            Method::AttachmentWrite(AttachmentWriteParams {
                attachment_id: target.attachment_id.clone(),
                generation: target.generation,
                data_base64: STANDARD.encode(b"input"),
            }),
        );
        assert_eq!(written["result"]["accepted_bytes"], 5);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let page = call(&mut app, read(Some(cursor)));
            if page["result"]["frames"]
                .as_array()
                .is_some_and(|frames| !frames.is_empty())
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        call(
            &mut app,
            Method::AttachmentResize(AttachmentResizeParams {
                attachment_id: target.attachment_id.clone(),
                generation: target.generation,
                cols: 90,
                rows: 30,
            }),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let info = call(&mut app, Method::AttachmentInspect(target.clone()));
            if info["result"]["attachment"]["observed_geometry"]["cols"] == 90 {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let list = call(&mut app, Method::AttachmentList(EmptyParams {}));
        assert_eq!(list["result"]["attachments"].as_array().unwrap().len(), 1);
        let closing = call(&mut app, Method::AttachmentClose(target.clone()));
        assert_eq!(closing["result"]["attachment"]["phase"], "closing");
        let closed = wait(&mut app.attachments, &target, AttachmentPhase::Closed);
        assert!(!closed.cache_valid);
        assert_eq!(closed.last_cursor, None);
        assert!(app.attachments.entries[0].worker.is_none());
        fixture.assert_reaped();
        assert!(app.state.workspaces.is_empty());
    }

    #[test]
    fn checked_discovery_rejection_and_malformed_stream_fail_closed() {
        let fixture = Fixture::new();
        for mode in [
            "stale",
            "badcap",
            "duplicate",
            "eof",
            "stderr",
            "nonce",
            "sequence",
            "geometry",
            "sideeffect",
            "malformed",
        ] {
            let mut manager = manager();
            fixture.install(&mut manager);
            let mut request = params("owner");
            request.target = mode.into();
            let opened = manager.open(request).unwrap();
            let failed = wait(&mut manager, &target(&opened), AttachmentPhase::Failed);
            assert!(failed.error.is_some());
            assert!(!failed.cache_valid);
            assert!(manager.entries[0].worker.is_none());
            fixture.assert_reaped();
            if mode == "stale" || mode == "badcap" {
                assert!(
                    !fixture.root.join(format!("relay-{mode}")).exists(),
                    "rejected discovery started a relay"
                );
            }
        }
    }

    #[test]
    fn bounded_workers_dedup_and_cancel_blocked_discovery_and_drop() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let mut targets = Vec::new();
        for index in 0..4 {
            let mut request = params(&format!("owner-{index}"));
            request.target = "blocked".into();
            let opened = manager.open(request.clone()).unwrap();
            targets.push(target(&opened));
            assert_eq!(
                manager.open(request).unwrap_err().code,
                "attachment_already_open"
            );
        }
        assert_eq!(
            manager.open(params("fifth")).unwrap_err().code,
            "attachment_limit"
        );
        let start = Instant::now();
        for target in &targets {
            assert_eq!(
                manager.close(target).unwrap().phase,
                AttachmentPhase::Closing
            );
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        for target in &targets {
            wait(&mut manager, target, AttachmentPhase::Closed);
        }
        let mut request = params("drop-owner");
        request.target = "blocked".into();
        manager.open(request).unwrap();
        let start = Instant::now();
        drop(manager);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn overflow_requests_one_same_geometry_resize_and_recovers_full_chain() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let mut request = params("owner");
        request.target = "resync".into();
        let opened = manager.open(request).unwrap();
        let target = target(&opened);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            manager.poll();
            let info = manager.inspect(&target).unwrap();
            if info.phase == AttachmentPhase::Ready
                && info.first_cursor.is_some_and(|cursor| cursor > 1)
            {
                break;
            }
            assert!(Instant::now() < deadline, "{info:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        let state = lock(&manager.entries[0].shared);
        assert!(state.frames.front().unwrap().full);
        assert_eq!(state.frames.len(), 1);
        drop(state);
        assert_eq!(
            std::fs::read_to_string(fixture.root.join("resizes")).unwrap(),
            "80x24\n"
        );
        manager.close(&target).unwrap();
        wait(&mut manager, &target, AttachmentPhase::Closed);
    }

    #[test]
    fn repeated_overflow_fails_instead_of_looping_repaints() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let mut request = params("owner");
        request.target = "resync-loop".into();
        let opened = manager.open(request).unwrap();
        let failed = wait(&mut manager, &target(&opened), AttachmentPhase::Failed);
        assert_eq!(failed.error.unwrap().code, "attachment_resync_limit");
        assert_eq!(
            std::fs::read_to_string(fixture.root.join("resizes")).unwrap(),
            "80x24\n"
        );
        fixture.assert_reaped();
    }

    #[test]
    fn buffered_old_diffs_recover_at_latest_desired_size_without_clearing_newer_resize() {
        for newer_resize in [false, true] {
            let fixture = Fixture::new();
            let mut manager = manager();
            fixture.install(&mut manager);
            let mut request = params("owner");
            request.target = "resize-race".into();
            let opened = manager.open(request).unwrap();
            let target = target(&opened);
            wait(&mut manager, &target, AttachmentPhase::Ready);
            manager
                .resize(AttachmentResizeParams {
                    attachment_id: target.attachment_id.clone(),
                    generation: target.generation,
                    cols: 90,
                    rows: 30,
                })
                .unwrap();

            // The bridge received 90x30, emitted buffered 80x24 diffs through cache
            // overflow, then received recovery. Neither full frame has arrived yet.
            let deadline = Instant::now() + Duration::from_secs(5);
            while !fixture.root.join("recovery-received").exists() {
                assert!(
                    Instant::now() < deadline,
                    "{:?}",
                    manager.inspect(&target).unwrap()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                std::fs::read_to_string(fixture.root.join("resizes")).unwrap(),
                "90x30\n90x30\n"
            );
            let desired = if newer_resize {
                AttachmentGeometry {
                    cols: 100,
                    rows: 40,
                }
            } else {
                AttachmentGeometry { cols: 90, rows: 30 }
            };
            if newer_resize {
                manager
                    .resize(AttachmentResizeParams {
                        attachment_id: target.attachment_id.clone(),
                        generation: target.generation,
                        cols: desired.cols,
                        rows: desired.rows,
                    })
                    .unwrap();
            }
            std::fs::write(fixture.root.join("release-full"), b"").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                manager.poll();
                let info = manager.inspect(&target).unwrap();
                if info.phase == AttachmentPhase::Ready
                    && info.observed_geometry == Some(desired)
                    && fixture.root.join("delayed-full-sent").exists()
                {
                    break;
                }
                assert!(Instant::now() < deadline, "{info:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
            manager.close(&target).unwrap();
            wait(&mut manager, &target, AttachmentPhase::Closed);
            let commands = std::fs::read_to_string(fixture.root.join("resizes")).unwrap();
            assert_eq!(
                commands,
                if newer_resize {
                    "90x30\n90x30\n100x40\n"
                } else {
                    "90x30\n90x30\n"
                }
            );
            fixture.assert_reaped();
        }
    }

    #[test]
    fn app_manager_captures_parent_identity_once_and_polling_reaps_without_api_join() {
        let fixture = Fixture::new();
        let mut state = AppState::test_new();
        state.runtime_incarnation = "original-parent".into();
        let mut app = app_from_state(state);
        fixture.install(&mut app.attachments);
        app.state.runtime_incarnation = "changed-pure-state".into();
        let rejection = call(&mut app, Method::AttachmentOpen(params("original-parent")));
        assert_eq!(rejection["error"]["code"], "attachment_self_owner");
        assert!(app.attachments.entries.is_empty());
        let opened = app.attachments.open(params("owner")).unwrap();
        let target = target(&opened);
        wait(&mut app.attachments, &target, AttachmentPhase::Ready);
        app.attachments.close(&target).unwrap();
        assert!(app
            .next_headless_loop_deadline_with_git_refresh(Instant::now(), false, false)
            .is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.expire_due_metadata(Instant::now());
            if app.attachments.inspect(&target).unwrap().phase == AttachmentPhase::Closed {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn app_drop_stops_active_bridge_before_fixture_teardown() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_new());
        fixture.install(&mut app.attachments);
        let opened = app.attachments.open(params("owner")).unwrap();
        wait(
            &mut app.attachments,
            &target(&opened),
            AttachmentPhase::Ready,
        );
        drop(app);
        // Fixture Drop checks every spawned PID is gone before removing its files.
    }

    #[test]
    fn cancellation_is_fair_during_continuous_output_and_blackholed_stdin() {
        let fixture = Fixture::new();
        for mode in ["flood", "blackhole", "receipt"] {
            let mut manager = manager();
            fixture.install(&mut manager);
            let mut request = params("owner");
            request.target = mode.into();
            let opened = manager.open(request).unwrap();
            let target = target(&opened);
            if mode != "receipt" {
                wait(&mut manager, &target, AttachmentPhase::Ready);
                if mode == "blackhole" {
                    for _ in 0..4 {
                        manager
                            .write(AttachmentWriteParams {
                                attachment_id: target.attachment_id.clone(),
                                generation: target.generation,
                                data_base64: STANDARD.encode(vec![1; 64 * 1024]),
                            })
                            .unwrap();
                    }
                }
            } else {
                // Ensure cancellation also covers waiting for the first receipt.
                let deadline = Instant::now() + Duration::from_secs(5);
                while manager
                    .inspect(&target)
                    .unwrap()
                    .discovered_incarnation
                    .is_none()
                {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            manager.close(&target).unwrap();
            wait(&mut manager, &target, AttachmentPhase::Closed);
        }
    }

    const FAKE_SSH: &str = r#"#!/usr/bin/env python3
import base64, json, os, shlex, sys, time
root = os.path.dirname(__file__)
open(os.path.join(root, 'pid-' + str(os.getpid())), 'w').close()
args = shlex.split(sys.argv[-1])
mode = sys.argv[-2]
if any(k.startswith('KITSUNE_') for k in os.environ):
    raise SystemExit('unsanitized local environment')
def emit(kind, **fields):
    print(json.dumps(dict(version=1, type=kind, **fields)), flush=True)
if 'client-bridge' not in args:
    if mode == 'blocked':
        time.sleep(60)
    runtime = dict(runtime_control=dict(version=1), embedded_attachment=dict(version=1), attachment_stream=dict(version=1), incarnation='replacement' if mode == 'stale' else 'owner', session='remote', version='different-build', protocol=9999, focused_workspace_id=None, workspaces=[])
    if mode == 'badcap':
        runtime['attachment_stream']['version'] = 99
    print(json.dumps(dict(id='cli:api:describe', result=dict(type='runtime_description', runtime=runtime))), flush=True)
    raise SystemExit(0)
def value(prefix):
    return next(a[len(prefix):] for a in args if a.startswith(prefix))
open(os.path.join(root, 'relay-' + mode), 'w').close()
nonce = value('--nonce=')
if mode == 'receipt':
    time.sleep(60)
if mode == 'nonce':
    nonce = 'wrong-nonce'
emit('ready', nonce=nonce, owner=value('--expected-incarnation='), session='remote', encoding='terminal-ansi')
if mode == 'duplicate':
    emit('ready', nonce=nonce, owner='owner', session='remote', encoding='terminal-ansi')
if mode == 'eof':
    raise SystemExit(0)
if mode == 'stderr':
    sys.stderr.write('x' * 70000)
    sys.stderr.flush()
cols, rows, seq = int(value('--cols=')), int(value('--rows=')), 1
def frame(full):
    global seq
    emit('frame', seq=seq, cols=cols, rows=rows, full=full, data_base64=base64.b64encode(b'\x1b[2Jfixture').decode())
    seq += 1
frame(True)
resize_race_initial = None
if mode == 'blackhole':
    time.sleep(60)
if mode == 'flood':
    while True:
        emit('mode', mouse_capture=False, kitty_report_all=False, prefix_input_source=False)
if mode == 'sequence':
    seq = 1
    frame(False)
if mode == 'geometry':
    cols = 0
    frame(True)
if mode == 'sideeffect':
    emit('clipboard', text='must never execute')
if mode == 'malformed':
    print('{not-json}', flush=True)
if mode in ('resync', 'resync-loop'):
    for _ in range(260):
        frame(False)
for line in sys.stdin:
    message = json.loads(line)
    if message['type'] == 'ping':
        emit('pong')
    elif message['type'] == 'input':
        frame(False)
    elif message['type'] == 'resize':
        requested_cols, requested_rows = message['cols'], message['rows']
        with open(os.path.join(root, 'resizes'), 'a') as record:
            record.write(str(requested_cols) + 'x' + str(requested_rows) + '\n')
        if mode == 'resize-race' and resize_race_initial is None:
            resize_race_initial = (requested_cols, requested_rows)
            for _ in range(260):
                frame(False)
            continue
        if mode == 'resize-race' and not os.path.exists(os.path.join(root, 'delayed-full-sent')):
            open(os.path.join(root, 'recovery-received'), 'w').close()
            while not os.path.exists(os.path.join(root, 'release-full')):
                time.sleep(0.005)
            cols, rows = resize_race_initial
            frame(True)
            cols, rows = requested_cols, requested_rows
            frame(True)
            open(os.path.join(root, 'delayed-full-sent'), 'w').close()
            continue
        cols, rows = requested_cols, requested_rows
        frame(True)
        if mode == 'resync-loop':
            for _ in range(260):
                frame(False)
    elif message['type'] == 'detach':
        emit('closed', reason='detached')
        break
"#;
}
