//! App-owned presentation transports. Nothing here owns a pane or persists a connection.
#[cfg(test)]
mod tests;
mod worker;

use std::collections::VecDeque;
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
    info: AttachmentInfo,
    frames: VecDeque<AttachmentFrame>,
    cache_bytes: usize,
    next_cursor: u64,
    input: VecDeque<(Vec<u8>, usize)>,
    // Includes the worker's current partially written record, not just the mailbox.
    pending_bytes: usize,
    pending_messages: usize,
    resize: Option<AttachmentGeometry>,
}
impl Shared {
    fn revision(&mut self) {
        self.info.status_revision += 1;
    }
    fn clear_cache(&mut self) {
        self.frames.clear();
        self.cache_bytes = 0;
        self.info.cache_valid = false;
        self.info.first_cursor = None;
        self.info.last_cursor = None;
    }
    fn phase(&mut self, phase: AttachmentPhase) {
        // Cancellation is authoritative even if a receipt/frame races with close.
        if self.info.phase != AttachmentPhase::Closing {
            self.info.phase = phase;
            self.revision();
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
    dirty: Arc<AtomicBool>,
    notify: Arc<Notify>,
}
impl Wake {
    fn signal(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
        }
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
    shared: Arc<Mutex<Shared>>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Outcome<()>>>,
    terminal_at: Option<Instant>,
}

pub(crate) struct Manager {
    parent_incarnation: String,
    entries: Vec<Entry>,
    generation: u64,
    wake: Wake,
    #[cfg(test)]
    ssh_program: Option<std::path::PathBuf>,
}
impl Manager {
    pub(crate) fn new(
        parent_incarnation: String,
        dirty: Arc<AtomicBool>,
        notify: Arc<Notify>,
    ) -> Self {
        Self {
            parent_incarnation,
            entries: Vec::new(),
            generation: 0,
            wake: Wake { dirty, notify },
            #[cfg(test)]
            ssh_program: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_ssh_program(&mut self, program: std::path::PathBuf) {
        self.ssh_program = Some(program);
    }

    pub(crate) fn open(&mut self, params: AttachmentOpenParams) -> Outcome<AttachmentInfo> {
        self.poll();
        let requested = geometry(params.cols, params.rows)?;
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
        let endpoint = Endpoint::new(
            params.target.clone(),
            params.session.clone(),
            params.binary.clone(),
        )
        .map_err(|e| error(e.code, e.message))?;
        #[cfg(test)]
        let endpoint = if let Some(program) = &self.ssh_program {
            endpoint.with_ssh_program(program.clone())
        } else {
            endpoint
        };
        if self.entries.iter().any(|entry| {
            entry.worker.is_some() && lock(&entry.shared).info.expected_incarnation == *expected
        }) {
            return Err(error(
                "attachment_already_open",
                "an attachment to this expected owner is already active",
            ));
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
            info: info.clone(),
            frames: VecDeque::new(),
            cache_bytes: 0,
            next_cursor: 1,
            input: VecDeque::new(),
            pending_bytes: 0,
            pending_messages: 0,
            resize: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_shared = shared.clone();
        let worker_cancel = cancel.clone();
        let wake = self.wake.clone();
        let handle = std::thread::Builder::new()
            .name("attachment".into())
            .spawn(move || {
                let outcome = worker::run(endpoint, params, worker_shared, &worker_cancel, &wake);
                wake.signal();
                outcome
            })
            .map_err(|e| error("attachment_spawn_failed", e.to_string()))?;
        self.entries.push(Entry {
            shared,
            cancel,
            worker: Some(handle),
            terminal_at: None,
        });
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
    pub(crate) fn close(&self, target: &AttachmentTarget) -> Outcome<AttachmentInfo> {
        let entry = self.entry(&target.attachment_id, target.generation)?;
        entry.cancel.store(true, Ordering::Release);
        let mut state = lock(&entry.shared);
        if entry.worker.is_some() && state.info.phase != AttachmentPhase::Closing {
            state.info.phase = AttachmentPhase::Closing;
            state.revision();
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
        state.input.push_back((record, count));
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
        state.info.requested_geometry = requested;
        state.resize = Some(requested);
        state.revision();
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
                match outcome {
                    Ok(()) => {
                        state.info.phase = AttachmentPhase::Closed;
                        state.info.error = None;
                    }
                    Err(e) => {
                        state.info.phase = AttachmentPhase::Failed;
                        state.info.error = Some(e);
                    }
                }
                state.revision();
                entry.terminal_at = Some(now);
            }
        }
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
impl Drop for Manager {
    fn drop(&mut self) {
        for entry in &self.entries {
            entry.cancel.store(true, Ordering::Release);
        }
        for entry in &mut self.entries {
            if let Some(handle) = entry.worker.take() {
                let _ = handle.join();
            }
        }
    }
}
