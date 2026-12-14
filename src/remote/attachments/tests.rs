use super::*;

fn manager() -> Manager {
    Manager::new("parent".into(), Arc::new(Notify::new()))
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
    assert!(remote.contains("'--' '/bin/sh' '-c' "));
    assert!(remote.contains("'kitsune-resolver' '--session=remote' 'client-bridge'"));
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
        binary: "kitsune".into(),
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
    claim(
        &manager.claims,
        &info.expected_incarnation,
        &info.attachment_id,
    )
    .unwrap();
    manager.entries.push(Entry {
        endpoint: Endpoint::new("fixture".into(), "remote".into(), "kitsune".into()).unwrap(),
        shared: Arc::new(Mutex::new(Shared {
            wake: manager.wake.clone(),
            frame_pending: false,
            info: info.clone(),
            frames,
            cache_bytes: 2048,
            next_cursor: 12,
            input: VecDeque::new(),
            input_epoch: 0,
            release: false,
            input_gate_closed: false,
            accepted_input: false,
            fence_supported: false,
            fence: None,
            pending_bytes: 0,
            pending_messages: 0,
            resize: None,
            runtime: None,
            inventory_revision: 0,
            inventory_at: None,
            control_completed: None,
            inventory_error: None,
            refreshing: false,
            refresh_requested: false,
            pending_focus: None,
            focus: VecDeque::new(),
        })),
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
        control: None,
        terminal_at: None,
    });
    info
}

impl Manager {
    pub(crate) fn test_insert_attachment(&mut self) -> AttachmentTarget {
        let info = synthetic(self);
        self.wake.metadata_changed();
        target(&info)
    }

    pub(crate) fn test_publish_frame(&self, target: &AttachmentTarget) {
        let mut state = lock(
            &self
                .entry(&target.attachment_id, target.generation)
                .unwrap()
                .shared,
        );
        state.phase(AttachmentPhase::Ready);
        state.revision();
        state.frame_changed();
    }
}

#[test]
fn changes_coalesce_frames_without_same_phase_metadata() {
    let mut manager = manager();
    let target = manager.test_insert_attachment();
    assert!(manager.take_changes().metadata_changed);
    let revision = manager.inspect(&target).unwrap().status_revision;
    lock(&manager.entries[0].shared).phase(AttachmentPhase::Ready);
    assert_eq!(manager.inspect(&target).unwrap().status_revision, revision);
    for _ in 0..1000 {
        manager.test_publish_frame(&target);
    }
    let changes = manager.take_changes();
    assert!(!changes.metadata_changed);
    assert_eq!(changes.pending_frames, vec![target]);
    assert!(manager.take_changes().pending_frames.is_empty());
    assert!(!manager.take_changes().metadata_changed);
}

#[test]
fn consume_before_snapshot_does_not_ack_later_metadata_or_frames() {
    let mut manager = manager();
    let target = manager.test_insert_attachment();
    assert!(manager.take_changes().metadata_changed);
    // Producer commits between consumption and snapshot/preparation.
    manager.test_publish_frame(&target);
    lock(&manager.entries[0].shared).phase(AttachmentPhase::Resyncing);
    manager.inspect(&target).unwrap();
    let changes = manager.take_changes();
    assert!(changes.metadata_changed);
    assert_eq!(changes.pending_frames, vec![target]);
    assert!(!manager.take_changes().metadata_changed);
}

#[test]
fn take_changes_racing_locked_commit_keeps_metadata_for_next_turn() {
    let mut manager = manager();
    let target = manager.test_insert_attachment();
    manager.take_changes();
    let shared = manager.entries[0].shared.clone();
    let mut state = lock(&shared);
    manager.wake.metadata_changed();
    // Holding the entry lock lets consumption swap metadata before it can see
    // the producer's new frame. The new metadata must remain latched afterward.
    std::thread::scope(|scope| {
        let consumer = scope.spawn(|| manager.take_changes());
        let deadline = Instant::now() + Duration::from_secs(5);
        while manager.wake.metadata_pending.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        state.phase(AttachmentPhase::Resyncing);
        state.frame_changed();
        drop(state);
        let first = consumer.join().unwrap();
        let second = manager.take_changes();
        assert!(first.metadata_changed);
        assert!(second.metadata_changed);
        assert_eq!(first.pending_frames, vec![target]);
    });
}

#[test]
fn joined_terminal_outcome_and_cancelled_focus_publish_metadata_without_worker_wake() {
    for failed in [false, true] {
        let mut manager = manager();
        let target = manager.test_insert_attachment();
        let operation = AttachmentOperationRef {
            target: target.clone(),
            operation_id: "cancelled".into(),
        };
        {
            let mut state = lock(&manager.entries[0].shared);
            state.info.phase = AttachmentPhase::Closing;
            state.pending_focus = Some(operation.operation_id.clone());
            state.focus.push_back(FocusJob {
                operation: operation.clone(),
                expected_incarnation: "owner".into(),
                focus: RuntimeFocusTarget::Workspace {
                    workspace_id: "w1".into(),
                },
                legacy: true,
                state: AttachmentFocusState::Running,
                error: None,
            });
        }
        // No ClosingOnDrop and no Wake: only the production poll can publish.
        manager.entries[0].worker = Some(std::thread::spawn(move || {
            if failed {
                Err(error("fixture_failure", "failed"))
            } else {
                Ok(())
            }
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.entries[0].worker.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        manager.take_changes();
        manager.poll();
        assert!(manager.take_changes().metadata_changed);
        assert_eq!(
            manager.inspect(&target).unwrap().phase,
            if failed {
                AttachmentPhase::Failed
            } else {
                AttachmentPhase::Closed
            }
        );
        let status = manager.focus_status(&operation).unwrap();
        assert_eq!(status.state, AttachmentFocusState::Failed);
        assert_eq!(status.error.unwrap().code, "attachment_closed");
        assert!(!manager.take_changes().metadata_changed);
    }
}

#[test]
fn release_discards_only_unsent_old_epoch_and_keeps_partial_budget_and_framing() {
    let mut manager = manager();
    synthetic(&mut manager);
    let mut state = lock(&manager.entries[0].shared);
    state.input_epoch = 2;
    state.release = true;
    state.pending_bytes = 5;
    state.pending_messages = 1;
    let mut unsent = Some((vec![1, 2, 3], 0, Some((5, 1))));
    worker::discard_unsent(&mut unsent, &mut state);
    assert!(unsent.is_none());
    assert_eq!((state.pending_bytes, state.pending_messages), (0, 0));
    state.pending_bytes = 5;
    state.pending_messages = 1;
    let mut partial = Some((vec![1, 2, 3], 1, Some((5, 1))));
    worker::discard_unsent(&mut partial, &mut state);
    assert_eq!(partial.as_ref().unwrap().1, 1);
    assert_eq!((state.pending_bytes, state.pending_messages), (5, 1));
    assert!(state.release);
}

#[test]
fn focus_history_retains_only_32_terminal_statuses_and_latest_pending() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    {
        let mut state = lock(&manager.entries[0].shared);
        state.runtime = Some(
            serde_json::from_value(serde_json::json!({
                "runtime_control":{"version":1}, "incarnation":"owner", "session":"remote",
                "version":"fixture", "protocol":1, "focused_workspace_id":null,
                "workspaces":[{"workspace_id":"w1", "label":"one"}]
            }))
            .unwrap(),
        );
        state.inventory_at = Some(Instant::now());
    }
    let mut operations = Vec::new();
    for _ in 0..40 {
        operations.push(
            manager
                .focus(AttachmentFocusParams {
                    target: target(&info),
                    expected_incarnation: "owner".into(),
                    workspace_id: "w1".into(),
                })
                .unwrap(),
        );
        let changes = manager.take_changes();
        assert!(changes.metadata_changed);
        assert!(changes.pending_frames.is_empty());
    }
    let state = lock(&manager.entries[0].shared);
    assert_eq!(state.focus.len(), 33);
    assert_eq!(
        state
            .focus
            .iter()
            .filter(|s| s.state == AttachmentFocusState::Superseded)
            .count(),
        32
    );
    drop(state);
    assert_eq!(
        manager.focus_status(&operations[0]).unwrap_err().code,
        "attachment_operation_not_found"
    );
    assert_eq!(
        manager
            .focus_status(operations.last().unwrap())
            .unwrap()
            .state,
        AttachmentFocusState::Queued
    );
}

#[test]
fn resource_focus_shares_queue_fence_freshness_and_legacy_status_adapter() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    let focus = RuntimeFocusTarget::Pane {
        workspace_id: "w1".into(),
        tab_id: "w1:t1".into(),
        pane_id: "w1:p1".into(),
        terminal_id: "terminal".into(),
        expected_runtime_generation: "generation".into(),
    };
    {
        let mut state = lock(&manager.entries[0].shared);
        state.runtime = Some(serde_json::from_value(serde_json::json!({
            "runtime_control":{"version":1}, "runtime_navigation":{"version":1},
            "incarnation":"owner", "session":"remote", "version":"fixture", "protocol":1,
            "focused_workspace_id":null, "workspaces":[{"workspace_id":"w1", "label":"one", "tabs":[{
                "tab_id":"w1:t1", "label":"tab", "panes":[{"pane_id":"w1:p1", "label":"pane", "terminal_id":"terminal", "runtime_generation":"generation"}]
            }]}]
        })).unwrap());
        state.inventory_at = Some(Instant::now());
        state.fence_supported = true;
    }
    let params = AttachmentFocusTargetParams {
        target: target(&info),
        expected_incarnation: "owner".into(),
        focus: focus.clone(),
    };
    let legacy = manager
        .focus(AttachmentFocusParams {
            target: target(&info),
            expected_incarnation: "owner".into(),
            workspace_id: "w1".into(),
        })
        .unwrap();
    let fence = lock(&manager.entries[0].shared)
        .fence
        .as_ref()
        .unwrap()
        .id
        .clone();
    let operation = manager.focus_target(params.clone()).unwrap();
    assert_eq!(
        manager.focus_status(&legacy).unwrap().state,
        AttachmentFocusState::Superseded
    );
    assert_eq!(
        manager.focus_target_status(&operation).unwrap().focus,
        focus
    );
    assert_eq!(
        manager.focus_target_status(&operation).unwrap().state,
        AttachmentFocusState::Queued
    );
    assert!(manager.focus_status(&operation).is_err());
    {
        let mut state = lock(&manager.entries[0].shared);
        assert_eq!(state.fence.as_ref().unwrap().id, fence);
        assert!(state.input_gate_closed);
        assert_eq!(state.focus.len(), 2);
        state.inventory_at = Some(Instant::now() - STALE_AFTER);
    }
    assert!(manager.focus_target(params.clone()).is_err());
    {
        let mut state = lock(&manager.entries[0].shared);
        state.inventory_at = Some(Instant::now());
        state.runtime.as_mut().unwrap().workspaces[0].tabs[0].panes[0].runtime_generation = None;
    }
    assert!(manager.focus_target(params.clone()).is_err());
    {
        let mut state = lock(&manager.entries[0].shared);
        state
            .runtime
            .as_mut()
            .unwrap()
            .runtime_navigation
            .as_mut()
            .unwrap()
            .version = 99;
    }
    assert!(manager
        .focus_target(AttachmentFocusTargetParams {
            focus: RuntimeFocusTarget::Workspace {
                workspace_id: "w1".into()
            },
            ..params
        })
        .is_err());
    assert_eq!(lock(&manager.entries[0].shared).focus.len(), 2);
}

#[test]
fn old_attachment_info_defaults_binary_and_control_requires_an_injected_transport() {
    let mut manager = manager();
    let info = synthetic(&mut manager);
    let mut encoded = serde_json::to_value(&info).unwrap();
    encoded.as_object_mut().unwrap().remove("binary");
    let decoded: AttachmentInfo = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded.binary, "kitsune");
    assert_eq!(
        manager
            .connect(AttachmentConnectParams {
                target: "must-not-reach-ssh".into(),
                session: "remote".into(),
                binary: "kitsune".into(),
                cols: 80,
                rows: 24,
            })
            .unwrap_err()
            .code,
        "attachment_test_transport"
    );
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
    assert!(manager.take_changes().metadata_changed);
    for entry in &mut manager.entries {
        entry.terminal_at = Some(Instant::now() - RETENTION);
    }
    manager.poll();
    assert!(manager.entries.is_empty());
    assert!(manager.take_changes().metadata_changed);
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
        assert!(manager.take_changes().metadata_changed);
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
        assert!(manager.take_changes().metadata_changed);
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
    assert!(!manager.take_changes().metadata_changed);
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
            assert!(
                std::env::var_os("TMPDIR").is_some(),
                "supply disk-backed TMPDIR for attachment fixtures"
            );
            let id = uuid::Uuid::new_v4().simple().to_string();
            let mut fixture = Self {
                root: std::env::temp_dir().join(format!("a{}", &id[..8])),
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
    fn all_new_neutral_api_operations_work_without_workspace_and_reject_stale_binding() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_new());
        fixture.install(&mut app.attachments);
        let response = call(
            &mut app,
            Method::AttachmentConnect(connect_params("focus-block")),
        );
        let info: AttachmentInfo =
            serde_json::from_value(response["result"]["attachment"].clone()).unwrap();
        assert_eq!(info.phase, AttachmentPhase::Opening);
        let target = target(&info);
        wait(&mut app.attachments, &target, AttachmentPhase::Ready);
        let inventory = call(&mut app, Method::AttachmentInventory(target.clone()));
        assert_eq!(
            inventory["result"]["inventory"]["runtime"]["incarnation"],
            "owner"
        );
        assert!(call(&mut app, Method::AttachmentRefresh(target.clone()))
            .get("result")
            .is_some());
        let response = call(
            &mut app,
            Method::AttachmentFocus(AttachmentFocusParams {
                target: target.clone(),
                expected_incarnation: "owner".into(),
                workspace_id: "w1".into(),
            }),
        );
        let operation: AttachmentOperationRef =
            serde_json::from_value(response["result"]["operation"].clone()).unwrap();
        assert!(
            call(&mut app, Method::AttachmentFocusStatus(operation.clone()))
                .get("result")
                .is_some()
        );
        until(&mut app.attachments, |_| {
            fixture.root.join("focus-running").exists()
        });
        assert_eq!(
            call(
                &mut app,
                Method::AttachmentPaste(AttachmentPasteParams {
                    target: target.clone(),
                    text: "not accepted during focus".into(),
                })
            )["error"]["code"],
            "attachment_input_fenced"
        );
        std::fs::write(fixture.root.join("focus-release"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.attachments.poll();
            let status = call(&mut app, Method::AttachmentFocusStatus(operation.clone()));
            let state = &status["result"]["status"]["state"];
            assert_ne!(state, "failed", "{status}");
            if state == "succeeded" {
                break;
            }
            assert!(Instant::now() < deadline, "{status}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            call(
                &mut app,
                Method::AttachmentPaste(AttachmentPasteParams {
                    target: target.clone(),
                    text: "ctrl+/".into(),
                })
            )["result"]["accepted_bytes"],
            6
        );
        assert_eq!(
            call(&mut app, Method::AttachmentReleaseInput(target.clone()))["result"]
                ["accepted_bytes"],
            0
        );
        let mut stale = target.clone();
        stale.generation += 1;
        for method in [
            Method::AttachmentInventory(stale.clone()),
            Method::AttachmentRefresh(stale.clone()),
            Method::AttachmentFocus(AttachmentFocusParams {
                target: stale.clone(),
                expected_incarnation: "owner".into(),
                workspace_id: "w1".into(),
            }),
            Method::AttachmentFocusStatus(AttachmentOperationRef {
                target: stale.clone(),
                operation_id: operation.operation_id,
            }),
            Method::AttachmentPaste(AttachmentPasteParams {
                target: stale.clone(),
                text: "x".into(),
            }),
            Method::AttachmentReleaseInput(stale),
        ] {
            assert_eq!(
                call(&mut app, method)["error"]["code"],
                "attachment_not_found"
            );
        }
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
            manager
                .entries
                .iter()
                .filter(|entry| entry.control.is_some())
                .count(),
            MAX_ACTIVE
        );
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
    fn producer_count_keyframes_keep_attachment_ready_with_and_without_api_reader() {
        for active_reader in [false, true] {
            producer_keyframes_keep_attachment_ready(active_reader, false);
        }
    }

    #[test]
    fn producer_byte_keyframes_keep_attachment_ready_with_and_without_api_reader() {
        for active_reader in [false, true] {
            producer_keyframes_keep_attachment_ready(active_reader, true);
        }
    }

    fn producer_keyframes_keep_attachment_ready(active_reader: bool, byte_dominated: bool) {
        use crate::ghostty::{RenderState, RowCells, RowIterator, Terminal};
        use crate::protocol::render_ansi::BlitEncoder;
        use crate::protocol::{CellData, FrameData, RenderEncoding, ServerMessage};
        use crate::remote::attachment_protocol::{self as protocol, OutputMessage, OutputRecord};
        use crate::server::render_stream::{
            ClientRenderState, TERMINAL_REPLAY_MAX_BYTES, TERMINAL_REPLAY_MAX_FRAMES,
        };

        // Declare the fixture first: Manager Drop cancels/joins both workers and
        // reaps the peer before Fixture Drop checks PIDs and removes the mailbox.
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let mut request = params("owner");
        request.target = "producer".into();
        request.cols = 12;
        request.rows = 3;
        let opened = manager.open(request).unwrap();
        let target = target(&opened);
        let mut producer = ClientRenderState::new(RenderEncoding::TerminalAnsi);
        let mut frame = FrameData {
            width: 12,
            height: 3,
            cells: vec![
                CellData {
                    symbol: " ".into(),
                    fg: 0,
                    bg: 0,
                    modifier: 0,
                    skip: false,
                    hyperlink: None,
                };
                36
            ],
            cursor: None,
            hyperlinks: Vec::new(),
            // Bounded valid ANSI padding, not a fabricated full flag. Five of
            // these final payloads fit the producer byte budget, six do not.
            graphics: if byte_dominated {
                b"\x1b[0m".repeat(192 * 1024)
            } else {
                Vec::new()
            },
        };
        let total = if byte_dominated { 11 } else { 1025 };
        let mut full_count = 0;
        let mut baseline = 0;
        let mut chain_bytes = 0;
        let mut reader_cursor = None;
        let read = |after_cursor| AttachmentReadParams {
            attachment_id: target.attachment_id.clone(),
            generation: target.generation,
            after_cursor,
            max_bytes: 4 * 1024 * 1024,
        };

        for tick in 0..total {
            frame.cells[0].symbol = (tick % 10).to_string();
            let prepared = producer.prepare_frame(frame.clone()).unwrap();
            let ServerMessage::Terminal(sent) = prepared.message() else {
                panic!("expected producer TerminalFrame");
            };
            let sent = sent.clone();
            assert_eq!(sent.seq, tick as u64 + 1);
            assert!(sent.bytes.starts_with(b"\x1b["));
            if sent.full {
                if tick > 0 {
                    if byte_dominated {
                        assert!(sent.seq - baseline < TERMINAL_REPLAY_MAX_FRAMES as u64);
                        assert!(chain_bytes + sent.bytes.len() > TERMINAL_REPLAY_MAX_BYTES);
                    } else {
                        assert_eq!(sent.seq - baseline, TERMINAL_REPLAY_MAX_FRAMES as u64);
                    }
                }
                baseline = sent.seq;
                chain_bytes = 0;
                full_count += 1;
            }
            chain_bytes += sent.bytes.len();
            assert!(chain_bytes <= TERMINAL_REPLAY_MAX_BYTES);
            let record = protocol::encode_output(&OutputRecord {
                version: protocol::VERSION,
                message: OutputMessage::Frame {
                    seq: sent.seq,
                    cols: sent.width,
                    rows: sent.height,
                    full: sent.full,
                    data_base64: STANDARD.encode(&sent.bytes),
                },
            })
            .unwrap();
            // Atomic, single-record mailbox bounds disk use even for byte-heavy
            // frames. The peer forwards these exact bytes, never frame(full).
            std::fs::write(fixture.root.join("next-record.tmp"), record).unwrap();
            std::fs::rename(
                fixture.root.join("next-record.tmp"),
                fixture.root.join("next-record"),
            )
            .unwrap();
            producer.commit_sent_frame(prepared);

            // No successor is available to mask a transient Resyncing phase or
            // recover a dropped frame. Check the gate while waiting as well.
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                manager.poll();
                let state = lock(&manager.entries[0].shared);
                assert!(!state.input_gate_closed);
                assert!(state.resize.is_none());
                assert!(
                    state.info.phase == AttachmentPhase::Ready
                        || (tick == 0
                            && matches!(
                                state.info.phase,
                                AttachmentPhase::Opening | AttachmentPhase::AwaitingFrame
                            )),
                    "{:?}",
                    state.info
                );
                assert!(state.frames.len() <= 256);
                assert!(state.cache_bytes <= 8 * 1024 * 1024);
                if state
                    .frames
                    .back()
                    .is_some_and(|cached| cached.seq == sent.seq)
                {
                    assert_eq!(state.info.phase, AttachmentPhase::Ready);
                    assert!(state.info.cache_valid);
                    assert_eq!(state.frames.front().unwrap().seq, baseline);
                    assert!(state.frames.front().unwrap().full);
                    assert_eq!(state.frames.len() as u64, sent.seq - baseline + 1);
                    assert_eq!(state.cache_bytes, chain_bytes);
                    for (offset, cached) in state.frames.iter().enumerate() {
                        assert_eq!(cached.seq, baseline + offset as u64);
                        assert_eq!(cached.cursor, cached.seq);
                        assert_eq!(cached.full, offset == 0);
                        assert_eq!((cached.cols, cached.rows), (12, 3));
                    }
                    assert_eq!(
                        STANDARD
                            .decode(&state.frames.back().unwrap().data_base64)
                            .unwrap(),
                        sent.bytes
                    );
                    break;
                }
                assert!(Instant::now() < deadline, "{:?}", state.info);
                drop(state);
                std::thread::sleep(Duration::from_millis(1));
            }
            // Periodic inventory refresh may legitimately publish metadata over
            // this long run. The short same-geometry test isolates that contract.
            let changes = manager.take_changes();
            assert_eq!(changes.pending_frames, vec![target.clone()]);
            if active_reader {
                let page = manager.read(read(reader_cursor)).unwrap();
                let ResponseResult::AttachmentRead {
                    frames,
                    next_cursor,
                    reset_required,
                    ..
                } = page
                else {
                    panic!("expected attachment read");
                };
                assert_eq!(reset_required, tick > 0 && sent.full);
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].seq, sent.seq);
                assert_eq!(next_cursor, Some(sent.seq));
                let ResponseResult::AttachmentRead {
                    frames: repeated_frames,
                    next_cursor: repeated_cursor,
                    reset_required: repeated_reset,
                    ..
                } = manager.read(read(reader_cursor)).unwrap()
                else {
                    panic!("expected attachment read");
                };
                // Inventory metadata may change between nondestructive reads.
                assert_eq!(repeated_frames, frames);
                assert_eq!(repeated_cursor, next_cursor);
                assert_eq!(repeated_reset, reset_required);
                reader_cursor = next_cursor;
            }
            if tick == total - 2 {
                // Join just before the final rollover, not at its lone full
                // frame. No earlier reads occur in the absent-reader variant.
                assert!(!sent.full);
                let mut replay = Terminal::new(12, 3, 0).unwrap();
                let mut after = Some(1);
                let mut expected_seq = baseline;
                let mut pages = 0;
                loop {
                    let ResponseResult::AttachmentRead {
                        frames,
                        next_cursor,
                        reset_required,
                        ..
                    } = manager.read(read(after)).unwrap()
                    else {
                        panic!("expected attachment read");
                    };
                    assert_eq!(reset_required, pages == 0);
                    assert!(serde_json::to_vec(&frames).unwrap().len() <= 4 * 1024 * 1024);
                    if frames.is_empty() {
                        assert_eq!(next_cursor, after);
                        break;
                    }
                    for cached in &frames {
                        assert_eq!(cached.seq, expected_seq);
                        assert_eq!(cached.cursor, expected_seq);
                        assert_eq!(cached.full, expected_seq == baseline);
                        replay.write(&STANDARD.decode(&cached.data_base64).unwrap());
                        expected_seq += 1;
                    }
                    assert_eq!(next_cursor, Some(expected_seq - 1));
                    assert!(next_cursor > after);
                    after = next_cursor;
                    pages += 1;
                }
                assert_eq!(expected_seq, sent.seq + 1);
                assert_eq!(after, Some(sent.seq));
                assert_eq!(pages, if byte_dominated { 2 } else { 1 });

                let snapshot = |terminal: &Terminal| {
                    let mut render = RenderState::new().unwrap();
                    render.update(terminal).unwrap();
                    let mut iterator = RowIterator::new().unwrap();
                    let mut rows = render.populate_row_iterator(&mut iterator).unwrap();
                    let mut row_cells = RowCells::new().unwrap();
                    let mut result = Vec::new();
                    while rows.next() {
                        let mut cells = rows.populate_cells(&mut row_cells).unwrap();
                        while cells.next() {
                            let basic = cells.basic_data().unwrap();
                            result.push((cells.grapheme_text().unwrap(), basic.style, basic.wide));
                        }
                    }
                    (
                        result,
                        render.cursor_viewport().unwrap(),
                        render.cursor_visible().unwrap(),
                        render.cursor_blinking().unwrap(),
                        render.cursor_visual_style().unwrap(),
                    )
                };
                let mut oracle = Terminal::new(12, 3, 0).unwrap();
                // Padding is only SGR resets; the semantic full encoding is an
                // independent oracle for the actual producer full+diff chain.
                oracle.write(
                    &BlitEncoder::new()
                        .encode(producer.last_frame().unwrap(), true)
                        .bytes,
                );
                let expected = snapshot(&oracle);
                assert_eq!(expected.0.len(), 36);
                assert_eq!(expected.0[0].0, frame.cells[0].symbol);
                assert_eq!(snapshot(&replay), expected);
            }
            // API reads do not drain or otherwise reduce the cache budget.
            let state = lock(&manager.entries[0].shared);
            assert_eq!(state.frames.len() as u64, sent.seq - baseline + 1);
            assert_eq!(state.cache_bytes, chain_bytes);
        }
        assert!(full_count >= if byte_dominated { 3 } else { 9 });
        // One more full rollover must reset even a reader that consumed every
        // page at the late-reader checkpoint to the latest producer full.
        let ResponseResult::AttachmentRead {
            frames,
            reset_required,
            ..
        } = manager.read(read(Some((total - 1) as u64))).unwrap()
        else {
            panic!("expected attachment read");
        };
        assert!(reset_required);
        assert!(frames[0].full);
        assert_eq!(frames[0].seq, baseline);
        manager.close(&target).unwrap();
        wait(&mut manager, &target, AttachmentPhase::Closed);
        fixture.assert_reaped();
        assert!(!fixture.root.join("resizes").exists());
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

    fn until(manager: &mut Manager, mut done: impl FnMut(&Manager) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            manager.poll();
            if done(manager) {
                return;
            }
            assert!(Instant::now() < deadline, "attachment condition timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn connect_params(host: &str) -> AttachmentConnectParams {
        AttachmentConnectParams {
            target: host.into(),
            session: "remote".into(),
            binary: "kitsune".into(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn default_binary_resolver_drives_actual_attachment_lifecycle_outside_remote_path() {
        let fixture = Fixture::new();
        let bin = fixture.root.join("remote-home/.local/bin");
        let path = fixture.root.join("remote-path");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::os::unix::fs::symlink("/usr/bin/env", path.join("env")).unwrap();
        let peer = bin.join("kitsune");
        std::fs::write(&peer, FAKE_SSH).unwrap();
        std::fs::set_permissions(&peer, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(fixture.root.join("execute-remote"), "").unwrap();
        assert!(!path.join("kitsune").exists());

        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("fixture")).unwrap();
        let target = target(&opened);
        let ready = wait(&mut manager, &target, AttachmentPhase::Ready);
        assert_eq!(ready.binary, "kitsune");
        assert_eq!(ready.expected_incarnation, "owner");
        assert!(ready.cache_valid);
        assert!(ready.last_cursor.is_some());
        let first = manager.inventory(&target).unwrap();
        assert_eq!(first.runtime.as_ref().unwrap().incarnation, "owner");
        assert_eq!(manager.inventory(&target).unwrap().revision, first.revision);
        manager.refresh(&target).unwrap();
        until(&mut manager, |manager| {
            let inventory = manager.inventory(&target).unwrap();
            inventory.revision > first.revision && !inventory.refreshing
        });
        let operation = manager
            .focus(AttachmentFocusParams {
                target: target.clone(),
                expected_incarnation: "owner".into(),
                workspace_id: "w2".into(),
            })
            .unwrap();
        until(&mut manager, |manager| {
            manager.focus_status(&operation).unwrap().state == AttachmentFocusState::Succeeded
                && manager
                    .inventory(&target)
                    .unwrap()
                    .runtime
                    .unwrap()
                    .focused_workspace_id
                    .as_deref()
                    == Some("w2")
        });
        let cursor = manager.inspect(&target).unwrap().last_cursor;
        manager
            .write(AttachmentWriteParams {
                attachment_id: target.attachment_id.clone(),
                generation: target.generation,
                data_base64: STANDARD.encode(b"fixture input"),
            })
            .unwrap();
        until(&mut manager, |manager| {
            manager.inspect(&target).unwrap().last_cursor != cursor
        });
        assert_eq!(
            manager.close(&target).unwrap().phase,
            AttachmentPhase::Closing
        );
        let closed = wait(&mut manager, &target, AttachmentPhase::Closed);
        assert!(!closed.cache_valid);
        assert!(manager.entries[0].worker.is_none());
        assert!(manager.entries[0].control.is_none());
        fixture.assert_reaped();

        let calls: Vec<Vec<String>> = std::fs::read_to_string(fixture.root.join("resolved-args"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(calls.iter().all(|args| args[0] == "--session=remote"));
        assert!(
            calls
                .iter()
                .filter(|args| args[1..] == ["api", "describe"])
                .count()
                >= 3
        );
        let focus: Vec<_> = calls
            .iter()
            .filter(|args| args.iter().any(|arg| arg == "focus-workspace"))
            .collect();
        assert_eq!(focus.len(), 1);
        assert_eq!(
            focus[0].as_slice(),
            [
                "--session=remote",
                "api",
                "focus-workspace",
                "--expected-incarnation=owner",
                "--",
                "w2",
            ]
        );
        assert_eq!(
            calls
                .iter()
                .filter(|args| args[1] == "client-bridge")
                .count(),
            1
        );
        let records: Vec<serde_json::Value> =
            std::fs::read_to_string(fixture.root.join("input-records"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        assert!(records.iter().any(|record| {
            record["type"] == "input" && record["data_base64"] == STANDARD.encode(b"fixture input")
        }));
    }

    #[test]
    fn repeated_same_geometry_full_frames_publish_frames_not_metadata() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("fixture")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        // Hold auxiliary refresh in flight so only the real stream worker can
        // publish while repeated full frames arrive at unchanged geometry.
        std::fs::write(fixture.root.join("block-describe"), "").unwrap();
        manager.refresh(&target).unwrap();
        until(&mut manager, |_| {
            fixture.root.join("describe-running").exists()
        });
        manager.take_changes();
        for _ in 0..4 {
            let before = manager.inspect(&target).unwrap().last_cursor;
            manager
                .resize(AttachmentResizeParams {
                    attachment_id: target.attachment_id.clone(),
                    generation: target.generation,
                    cols: 80,
                    rows: 24,
                })
                .unwrap();
            until(&mut manager, |manager| {
                manager.inspect(&target).unwrap().last_cursor != before
            });
            let changes = manager.take_changes();
            assert!(!changes.metadata_changed);
            assert_eq!(changes.pending_frames, vec![target.clone()]);
        }
        manager.close(&target).unwrap();
        wait(&mut manager, &target, AttachmentPhase::Closed);
        fixture.assert_reaped();
    }

    #[test]
    fn concurrent_connect_aliases_claim_one_owner_and_retain_endpoint_override() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let a = manager.connect(connect_params("alias-a")).unwrap();
        let b = manager.connect(connect_params("alias-b")).unwrap();
        assert_eq!(a.expected_incarnation, "");
        assert_eq!(a.binary, "kitsune");
        until(&mut manager, |manager| {
            let all = manager.list();
            all.iter().any(|i| i.phase == AttachmentPhase::Ready)
                && all.iter().any(|i| i.phase == AttachmentPhase::Failed)
        });
        let all = manager.list();
        let winner = all
            .iter()
            .find(|i| i.phase == AttachmentPhase::Ready)
            .unwrap();
        assert_eq!(winner.expected_incarnation, "owner");
        let loser = all
            .iter()
            .find(|i| i.phase == AttachmentPhase::Failed)
            .unwrap();
        assert_eq!(
            loser.error.as_ref().unwrap().code,
            "attachment_already_open"
        );
        let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("bridge "))
                .count(),
            1
        );
        assert_eq!(
            manager.open(params("owner")).unwrap_err().code,
            "attachment_already_open"
        );
        manager.close(&target(winner)).unwrap();
        wait(&mut manager, &target(winner), AttachmentPhase::Closed);
        assert!(manager.claims.lock().unwrap().is_empty());
        assert_ne!(a.attachment_id, b.attachment_id);
    }

    #[test]
    fn open_and_connect_share_claims_and_connect_checks_immutable_parent() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let mut request = params("owner");
        request.target = "blocked".into();
        let reserved = manager.open(request).unwrap();
        let connect = manager.connect(connect_params("fixture")).unwrap();
        assert_eq!(
            wait(&mut manager, &target(&connect), AttachmentPhase::Failed)
                .error
                .unwrap()
                .code,
            "attachment_already_open"
        );
        let own = manager.connect(connect_params("self")).unwrap();
        assert_eq!(
            wait(&mut manager, &target(&own), AttachmentPhase::Failed)
                .error
                .unwrap()
                .code,
            "attachment_self_owner"
        );
        assert!(!fixture.root.join("relay-self").exists());
        manager.close(&target(&reserved)).unwrap();
        wait(&mut manager, &target(&reserved), AttachmentPhase::Closed);
    }

    #[test]
    fn inventory_revision_errors_staleness_and_owner_replacement_do_not_change_generation() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("fixture")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let first = manager.inventory(&target).unwrap();
        assert_eq!(first.runtime.as_ref().unwrap().incarnation, "owner");
        manager.refresh(&target).unwrap();
        until(&mut manager, |manager| {
            manager.inventory(&target).unwrap().revision > first.revision
        });
        std::fs::write(fixture.root.join("describe-error"), "").unwrap();
        manager.refresh(&target).unwrap();
        until(&mut manager, |manager| {
            manager.inventory(&target).unwrap().error.is_some()
        });
        assert_eq!(
            manager.inspect(&target).unwrap().generation,
            opened.generation
        );
        assert!(manager.inventory(&target).unwrap().runtime.is_some());
        lock(&manager.entries[0].shared).inventory_at = Some(Instant::now() - STALE_AFTER);
        assert!(manager.inventory(&target).unwrap().stale);
        std::fs::remove_file(fixture.root.join("describe-error")).unwrap();
        std::fs::write(fixture.root.join("replacement"), "").unwrap();
        manager.refresh(&target).unwrap();
        wait(&mut manager, &target, AttachmentPhase::Failed);
        assert_eq!(
            manager.inspect(&target).unwrap().error.unwrap().code,
            "runtime_incarnation_mismatch"
        );
        assert_eq!(
            manager
                .inventory(&target)
                .unwrap()
                .runtime
                .unwrap()
                .incarnation,
            "owner"
        );
        fixture.assert_reaped();
    }

    #[test]
    fn periodic_inventory_is_completion_based_and_refresh_requests_coalesce() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("fixture")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let first = manager.inventory(&target).unwrap().revision;
        std::fs::write(fixture.root.join("block-describe"), "").unwrap();
        lock(&manager.entries[0].shared).control_completed =
            Some(Instant::now() - REFRESH_INTERVAL);
        until(&mut manager, |_| {
            fixture.root.join("describe-running").exists()
        });
        for _ in 0..20 {
            assert!(manager.refresh(&target).unwrap().refreshing);
        }
        assert!(!lock(&manager.entries[0].shared).refresh_requested);
        let released = Instant::now();
        std::fs::write(fixture.root.join("describe-release"), "").unwrap();
        until(&mut manager, |manager| {
            let inventory = manager.inventory(&target).unwrap();
            inventory.revision > first && !inventory.refreshing
        });
        let state = lock(&manager.entries[0].shared);
        assert!(state.control_completed.unwrap() >= released);
        assert_eq!(state.info.generation, opened.generation);
        drop(state);
        let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("describe "))
                .count(),
            2
        );
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("bridge "))
                .count(),
            1
        );
    }

    #[test]
    fn focus_has_one_running_latest_pending_superseded_history_and_actual_focus_refresh() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("focus-block")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let focus = |id: &str| AttachmentFocusParams {
            target: target.clone(),
            expected_incarnation: "owner".into(),
            workspace_id: id.into(),
        };
        assert!(manager.focus(focus("missing")).is_err());
        let first = manager.focus(focus("w1")).unwrap();
        until(&mut manager, |_| {
            fixture.root.join("focus-running").exists()
        });
        assert_eq!(
            manager
                .paste(&target, "blocked while running")
                .unwrap_err()
                .code,
            "attachment_input_fenced"
        );
        let replaced = manager.focus(focus("w1")).unwrap();
        let latest = manager.focus(focus("w2")).unwrap();
        assert_eq!(
            manager
                .paste(&target, "blocked across pending")
                .unwrap_err()
                .code,
            "attachment_input_fenced"
        );
        assert_eq!(
            manager.focus_status(&replaced).unwrap().state,
            AttachmentFocusState::Superseded
        );
        std::fs::write(fixture.root.join("focus-release"), "").unwrap();
        until(&mut manager, |manager| {
            manager.focus_status(&latest).unwrap().state == AttachmentFocusState::Succeeded
                && manager
                    .inventory(&target)
                    .unwrap()
                    .runtime
                    .unwrap()
                    .focused_workspace_id
                    .as_deref()
                    == Some("w2")
        });
        assert_eq!(
            manager.focus_status(&first).unwrap().state,
            AttachmentFocusState::Succeeded
        );
        let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("focus "))
                .count(),
            2
        );
        assert_eq!(
            manager.inspect(&target).unwrap().generation,
            opened.generation
        );
    }

    #[test]
    fn focus_unknown_is_not_retried_and_ack_survives_describe_error_and_close() {
        for mode in ["focus-unknown", "ack-error"] {
            let fixture = Fixture::new();
            let mut manager = manager();
            fixture.install(&mut manager);
            let opened = manager.connect(connect_params(mode)).unwrap();
            let target = target(&opened);
            wait(&mut manager, &target, AttachmentPhase::Ready);
            let operation = manager
                .focus(AttachmentFocusParams {
                    target: target.clone(),
                    expected_incarnation: "owner".into(),
                    workspace_id: "w1".into(),
                })
                .unwrap();
            until(&mut manager, |manager| {
                matches!(
                    manager.focus_status(&operation).unwrap().state,
                    AttachmentFocusState::Succeeded | AttachmentFocusState::Failed
                )
            });
            if mode == "ack-error" {
                until(&mut manager, |manager| {
                    manager.inventory(&target).unwrap().error.is_some()
                });
                assert_eq!(
                    manager.focus_status(&operation).unwrap().state,
                    AttachmentFocusState::Succeeded
                );
            } else {
                assert_eq!(
                    manager
                        .focus_status(&operation)
                        .unwrap()
                        .error
                        .unwrap()
                        .code,
                    "remote_outcome_unknown"
                );
            }
            manager.close(&target).unwrap();
            wait(
                &mut manager,
                &target,
                if mode == "focus-unknown" {
                    AttachmentPhase::Failed
                } else {
                    AttachmentPhase::Closed
                },
            );
            let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| line.starts_with("focus "))
                    .count(),
                1
            );
            if mode == "ack-error" {
                assert_eq!(
                    manager.focus_status(&operation).unwrap().state,
                    AttachmentFocusState::Succeeded
                );
            }
        }
    }

    #[test]
    fn paste_is_atomic_and_release_barrier_survives_full_queue_and_partial_record() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("release-partial")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let text = "x".repeat(65536);
        assert!(manager.paste(&target, &(text.clone() + "x")).is_err());
        for _ in 0..4 {
            manager.paste(&target, &text).unwrap();
        }
        until(&mut manager, |_| {
            fixture.root.join("partial-input").exists()
        });
        assert_eq!(
            lock(&manager.entries[0].shared).pending_bytes,
            MAX_PENDING_BYTES
        );
        assert!(manager.paste(&target, "not accepted").is_err());
        manager.release_input(&target).unwrap();
        manager.release_input(&target).unwrap();
        assert!(lock(&manager.entries[0].shared).input.is_empty());
        manager
            .paste(&target, "\u{00e9}\u{001f}\u{001b}[200~ctrl+/")
            .unwrap();
        std::fs::write(fixture.root.join("read-input"), "").unwrap();
        until(&mut manager, |manager| {
            lock(&manager.entries[0].shared).pending_messages == 0
        });
        until(&mut manager, |_| {
            std::fs::read_to_string(fixture.root.join("input-records")).is_ok_and(|s| {
                s.lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .filter(|record| record["type"] != "ping")
                    .count()
                    >= 3
            })
        });
        let records: Vec<serde_json::Value> =
            std::fs::read_to_string(fixture.root.join("input-records"))
                .unwrap()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|r: &serde_json::Value| r["type"] != "ping")
                .collect();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["type"], "paste");
        assert_eq!(records[1]["type"], "release_input");
        assert_eq!(records[2]["type"], "paste");
        assert_eq!(
            STANDARD
                .decode(records[0]["data_base64"].as_str().unwrap())
                .unwrap(),
            text.as_bytes()
        );
        assert_eq!(
            STANDARD
                .decode(records[2]["data_base64"].as_str().unwrap())
                .unwrap(),
            "\u{00e9}\u{001f}\u{001b}[200~ctrl+/".as_bytes()
        );
    }

    #[test]
    fn old_peer_rejects_paste_and_release_without_queuing_new_records() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("legacy")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        assert_eq!(
            manager.paste(&target, "text").unwrap_err().code,
            "attachment_unsupported"
        );
        assert_eq!(
            manager.release_input(&target).unwrap_err().code,
            "attachment_unsupported"
        );
        let state = lock(&manager.entries[0].shared);
        assert!(state.input.is_empty());
        assert!(!state.release);
    }

    #[test]
    fn partial_paste_is_consumed_and_release_acknowledged_before_auxiliary_focus() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("focus-partial")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let text = "x".repeat(65536);
        for _ in 0..4 {
            manager.paste(&target, &text).unwrap();
        }
        until(&mut manager, |_| {
            fixture.root.join("partial-input").exists()
        });
        let focus = |workspace: &str| AttachmentFocusParams {
            target: target.clone(),
            expected_incarnation: "owner".into(),
            workspace_id: workspace.into(),
        };
        let first = manager.focus(focus("w1")).unwrap();
        let latest = manager.focus(focus("w2")).unwrap();
        assert_eq!(
            manager.focus_status(&first).unwrap().state,
            AttachmentFocusState::Superseded
        );
        {
            let mut state = lock(&manager.entries[0].shared);
            assert!(state.input.is_empty());
            assert!(state.input_gate_closed);
            // A fresh baseline is presentation readiness, not input permission.
            state.phase(AttachmentPhase::Ready);
        }
        assert_eq!(
            manager.paste(&target, "new").unwrap_err().code,
            "attachment_input_fenced"
        );
        assert_eq!(
            manager
                .write(AttachmentWriteParams {
                    attachment_id: target.attachment_id.clone(),
                    generation: target.generation,
                    data_base64: STANDARD.encode(b"new"),
                })
                .unwrap_err()
                .code,
            "attachment_input_fenced"
        );
        std::fs::write(fixture.root.join("read-input"), "").unwrap();
        until(&mut manager, |_| {
            fixture.root.join("fence-received").exists()
        });
        assert!(!fixture.root.join("actual-focus").exists());
        assert_eq!(
            manager.focus_status(&latest).unwrap().state,
            AttachmentFocusState::Queued
        );
        assert!(manager.paste(&target, "still blocked").is_err());
        let records: Vec<serde_json::Value> =
            std::fs::read_to_string(fixture.root.join("input-records"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .filter(|record: &serde_json::Value| record["type"] != "ping")
                .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["type"], "paste");
        assert_eq!(
            STANDARD
                .decode(records[0]["data_base64"].as_str().unwrap())
                .unwrap(),
            text.as_bytes()
        );
        assert_eq!(records[1]["type"], "input_fence");
        std::fs::write(fixture.root.join("fence-release"), "").unwrap();
        until(&mut manager, |manager| {
            manager.focus_status(&latest).unwrap().state == AttachmentFocusState::Succeeded
        });
        manager.paste(&target, "after ack and focus").unwrap();
        assert_eq!(
            manager
                .entries
                .iter()
                .filter(|entry| entry.worker.is_some())
                .count(),
            1
        );
        assert_eq!(
            manager
                .entries
                .iter()
                .filter(|entry| entry.control.is_some())
                .count(),
            1
        );
    }

    #[test]
    fn wrong_fence_ack_closes_without_focus_or_reopening_input() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("wrong-fence")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        manager
            .focus(AttachmentFocusParams {
                target: target.clone(),
                expected_incarnation: "owner".into(),
                workspace_id: "w1".into(),
            })
            .unwrap();
        wait(&mut manager, &target, AttachmentPhase::Failed);
        assert!(!fixture.root.join("actual-focus").exists());
        assert!(manager.paste(&target, "never").is_err());
        assert_eq!(
            manager.inspect(&target).unwrap().error.unwrap().code,
            "attachment_fence_ack"
        );
    }

    #[test]
    fn peer_without_fence_allows_focus_only_before_any_accepted_input() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("no-fence")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        let focus = || AttachmentFocusParams {
            target: target.clone(),
            expected_incarnation: "owner".into(),
            workspace_id: "w1".into(),
        };
        let operation = manager.focus(focus()).unwrap();
        until(&mut manager, |manager| {
            manager.focus_status(&operation).unwrap().state == AttachmentFocusState::Succeeded
        });
        manager.paste(&target, "accepted").unwrap();
        assert_eq!(
            manager.focus(focus()).unwrap_err().code,
            "attachment_unsupported"
        );
        assert!(lock(&manager.entries[0].shared).fence.is_none());
        assert!(!lock(&manager.entries[0].shared).input_gate_closed);
    }

    #[test]
    fn missing_fence_ack_expires_without_auxiliary_mutation_or_gate_reopen() {
        let fixture = Fixture::new();
        let mut manager = manager();
        fixture.install(&mut manager);
        let opened = manager.connect(connect_params("focus-partial")).unwrap();
        let target = target(&opened);
        wait(&mut manager, &target, AttachmentPhase::Ready);
        // This bridge pauses after the first input byte and again before ACK.
        manager.paste(&target, "old").unwrap();
        until(&mut manager, |_| {
            fixture.root.join("partial-input").exists()
        });
        manager
            .focus(AttachmentFocusParams {
                target: target.clone(),
                expected_incarnation: "owner".into(),
                workspace_id: "w1".into(),
            })
            .unwrap();
        std::fs::write(fixture.root.join("read-input"), "").unwrap();
        until(&mut manager, |_| {
            fixture.root.join("fence-received").exists()
        });
        lock(&manager.entries[0].shared)
            .fence
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        wait(&mut manager, &target, AttachmentPhase::Failed);
        assert!(!fixture.root.join("actual-focus").exists());
        assert_eq!(
            manager.inspect(&target).unwrap().error.unwrap().code,
            "attachment_fence_deadline"
        );
        assert!(lock(&manager.entries[0].shared).input_gate_closed);
    }

    #[test]
    fn resource_focus_worker_refreshes_fences_and_never_retries_unknown_outcomes() {
        for mode in ["navigation", "navigation-unknown", "navigation-stale"] {
            let fixture = Fixture::new();
            let mut manager = manager();
            fixture.install(&mut manager);
            let opened = manager.connect(connect_params(mode)).unwrap();
            let target = target(&opened);
            wait(&mut manager, &target, AttachmentPhase::Ready);
            let focus = RuntimeFocusTarget::Pane {
                workspace_id: "w1".into(),
                tab_id: "w1:t1".into(),
                pane_id: "w1:p1".into(),
                terminal_id: "w1-terminal".into(),
                expected_runtime_generation: "generation".into(),
            };
            if mode == "navigation-stale" {
                std::fs::write(fixture.root.join("block-describe"), "").unwrap();
            }
            let operation = manager
                .focus_target(AttachmentFocusTargetParams {
                    target: target.clone(),
                    expected_incarnation: "owner".into(),
                    focus: focus.clone(),
                })
                .unwrap();
            if mode == "navigation-stale" {
                until(&mut manager, |_| {
                    fixture.root.join("describe-running").exists()
                });
                std::fs::write(fixture.root.join("missing-generation"), "").unwrap();
                std::fs::write(fixture.root.join("describe-release"), "").unwrap();
            }
            until(&mut manager, |manager| {
                matches!(
                    manager.focus_target_status(&operation).unwrap().state,
                    AttachmentFocusState::Succeeded | AttachmentFocusState::Failed
                )
            });
            let status = manager.focus_target_status(&operation).unwrap();
            assert_eq!(status.focus, focus);
            assert!(fixture.root.join("fence-received").exists());
            if mode == "navigation" {
                assert_eq!(status.state, AttachmentFocusState::Succeeded);
                let acknowledged: serde_json::Value = serde_json::from_str(
                    &std::fs::read_to_string(fixture.root.join("actual-target")).unwrap(),
                )
                .unwrap();
                assert_eq!(acknowledged, serde_json::json!(focus));
            } else {
                assert_eq!(status.state, AttachmentFocusState::Failed);
                assert_eq!(
                    status.error.unwrap().code,
                    if mode == "navigation-unknown" {
                        "remote_outcome_unknown"
                    } else {
                        "attachment_focus_fence"
                    }
                );
            }
            manager.close(&target).unwrap();
            wait(
                &mut manager,
                &target,
                if mode == "navigation-unknown" {
                    AttachmentPhase::Failed
                } else {
                    AttachmentPhase::Closed
                },
            );
            let calls = std::fs::read_to_string(fixture.root.join("calls")).unwrap();
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| line.starts_with("focus "))
                    .count(),
                if mode == "navigation-stale" { 0 } else { 1 }
            );
            fixture.assert_reaped();
        }
    }

    #[test]
    fn resource_focus_neutral_api_never_creates_local_workspaces() {
        let fixture = Fixture::new();
        let mut app = app_from_state(AppState::test_new());
        fixture.install(&mut app.attachments);
        let opened = call(
            &mut app,
            Method::AttachmentConnect(connect_params("navigation")),
        );
        let info: AttachmentInfo =
            serde_json::from_value(opened["result"]["attachment"].clone()).unwrap();
        let target = target(&info);
        wait(&mut app.attachments, &target, AttachmentPhase::Ready);
        let focus = RuntimeFocusTarget::Tab {
            workspace_id: "w1".into(),
            tab_id: "w1:t1".into(),
        };
        let response = call(
            &mut app,
            Method::AttachmentFocusTarget(AttachmentFocusTargetParams {
                target: target.clone(),
                expected_incarnation: "owner".into(),
                focus: focus.clone(),
            }),
        );
        let operation: AttachmentOperationRef =
            serde_json::from_value(response["result"]["operation"].clone()).unwrap();
        until(&mut app.attachments, |manager| {
            manager.focus_target_status(&operation).unwrap().state
                == AttachmentFocusState::Succeeded
        });
        let status = call(&mut app, Method::AttachmentFocusTargetStatus(operation));
        assert_eq!(status["result"]["type"], "attachment_focus_target_status");
        assert_eq!(
            status["result"]["status"]["focus"],
            serde_json::json!(focus)
        );
        assert!(app.state.workspaces.is_empty());
        assert_eq!(app.terminal_runtimes.len(), 0);
        app.attachments.close(&target).unwrap();
        wait(&mut app.attachments, &target, AttachmentPhase::Closed);
        fixture.assert_reaped();
    }

    const FAKE_SSH: &str = r#"#!/usr/bin/env python3
import base64, json, os, select, shlex, sys, time
root = os.path.dirname(__file__)
root = os.environ.get('ATTACHMENT_FIXTURE_ROOT', root)
open(os.path.join(root, 'pid-' + str(os.getpid())), 'w').close()
if os.path.exists(os.path.join(root, 'execute-remote')):
    if os.path.basename(__file__) != 'kitsune':
        # Replace SSH with the actual remote shell command, preserving its PID
        # and streams so the existing Manager cleanup owns the whole lifecycle.
        path = os.path.join(root, 'remote-path')
        try:
            os.symlink(sys.executable, os.path.join(path, 'python3'))
        except FileExistsError:
            pass
        env = dict(os.environ, HOME=os.path.join(root, 'remote-home'), PATH=path,
                   ATTACHMENT_FIXTURE_ROOT=root)
        os.execve('/bin/sh', ['sh', '-c', sys.argv[-1]], env)
    args = sys.argv[1:]
    mode = 'fixture'
    with open(os.path.join(root, 'resolved-args'), 'a') as calls:
        calls.write(json.dumps(args) + '\n')
else:
    args = shlex.split(sys.argv[-1])
    mode = sys.argv[-2]
kind = 'bridge' if 'client-bridge' in args else ('focus' if 'focus-workspace' in args or 'focus-target' in args else 'describe')
with open(os.path.join(root, 'calls'), 'a') as calls:
    calls.write(kind + ' ' + mode + '\n')
if any(k.startswith('KITSUNE_') for k in os.environ):
    raise SystemExit('unsanitized local environment')
def emit(kind, **fields):
    print(json.dumps(dict(version=1, type=kind, **fields)), flush=True)
if 'client-bridge' not in args:
    if mode == 'blocked':
        time.sleep(60)
    if kind == 'describe' and os.path.exists(os.path.join(root, 'block-describe')):
        open(os.path.join(root, 'describe-running'), 'w').close()
        while not os.path.exists(os.path.join(root, 'describe-release')):
            time.sleep(0.005)
    if kind == 'focus':
        target = json.loads(next(a[len('--target='):] for a in args if a.startswith('--target='))) if 'focus-target' in args else None
        workspace = target['workspace_id'] if target else args[-1]
        if mode == 'focus-block':
            open(os.path.join(root, 'focus-running'), 'w').close()
            while not os.path.exists(os.path.join(root, 'focus-release')):
                time.sleep(0.005)
        if mode in ('focus-unknown', 'navigation-unknown'):
            print('not an acknowledgement', flush=True)
            raise SystemExit(0)
        with open(os.path.join(root, 'actual-focus'), 'w') as out:
            out.write(workspace)
        if mode == 'ack-error':
            open(os.path.join(root, 'describe-error'), 'w').close()
        if target:
            with open(os.path.join(root, 'actual-target'), 'w') as out:
                json.dump(target, out)
            print(json.dumps(dict(id='cli:api:focus-target', result=dict(type='runtime_focused', incarnation='owner', target=target))), flush=True)
        else:
            print(json.dumps(dict(id='cli:api:focus-workspace', result=dict(type='runtime_workspace_focused', incarnation='owner', workspace_id=workspace))), flush=True)
        raise SystemExit(0)
    if os.path.exists(os.path.join(root, 'describe-error')):
        print(json.dumps(dict(id='cli:api:describe', error=dict(code='fixture_error', message='describe unavailable'))), file=sys.stderr, flush=True)
        raise SystemExit(1)
    focus_path = os.path.join(root, 'actual-focus')
    focused = open(focus_path).read() if os.path.exists(focus_path) else None
    owner = 'parent' if mode == 'self' else ('replacement' if mode == 'stale' or os.path.exists(os.path.join(root, 'replacement')) else 'owner')
    runtime = dict(runtime_control=dict(version=1), embedded_attachment=dict(version=1), attachment_stream=dict(version=1), attachment_control=dict(version=1), incarnation=owner, session='remote', version='different-build', protocol=9999, focused_workspace_id=focused, workspaces=[dict(workspace_id=w, label=w) for w in ['w1', 'w2']])
    if mode.startswith('navigation'):
        runtime['runtime_navigation'] = dict(version=1)
        for workspace in runtime['workspaces']:
            w = workspace['workspace_id']
            workspace['tabs'] = [dict(tab_id=w+':t1', label='tab', panes=[dict(pane_id=w+':p1', label='pane', terminal_id=w+'-terminal', runtime_generation=None if os.path.exists(os.path.join(root, 'missing-generation')) else 'generation')])]
    if mode not in ('legacy', 'no-fence'):
        runtime['attachment_input_fence'] = dict(version=1)
    if mode == 'legacy':
        del runtime['attachment_control']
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
if mode != 'producer':
    frame(True)
resize_race_initial = None
if mode in ('release-partial', 'focus-partial'):
    first = sys.stdin.read(1)
    open(os.path.join(root, 'partial-input'), 'w').close()
    while not os.path.exists(os.path.join(root, 'read-input')):
        time.sleep(0.005)
else:
    first = ''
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
def incoming():
    if mode != 'producer':
        yield from sys.stdin
        return
    # One mailbox record per Rust-side acceptance barrier. Keep servicing
    # heartbeat/detach on the existing protocol path while awaiting records.
    while True:
        path = os.path.join(root, 'next-record')
        if os.path.exists(path):
            with open(path, 'rb') as record:
                data = record.read()
            os.unlink(path)
            sys.stdout.buffer.write(data)
            sys.stdout.buffer.flush()
        if select.select([sys.stdin], [], [], 0.001)[0]:
            line = sys.stdin.readline()
            if not line:
                return
            yield line
for line in incoming():
    message = json.loads(first + line)
    first = ''
    with open(os.path.join(root, 'input-records'), 'a') as records:
        records.write(json.dumps(message) + '\n')
    if message['type'] == 'ping':
        emit('pong')
    elif message['type'] == 'input_fence':
        open(os.path.join(root, 'fence-received'), 'w').close()
        if mode == 'focus-partial':
            while not os.path.exists(os.path.join(root, 'fence-release')):
                time.sleep(0.005)
        emit('input_fence_ack', id=('wrong' if mode == 'wrong-fence' else message['id']))
    elif message['type'] == 'input':
        frame(False)
    elif message['type'] == 'resize':
        requested_cols, requested_rows = message['cols'], message['rows']
        with open(os.path.join(root, 'resizes'), 'a') as record:
            record.write(str(requested_cols) + 'x' + str(requested_rows) + '\n')
        if mode == 'producer':
            raise SystemExit('producer must not need recovery resize')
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
