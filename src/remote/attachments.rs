//! App-owned presentation transports. Nothing here owns a pane or persists a connection.
mod control;
#[cfg(test)]
mod tests;
mod worker;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::sync::Notify;

use super::control::Endpoint;
use crate::api::schema::*;

const MAX_ACTIVE: usize = 4;
const MAX_TERMINAL: usize = 32;
const RETENTION: Duration = Duration::from_secs(300);
const MAX_PENDING_BYTES: usize = 256 * 1024;
const MAX_PENDING_MESSAGES: usize = 128;
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHE_FRAMES: usize = 256;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const STALE_AFTER: Duration = Duration::from_secs(10);

enum OpeningPolicy {
    Expected(String),
    Discover,
}

type Claims = Arc<Mutex<HashMap<String, String>>>;

struct Input {
    record: Vec<u8>,
    count: usize,
    epoch: u64,
}

struct InputFence {
    id: String,
    deadline: Instant,
    sent: bool,
    acknowledged: bool,
}

type Outcome<T> = Result<T, ErrorBody>;
fn error(code: &str, message: impl Into<String>) -> ErrorBody {
    ErrorBody {
        code: code.into(),
        message: message.into(),
    }
}
fn geometry(cols: u16, rows: u16) -> Outcome<AttachmentGeometry> {
    if !super::attachment_protocol::valid_geometry(cols, rows) {
        return Err(error(
            "invalid_geometry",
            "geometry must satisfy the attachment stream geometry limits",
        ));
    }
    Ok(AttachmentGeometry { cols, rows })
}

struct Shared {
    wake: Wake,
    frame_pending: bool,
    info: AttachmentInfo,
    frames: VecDeque<AttachmentFrame>,
    cache_bytes: usize,
    next_cursor: u64,
    input: VecDeque<Input>,
    input_epoch: u64,
    release: bool,
    input_gate_closed: bool,
    accepted_input: bool,
    fence_supported: bool,
    fence: Option<InputFence>,
    // Includes the worker's current partially written record, not just the mailbox.
    pending_bytes: usize,
    pending_messages: usize,
    resize: Option<AttachmentGeometry>,
    runtime: Option<RuntimeDescription>,
    inventory_revision: u64,
    inventory_at: Option<Instant>,
    control_completed: Option<Instant>,
    inventory_error: Option<ErrorBody>,
    refreshing: bool,
    refresh_requested: bool,
    pending_focus: Option<String>,
    focus: VecDeque<FocusJob>,
}

#[derive(Clone)]
struct FocusJob {
    operation: AttachmentOperationRef,
    expected_incarnation: String,
    focus: RuntimeFocusTarget,
    legacy: bool,
    state: AttachmentFocusState,
    error: Option<ErrorBody>,
}

// Exact nested membership is checked both at admission and after the worker's refresh.
fn contains_focus(runtime: &RuntimeDescription, focus: &RuntimeFocusTarget, legacy: bool) -> bool {
    if !focus.valid_tokens()
        || (!legacy
            && runtime
                .runtime_navigation
                .as_ref()
                .is_none_or(|cap| cap.version != 1))
    {
        return false;
    }
    let mut workspaces = runtime
        .workspaces
        .iter()
        .filter(|ws| ws.workspace_id == focus.workspace_id());
    let Some(workspace) = workspaces.next() else {
        return false;
    };
    if workspaces.next().is_some() {
        return false;
    }
    match focus {
        RuntimeFocusTarget::Workspace { .. } => true,
        RuntimeFocusTarget::Tab { tab_id, .. } | RuntimeFocusTarget::Pane { tab_id, .. } => {
            let mut tabs = workspace.tabs.iter().filter(|tab| &tab.tab_id == tab_id);
            let Some(tab) = tabs.next() else {
                return false;
            };
            if tabs.next().is_some() {
                return false;
            }
            match focus {
                RuntimeFocusTarget::Pane {
                    pane_id,
                    terminal_id,
                    expected_runtime_generation,
                    ..
                } => {
                    let mut panes = tab.panes.iter().filter(|pane| &pane.pane_id == pane_id);
                    let Some(pane) = panes.next() else {
                        return false;
                    };
                    panes.next().is_none()
                        && &pane.terminal_id == terminal_id
                        && pane.runtime_generation.as_ref() == Some(expected_runtime_generation)
                }
                _ => true,
            }
        }
    }
}
impl Shared {
    fn inventory(&self) -> AttachmentInventory {
        let age = self.inventory_at.map(|at| at.elapsed());
        AttachmentInventory {
            target: AttachmentTarget {
                attachment_id: self.info.attachment_id.clone(),
                generation: self.info.generation,
            },
            revision: self.inventory_revision,
            runtime: self.runtime.clone(),
            age_ms: age.map(|age| age.as_millis().min(u64::MAX as u128) as u64),
            stale: age.is_none_or(|age| age >= STALE_AFTER)
                || self.info.phase == AttachmentPhase::Closing
                || matches!(
                    self.info.phase,
                    AttachmentPhase::Closed | AttachmentPhase::Failed
                ),
            refreshing: self.refreshing || self.refresh_requested,
            error: self.inventory_error.clone(),
        }
    }
    fn trim_focus(&mut self) {
        while self
            .focus
            .iter()
            .filter(|s| {
                !matches!(
                    s.state,
                    AttachmentFocusState::Queued | AttachmentFocusState::Running
                )
            })
            .count()
            > 32
        {
            if let Some(index) = self.focus.iter().position(|s| {
                !matches!(
                    s.state,
                    AttachmentFocusState::Queued | AttachmentFocusState::Running
                )
            }) {
                self.focus.remove(index);
            }
        }
    }
    fn revision(&mut self) {
        self.info.status_revision += 1;
    }
    fn metadata_changed(&self) {
        self.wake.metadata_changed();
    }
    fn frame_changed(&mut self) {
        self.frame_pending = true;
        self.wake.signal();
    }
    fn clear_cache(&mut self) {
        // Full-frame replacement is atomic under this lock; callers publish the
        // final validity, not this transient empty cache.
        self.frames.clear();
        self.cache_bytes = 0;
        self.info.cache_valid = false;
        self.info.first_cursor = None;
        self.info.last_cursor = None;
    }
    fn phase(&mut self, phase: AttachmentPhase) {
        // Cancellation is authoritative even if a receipt/frame races with close.
        if self.info.phase != AttachmentPhase::Closing && self.info.phase != phase {
            self.info.phase = phase;
            self.revision();
            self.metadata_changed();
        }
    }
}
fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    // A worker panic must not prevent cleanup or inspection of terminal metadata.
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone)]
struct Wake {
    metadata_pending: Arc<AtomicBool>,
    notify: Arc<Notify>,
}
impl Wake {
    fn signal(&self) {
        self.notify.notify_one();
    }
    fn metadata_changed(&self) {
        self.metadata_pending.store(true, Ordering::Release);
        self.signal();
    }
}

/// Declare after the process owner so this runs before blocking process cleanup.
struct ClosingOnDrop<'a> {
    shared: &'a Mutex<Shared>,
    wake: &'a Wake,
}
impl Drop for ClosingOnDrop<'_> {
    fn drop(&mut self) {
        let changed = {
            let mut state = lock(self.shared);
            let changed = state.info.phase != AttachmentPhase::Closing;
            state.phase(AttachmentPhase::Closing);
            changed
        };
        if changed {
            self.wake.signal();
        }
    }
}

struct Entry {
    endpoint: Endpoint,
    shared: Arc<Mutex<Shared>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Outcome<()>>>,
    control: Option<JoinHandle<()>>,
    terminal_at: Option<Instant>,
}

pub(crate) struct Manager {
    parent_incarnation: String,
    entries: Vec<Entry>,
    generation: u64,
    wake: Wake,
    claims: Claims,
    #[cfg(test)]
    ssh_program: Option<std::path::PathBuf>,
}

/// Coalesced runtime changes, bounded by the manager's retained entries.
#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) metadata_changed: bool,
    pub(crate) pending_frames: Vec<AttachmentTarget>,
}
impl Manager {
    pub(crate) fn new(parent_incarnation: String, notify: Arc<Notify>) -> Self {
        Self {
            parent_incarnation,
            entries: Vec::new(),
            generation: 0,
            wake: Wake {
                metadata_pending: Arc::new(AtomicBool::new(false)),
                notify,
            },
            claims: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            ssh_program: None,
        }
    }

    /// Consume before taking presentation snapshots. Publications racing with a
    /// snapshot remain pending for the next turn; this is not a delivery ACK.
    pub(crate) fn take_changes(&self) -> Changes {
        let metadata_changed = self.wake.metadata_pending.swap(false, Ordering::AcqRel);
        let mut pending_frames = Vec::new();
        for entry in &self.entries {
            let mut state = lock(&entry.shared);
            if std::mem::take(&mut state.frame_pending) {
                pending_frames.push(AttachmentTarget {
                    attachment_id: state.info.attachment_id.clone(),
                    generation: state.info.generation,
                });
            }
        }
        Changes {
            metadata_changed,
            pending_frames,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_ssh_program(&mut self, program: std::path::PathBuf) {
        self.ssh_program = Some(program);
    }

    pub(crate) fn open(&mut self, params: AttachmentOpenParams) -> Outcome<AttachmentInfo> {
        let expected = &params.expected_incarnation;
        if expected.is_empty() || expected.len() > 256 || expected.chars().any(char::is_control) {
            return Err(error(
                "invalid_incarnation",
                "expected_incarnation must be a nonempty bounded token",
            ));
        }
        if expected == &self.parent_incarnation {
            return Err(error(
                "attachment_self_owner",
                "cannot attach this runtime to itself",
            ));
        }
        let policy = OpeningPolicy::Expected(expected.clone());
        self.start(params, policy)
    }

    pub(crate) fn connect(&mut self, params: AttachmentConnectParams) -> Outcome<AttachmentInfo> {
        self.start(
            AttachmentOpenParams {
                target: params.target,
                session: params.session,
                binary: params.binary,
                expected_incarnation: String::new(),
                cols: params.cols,
                rows: params.rows,
            },
            OpeningPolicy::Discover,
        )
    }

    fn start(
        &mut self,
        params: AttachmentOpenParams,
        policy: OpeningPolicy,
    ) -> Outcome<AttachmentInfo> {
        self.poll();
        let requested = geometry(params.cols, params.rows)?;
        let endpoint = Endpoint::new(
            params.target.clone(),
            params.session.clone(),
            params.binary.clone(),
        )
        .map_err(|e| error(e.code, e.message))?;
        if let OpeningPolicy::Expected(owner) = &policy {
            if self
                .claims
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(owner)
            {
                return Err(error(
                    "attachment_already_open",
                    "an attachment to this owner is already active",
                ));
            }
        }
        if self
            .entries
            .iter()
            .filter(|entry| entry.worker.is_some())
            .count()
            >= MAX_ACTIVE
        {
            return Err(error(
                "attachment_limit",
                "at most four opening, active or closing workers are allowed",
            ));
        }
        // Unit tests must never fall back to the user's SSH executable, including
        // auxiliary commands created long after opening discovery.
        #[cfg(test)]
        let endpoint = endpoint.with_ssh_program(self.ssh_program.clone().ok_or_else(|| {
            error(
                "attachment_test_transport",
                "test requires an injected SSH program",
            )
        })?);
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| error("attachment_limit", "generation space exhausted"))?;
        let info = AttachmentInfo {
            attachment_id: uuid::Uuid::new_v4().to_string(),
            generation: self.generation,
            phase: AttachmentPhase::Opening,
            status_revision: 1,
            target: params.target.clone(),
            session: params.session.clone(),
            binary: params.binary.clone(),
            expected_incarnation: params.expected_incarnation.clone(),
            discovered_incarnation: None,
            requested_geometry: requested,
            observed_geometry: None,
            modes: AttachmentModes::default(),
            cache_valid: false,
            first_cursor: None,
            last_cursor: None,
            error: None,
        };
        let shared = Arc::new(Mutex::new(Shared {
            wake: self.wake.clone(),
            frame_pending: false,
            info: info.clone(),
            frames: VecDeque::new(),
            cache_bytes: 0,
            next_cursor: 1,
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
            refreshing: true,
            refresh_requested: false,
            pending_focus: None,
            focus: VecDeque::new(),
        }));
        if let OpeningPolicy::Expected(owner) = &policy {
            claim(&self.claims, owner, &info.attachment_id)?;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_shared = shared.clone();
        let worker_cancel = cancel.clone();
        let wake = self.wake.clone();
        let worker_endpoint = endpoint.clone();
        let claims = self.claims.clone();
        let parent = self.parent_incarnation.clone();
        let spawned = std::thread::Builder::new()
            .name("attachment".into())
            .spawn(move || {
                let outcome = worker::run(
                    worker_endpoint,
                    params,
                    policy,
                    &parent,
                    &claims,
                    worker_shared.clone(),
                    &worker_cancel,
                    &wake,
                );
                lock(&worker_shared).phase(AttachmentPhase::Closing);
                worker_cancel.store(true, Ordering::Release);
                wake.signal();
                outcome
            });
        let handle = match spawned {
            Ok(handle) => handle,
            Err(e) => {
                release_claims(&self.claims, &info.attachment_id);
                return Err(error("attachment_spawn_failed", e.to_string()));
            }
        };
        let control_shared = shared.clone();
        let control_cancel = cancel.clone();
        let mut entry = Entry {
            endpoint,
            shared: shared.clone(),
            cancel: cancel.clone(),
            worker: Some(handle),
            control: None,
            terminal_at: None,
        };
        let control_endpoint = entry.endpoint.clone();
        let control_wake = self.wake.clone();
        let control = std::thread::Builder::new()
            .name("attachment-control".into())
            .spawn(move || {
                control::run(
                    control_endpoint,
                    control_shared,
                    &control_cancel,
                    &control_wake,
                )
            });
        if let Err(e) = &control {
            cancel.store(true, Ordering::Release);
            let mut state = lock(&shared);
            state.info.error = Some(error("attachment_spawn_failed", e.to_string()));
            state.phase(AttachmentPhase::Closing);
        }
        entry.control = control.ok();
        self.entries.push(entry);
        self.wake.metadata_changed();
        // Always return the allocated Opening receipt, even if discovery completed immediately.
        Ok(info)
    }

    fn entry(&self, id: &str, generation: u64) -> Outcome<&Entry> {
        self.entries
            .iter()
            .find(|entry| {
                let state = lock(&entry.shared);
                state.info.attachment_id == id && state.info.generation == generation
            })
            .ok_or_else(|| {
                error(
                    "attachment_not_found",
                    "exact attachment ID and generation not found",
                )
            })
    }

    pub(crate) fn inspect(&self, target: &AttachmentTarget) -> Outcome<AttachmentInfo> {
        Ok(
            lock(&self.entry(&target.attachment_id, target.generation)?.shared)
                .info
                .clone(),
        )
    }
    pub(crate) fn list(&self) -> Vec<AttachmentInfo> {
        self.entries
            .iter()
            .map(|entry| lock(&entry.shared).info.clone())
            .collect()
    }
    pub(crate) fn inventory(&self, target: &AttachmentTarget) -> Outcome<AttachmentInventory> {
        Ok(lock(&self.entry(&target.attachment_id, target.generation)?.shared).inventory())
    }

    pub(crate) fn refresh(&self, target: &AttachmentTarget) -> Outcome<AttachmentInventory> {
        let entry = self.entry(&target.attachment_id, target.generation)?;
        let mut state = lock(&entry.shared);
        if entry.cancel.load(Ordering::Acquire) || entry.worker.is_none() {
            return Err(error(
                "attachment_not_active",
                "attachment is closing or terminal",
            ));
        }
        if !state.refreshing {
            state.refresh_requested = true;
            state.metadata_changed();
        }
        Ok(state.inventory())
    }

    pub(crate) fn focus(&self, params: AttachmentFocusParams) -> Outcome<AttachmentOperationRef> {
        self.queue_focus(
            AttachmentFocusTargetParams {
                target: params.target,
                expected_incarnation: params.expected_incarnation,
                focus: RuntimeFocusTarget::Workspace {
                    workspace_id: params.workspace_id,
                },
            },
            true,
        )
    }

    pub(crate) fn focus_target(
        &self,
        params: AttachmentFocusTargetParams,
    ) -> Outcome<AttachmentOperationRef> {
        self.queue_focus(params, false)
    }

    fn queue_focus(
        &self,
        params: AttachmentFocusTargetParams,
        legacy: bool,
    ) -> Outcome<AttachmentOperationRef> {
        let entry = self.entry(&params.target.attachment_id, params.target.generation)?;
        let mut state = lock(&entry.shared);
        if entry.cancel.load(Ordering::Acquire)
            || state.info.phase != AttachmentPhase::Ready
            || state
                .inventory_at
                .is_none_or(|at| at.elapsed() >= STALE_AFTER)
            || state.inventory_error.is_some()
            || params.expected_incarnation != state.info.expected_incarnation
            || state.runtime.as_ref().is_none_or(|runtime| {
                runtime.incarnation != params.expected_incarnation
                    || runtime.session != state.info.session
                    || !contains_focus(runtime, &params.focus, legacy)
            })
        {
            return Err(error(
                "attachment_focus_fence",
                "focus requires a fresh exact target in the bound owner inventory",
            ));
        }
        if !state.fence_supported && state.accepted_input {
            return Err(error(
                "attachment_unsupported",
                "focus after input requires attachment_input_fence version 1; upgrade and reconnect",
            ));
        }
        // This lock also orders admission against the worker's first record byte.
        // A partially written record is preserved and must precede the remote ACK.
        if !state.input_gate_closed {
            let epoch = state
                .input_epoch
                .checked_add(1)
                .ok_or_else(|| error("attachment_input_limit", "input epoch exhausted"))?;
            state.input_gate_closed = true;
            state.input_epoch = epoch;
            while let Some(input) = state.input.pop_front() {
                state.pending_bytes -= input.count;
                state.pending_messages -= 1;
            }
            if state.fence_supported {
                state.fence = Some(InputFence {
                    id: uuid::Uuid::new_v4().to_string(),
                    deadline: Instant::now() + Duration::from_secs(10),
                    sent: false,
                    acknowledged: false,
                });
            }
        }
        if let Some(previous) = state.pending_focus.take() {
            if let Some(status) = state
                .focus
                .iter_mut()
                .find(|s| s.operation.operation_id == previous)
            {
                status.state = AttachmentFocusState::Superseded;
            }
        }
        let operation = AttachmentOperationRef {
            target: params.target,
            operation_id: uuid::Uuid::new_v4().to_string(),
        };
        state.pending_focus = Some(operation.operation_id.clone());
        state.focus.push_back(FocusJob {
            operation: operation.clone(),
            expected_incarnation: params.expected_incarnation,
            focus: params.focus,
            legacy,
            state: AttachmentFocusState::Queued,
            error: None,
        });
        state.trim_focus();
        state.metadata_changed();
        Ok(operation)
    }

    pub(crate) fn focus_status(
        &self,
        operation: &AttachmentOperationRef,
    ) -> Outcome<AttachmentFocusStatus> {
        let status = self.focus_target_status(operation)?;
        if !matches!(status.focus, RuntimeFocusTarget::Workspace { .. }) {
            return Err(error(
                "attachment_operation_not_found",
                "use focus_target_status for resource focus",
            ));
        }
        Ok(AttachmentFocusStatus {
            operation: status.operation,
            workspace_id: status.focus.workspace_id().to_owned(),
            expected_incarnation: status.expected_incarnation,
            state: status.state,
            error: status.error,
        })
    }

    pub(crate) fn focus_target_status(
        &self,
        operation: &AttachmentOperationRef,
    ) -> Outcome<AttachmentFocusTargetStatus> {
        let entry = self.entry(&operation.target.attachment_id, operation.target.generation)?;
        let state = lock(&entry.shared);
        state
            .focus
            .iter()
            .find(|status| status.operation == *operation)
            .map(|status| AttachmentFocusTargetStatus {
                operation: status.operation.clone(),
                expected_incarnation: status.expected_incarnation.clone(),
                focus: status.focus.clone(),
                state: status.state,
                error: status.error.clone(),
            })
            .ok_or_else(|| {
                error(
                    "attachment_operation_not_found",
                    "operation is unknown or no longer retained",
                )
            })
    }

    pub(crate) fn paste(&self, target: &AttachmentTarget, text: &str) -> Outcome<ResponseResult> {
        if text.len() > super::attachment_protocol::MAX_INPUT_BYTES {
            return Err(error(
                "attachment_input_limit",
                "paste exceeds 65536 UTF-8 bytes; nothing accepted",
            ));
        }
        let entry = self.entry(&target.attachment_id, target.generation)?;
        let record = worker::encode(super::attachment_protocol::InputMessage::Paste {
            data_base64: STANDARD.encode(text.as_bytes()),
        })?;
        let mut state = lock(&entry.shared);
        require_control(&state)?;
        require_input_gate(&state)?;
        if state.pending_bytes + text.len() > MAX_PENDING_BYTES
            || state.pending_messages >= MAX_PENDING_MESSAGES
        {
            return Err(error(
                "attachment_backpressure",
                "bounded local input queue is full; nothing accepted",
            ));
        }
        let epoch = state.input_epoch;
        state.input.push_back(Input {
            record,
            count: text.len(),
            epoch,
        });
        state.pending_bytes += text.len();
        state.pending_messages += 1;
        state.accepted_input = true;
        Ok(written(target, text.len()))
    }

    pub(crate) fn release_input(&self, target: &AttachmentTarget) -> Outcome<ResponseResult> {
        let entry = self.entry(&target.attachment_id, target.generation)?;
        let mut state = lock(&entry.shared);
        require_control(&state)?;
        state.input_epoch = state
            .input_epoch
            .checked_add(1)
            .ok_or_else(|| error("attachment_input_limit", "input epoch exhausted"))?;
        while let Some(input) = state.input.pop_front() {
            state.pending_bytes -= input.count;
            state.pending_messages -= 1;
        }
        // Reserved, coalesced slot cannot be blocked by a full input mailbox.
        state.release = true;
        Ok(written(target, 0))
    }
    pub(crate) fn close(&self, target: &AttachmentTarget) -> Outcome<AttachmentInfo> {
        let entry = self.entry(&target.attachment_id, target.generation)?;
        entry.cancel.store(true, Ordering::Release);
        let mut state = lock(&entry.shared);
        if entry.worker.is_some() && state.info.phase != AttachmentPhase::Closing {
            state.info.phase = AttachmentPhase::Closing;
            state.revision();
            state.metadata_changed();
        }
        Ok(state.info.clone())
    }
    pub(crate) fn write(&self, params: AttachmentWriteParams) -> Outcome<ResponseResult> {
        let entry = self.entry(&params.attachment_id, params.generation)?;
        if params.data_base64.len() > 4 * super::attachment_protocol::MAX_INPUT_BYTES.div_ceil(3) {
            return Err(error(
                "attachment_input_limit",
                "input exceeds 64 KiB decoded",
            ));
        }
        let bytes = STANDARD
            .decode(&params.data_base64)
            .map_err(|_| error("invalid_base64", "invalid input base64"))?;
        if bytes.len() > super::attachment_protocol::MAX_INPUT_BYTES {
            return Err(error(
                "attachment_input_limit",
                "input exceeds 64 KiB decoded",
            ));
        }
        let count = bytes.len();
        let record =
            super::attachment_protocol::encode_input(&super::attachment_protocol::InputRecord {
                version: super::attachment_protocol::VERSION,
                message: super::attachment_protocol::InputMessage::Input {
                    data_base64: params.data_base64,
                },
            })
            .map_err(|e| error("attachment_protocol", e.to_string()))?;
        let mut state = lock(&entry.shared);
        if state.info.phase != AttachmentPhase::Ready {
            return Err(error(
                "attachment_not_ready",
                "input requires a ready full-frame replay chain",
            ));
        }
        require_input_gate(&state)?;
        if state.pending_bytes + count > MAX_PENDING_BYTES
            || state.pending_messages >= MAX_PENDING_MESSAGES
        {
            return Err(error(
                "attachment_backpressure",
                "bounded local input queue is full; nothing accepted",
            ));
        }
        state.pending_bytes += count;
        state.pending_messages += 1;
        state.accepted_input = true;
        let epoch = state.input_epoch;
        state.input.push_back(Input {
            record,
            count,
            epoch,
        });
        Ok(ResponseResult::AttachmentWritten {
            attachment_id: params.attachment_id,
            generation: params.generation,
            accepted_bytes: count as u32,
        })
    }
    pub(crate) fn resize(&self, params: AttachmentResizeParams) -> Outcome<AttachmentInfo> {
        let requested = geometry(params.cols, params.rows)?;
        let entry = self.entry(&params.attachment_id, params.generation)?;
        let mut state = lock(&entry.shared);
        if entry.worker.is_none() || state.info.phase == AttachmentPhase::Closing {
            return Err(error(
                "attachment_not_active",
                "attachment is closing or terminal",
            ));
        }
        if state.info.requested_geometry != requested {
            state.info.requested_geometry = requested;
            state.revision();
            state.metadata_changed();
        }
        state.resize = Some(requested);
        Ok(state.info.clone())
    }
    pub(crate) fn read(&self, params: AttachmentReadParams) -> Outcome<ResponseResult> {
        let entry = self.entry(&params.attachment_id, params.generation)?;
        if !(1024..=4 * 1024 * 1024).contains(&params.max_bytes) {
            return Err(error(
                "invalid_read_budget",
                "max_bytes must be 1024..=4194304",
            ));
        }
        let state = lock(&entry.shared);
        let first = state.frames.front().map(|frame| frame.cursor);
        let last = state.frames.back().map(|frame| frame.cursor);
        let reset_required = params.after_cursor.is_some_and(|cursor| {
            first.is_none_or(|first| cursor < first) || last.is_some_and(|last| cursor > last)
        });
        let after = if reset_required {
            None
        } else {
            params.after_cursor
        };
        let mut frames = Vec::new();
        let mut size = 2; // JSON array brackets and separators count against the frame budget.
        for frame in state
            .frames
            .iter()
            .filter(|frame| after.is_none_or(|after| frame.cursor > after))
        {
            let required = serde_json::to_vec(frame)
                .map_err(|e| error("attachment_serialization", e.to_string()))?
                .len()
                + usize::from(!frames.is_empty());
            if size + required > params.max_bytes as usize {
                if frames.is_empty() {
                    return Err(error(
                        "attachment_read_budget",
                        format!(
                            "complete next frame requires max_bytes of at least {}",
                            size + required
                        ),
                    ));
                }
                break;
            }
            size += required;
            frames.push(frame.clone());
        }
        let next_cursor = frames.last().map(|frame| frame.cursor).or(after);
        Ok(ResponseResult::AttachmentRead {
            attachment: state.info.clone(),
            frames,
            next_cursor,
            reset_required,
        })
    }

    /// No request path waits for a live worker. Terminal phases follow cleanup and join.
    pub(crate) fn poll(&mut self) {
        let now = Instant::now();
        for entry in &mut self.entries {
            if entry.worker.as_ref().is_some_and(JoinHandle::is_finished) {
                entry.cancel.store(true, Ordering::Release);
                lock(&entry.shared).phase(AttachmentPhase::Closing);
            }
            if entry.control.as_ref().is_some_and(JoinHandle::is_finished)
                && !entry.cancel.swap(true, Ordering::AcqRel)
            {
                let mut state = lock(&entry.shared);
                state.info.error = Some(error(
                    "attachment_control_failed",
                    "control worker ended unexpectedly",
                ));
                state.phase(AttachmentPhase::Closing);
                state.metadata_changed();
            }
            if entry.worker.as_ref().is_some_and(JoinHandle::is_finished)
                && entry.control.as_ref().is_none_or(JoinHandle::is_finished)
            {
                if let Some(control) = entry.control.take() {
                    let _ = control.join();
                }
                let Some(handle) = entry.worker.take() else {
                    continue;
                };
                let outcome = handle.join().unwrap_or_else(|_| {
                    Err(error(
                        "attachment_worker_failed",
                        "attachment worker panicked",
                    ))
                });
                let mut state = lock(&entry.shared);
                state.clear_cache();
                state.input.clear();
                state.pending_bytes = 0;
                state.pending_messages = 0;
                state.resize = None;
                state.release = false;
                state.refreshing = false;
                state.refresh_requested = false;
                state.pending_focus = None;
                for status in &mut state.focus {
                    if matches!(
                        status.state,
                        AttachmentFocusState::Queued | AttachmentFocusState::Running
                    ) {
                        status.state = AttachmentFocusState::Failed;
                        status.error =
                            Some(error("attachment_closed", "attachment control cancelled"));
                    }
                }
                state.trim_focus();
                match outcome {
                    Ok(()) => {
                        state.info.phase = if state.info.error.is_some() {
                            AttachmentPhase::Failed
                        } else {
                            AttachmentPhase::Closed
                        };
                    }
                    Err(e) => {
                        state.info.phase = AttachmentPhase::Failed;
                        if state.inventory_error.is_none() {
                            state.inventory_error = Some(e.clone());
                        }
                        state.info.error = Some(e);
                    }
                }
                state.revision();
                state.metadata_changed();
                release_claims(&self.claims, &state.info.attachment_id);
                entry.terminal_at = Some(now);
            }
        }
        let retained = self.entries.len();
        self.entries.retain(|entry| {
            entry
                .terminal_at
                .is_none_or(|at| now.duration_since(at) < RETENTION)
        });
        while self
            .entries
            .iter()
            .filter(|entry| entry.terminal_at.is_some())
            .count()
            > MAX_TERMINAL
        {
            if let Some(index) = self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| entry.terminal_at.map(|at| (index, at)))
                .min_by_key(|(_, at)| *at)
                .map(|(index, _)| index)
            {
                self.entries.remove(index);
            }
        }
        if self.entries.len() != retained {
            self.wake.metadata_changed();
        }
    }
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if self.entries.iter().any(|entry| entry.worker.is_some()) {
            return Some(now + Duration::from_millis(20));
        }
        self.entries
            .iter()
            .filter_map(|entry| entry.terminal_at.map(|at| at + RETENTION))
            .min()
    }
}

fn require_control(state: &Shared) -> Outcome<()> {
    if state
        .runtime
        .as_ref()
        .and_then(|r| r.attachment_control.as_ref())
        .is_none_or(|cap| cap.version != ATTACHMENT_CONTROL_VERSION)
    {
        return Err(error(
            "attachment_unsupported",
            "peer requires attachment_control version 1",
        ));
    }
    if state.info.phase != AttachmentPhase::Ready {
        return Err(error(
            "attachment_not_ready",
            "input requires a ready attachment",
        ));
    }
    Ok(())
}

fn require_input_gate(state: &Shared) -> Outcome<()> {
    if state.input_gate_closed {
        return Err(error(
            "attachment_input_fenced",
            "input is closed during checked focus",
        ));
    }
    Ok(())
}

fn written(target: &AttachmentTarget, count: usize) -> ResponseResult {
    ResponseResult::AttachmentWritten {
        attachment_id: target.attachment_id.clone(),
        generation: target.generation,
        accepted_bytes: count as u32,
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        for entry in &self.entries {
            entry.cancel.store(true, Ordering::Release);
        }
        for entry in &mut self.entries {
            if let Some(handle) = entry.control.take() {
                let _ = handle.join();
            }
            if let Some(handle) = entry.worker.take() {
                let _ = handle.join();
            }
        }
    }
}

fn claim(claims: &Claims, owner: &str, id: &str) -> Outcome<()> {
    let mut claims = claims.lock().unwrap_or_else(|p| p.into_inner());
    if claims.get(owner).is_some_and(|existing| existing != id) {
        return Err(error(
            "attachment_already_open",
            "an attachment to this owner is already active",
        ));
    }
    claims.insert(owner.to_owned(), id.to_owned());
    Ok(())
}

fn release_claims(claims: &Claims, id: &str) {
    claims
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|_, claimed| claimed != id);
}
