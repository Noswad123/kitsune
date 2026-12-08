use std::{
    collections::VecDeque,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use tokio::sync::mpsc::{self, error::TryRecvError as DataTryRecvError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tracing::{debug, warn};

use crate::pty::fd;

// Actor handle methods must call wake_actor() after queuing work. The idle
// timeout is only a fallback for missed wakes; PTY and wake readiness drive
// normal responsiveness.
const ACTOR_IDLE_POLL_MS: i32 = 1000;
const ACTOR_COMMAND_BUFFER: usize = 1024;
// Reservations follow writes through the channel, pending deque, and resize slot.
const INPUT_BYTE_BUDGET: usize = 1024 * 1024;
const INPUT_ENTRY_BUDGET: usize = 1024;
const COMMANDS_PER_TURN: usize = 64;
const WRITE_STEPS_PER_TURN: usize = 64;
const WRITE_BYTES_PER_TURN: usize = 64 * 1024;
const HANDOFF_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorState {
    Running,
    Quiesced,
    Released,
}

pub(crate) struct PtyReadResult {
    pub terminal_responses: Vec<Bytes>,
}

impl PtyReadResult {
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            terminal_responses: Vec::new(),
        }
    }
}

type ReadCallback = Box<dyn FnMut(&[u8]) -> PtyReadResult + Send + 'static>;
type ReaderExitCallback = Box<dyn FnOnce() + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PtyResize {
    rows: u16,
    cols: u16,
    cell_width_px: u32,
    cell_height_px: u32,
}

struct PtyResizeRequest {
    resize: PtyResize,
    terminal_responses: Vec<PendingWrite>,
}

#[derive(Default)]
struct SharedPtyControls {
    resize: Option<PtyResizeRequest>,
    nudge: Option<PtyResize>,
}

pub(crate) struct PtyIoActorConfig {
    pub pane_id: u32,
    pub master_fd: OwnedFd,
    pub initially_quiesced: bool,
    pub on_read: ReadCallback,
    pub on_reader_exit: Option<ReaderExitCallback>,
}

enum PtyIoDataCommand {
    #[cfg(test)]
    TestInput(Bytes),
    Reserved(PendingWrite),
    Tracked(PendingWrite),
}

struct PendingWrite {
    bytes: Bytes,
    tracked: Option<TrackedWrite>,
    _reservation: WriteReservation,
}

struct WriteReservation {
    _bytes: OwnedSemaphorePermit,
    _entry: OwnedSemaphorePermit,
}

#[derive(Debug)]
struct InputBudget {
    poisoned: AtomicBool,
    bytes: Arc<Semaphore>,
    entries: Arc<Semaphore>,
}

impl Default for InputBudget {
    fn default() -> Self {
        Self {
            poisoned: AtomicBool::new(false),
            bytes: Arc::new(Semaphore::new(INPUT_BYTE_BUDGET)),
            entries: Arc::new(Semaphore::new(INPUT_ENTRY_BUDGET)),
        }
    }
}

impl InputBudget {
    fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
        self.bytes.close();
        self.entries.close();
    }

    fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    fn try_reserve(&self, len: usize) -> Result<WriteReservation, TryAcquireError> {
        if len > INPUT_BYTE_BUDGET {
            return Err(TryAcquireError::NoPermits);
        }
        let entry = Arc::clone(&self.entries).try_acquire_owned()?;
        let bytes = Arc::clone(&self.bytes).try_acquire_many_owned(len as u32)?;
        Ok(WriteReservation {
            _bytes: bytes,
            _entry: entry,
        })
    }
}

struct TrackedWrite {
    deadline: Instant,
    reply: Option<std_mpsc::Sender<std::io::Result<()>>>,
    outstanding: Arc<AtomicBool>,
    input: Arc<InputBudget>,
    partial: bool,
}

impl TrackedWrite {
    fn complete(&mut self, result: std::io::Result<()>) {
        if let Some(reply) = self.reply.take() {
            if result.is_err() && self.partial {
                self.input.poison();
            }
            self.outstanding.store(false, Ordering::Release);
            let _ = reply.send(result);
        }
    }
}

impl Drop for TrackedWrite {
    fn drop(&mut self) {
        // Covers queued commands and pending writes on every actor exit path.
        self.complete(Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "tracked PTY write interrupted; completion unknown",
        )));
    }
}

enum PtyIoControlCommand {
    BeginHandoff(std_mpsc::Sender<std::io::Result<()>>),
    DuplicateForHandoff(std_mpsc::Sender<std::io::Result<RawFd>>),
    ForegroundProcessGroup(std_mpsc::Sender<Option<u32>>),
    RollbackHandoff(std_mpsc::Sender<std::io::Result<()>>),
    ReleaseAfterCommit(std_mpsc::Sender<std::io::Result<()>>),
    Shutdown,
}

#[derive(Clone)]
pub(crate) struct PtyIoActorHandle {
    data_tx: mpsc::Sender<PtyIoDataCommand>,
    control_tx: std_mpsc::Sender<PtyIoControlCommand>,
    wake: fd::WakeWriter,
    user_writes: Arc<Mutex<UserWriteGate>>,
    controls: Arc<Mutex<SharedPtyControls>>,
}

#[derive(Debug, Default)]
struct UserWriteGate {
    accepting: bool,
    tracked_outstanding: Arc<AtomicBool>,
    input: Arc<InputBudget>,
}

impl PtyIoActorHandle {
    pub(crate) async fn write_user_input(
        &self,
        bytes: Bytes,
    ) -> Result<(), mpsc::error::SendError<Bytes>> {
        let input = {
            let user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !user_writes.accepting
                || user_writes.input.is_poisoned()
                || bytes.len() > INPUT_BYTE_BUDGET
            {
                return Err(mpsc::error::SendError(bytes));
            }
            Arc::clone(&user_writes.input)
        };

        let entry = match Arc::clone(&input.entries).acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => return Err(mpsc::error::SendError(bytes)),
        };
        let byte_permit = match Arc::clone(&input.bytes)
            .acquire_many_owned(bytes.len() as u32)
            .await
        {
            Ok(permit) => permit,
            Err(_) => return Err(mpsc::error::SendError(bytes)),
        };

        let permit = match self.data_tx.reserve().await {
            Ok(permit) => permit,
            Err(_) => return Err(mpsc::error::SendError(bytes)),
        };

        let user_writes = self
            .user_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !user_writes.accepting || input.is_poisoned() {
            return Err(mpsc::error::SendError(bytes));
        }
        permit.send(PtyIoDataCommand::Reserved(PendingWrite {
            bytes,
            tracked: None,
            _reservation: WriteReservation {
                _bytes: byte_permit,
                _entry: entry,
            },
        }));
        self.wake_actor();
        Ok(())
    }

    pub(crate) fn try_write_user_input(
        &self,
        bytes: Bytes,
    ) -> Result<(), mpsc::error::TrySendError<Bytes>> {
        let user_writes = self
            .user_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !user_writes.accepting || user_writes.input.is_poisoned() {
            return Err(mpsc::error::TrySendError::Closed(bytes));
        }
        let reservation = user_writes
            .input
            .try_reserve(bytes.len())
            .map_err(|err| match err {
                TryAcquireError::Closed => mpsc::error::TrySendError::Closed(bytes.clone()),
                TryAcquireError::NoPermits => mpsc::error::TrySendError::Full(bytes.clone()),
            })?;
        let permit = self.data_tx.try_reserve().map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => mpsc::error::TrySendError::Full(bytes.clone()),
            mpsc::error::TrySendError::Closed(_) => {
                mpsc::error::TrySendError::Closed(bytes.clone())
            }
        })?;
        permit.send(PtyIoDataCommand::Reserved(PendingWrite {
            bytes,
            tracked: None,
            _reservation: reservation,
        }));
        self.wake_actor();
        Ok(())
    }

    pub(crate) fn try_write_tracked_input(
        &self,
        bytes: Bytes,
        deadline: Instant,
    ) -> Result<std_mpsc::Receiver<std::io::Result<()>>, mpsc::error::TrySendError<Bytes>> {
        let gate = self.user_writes.lock().unwrap_or_else(|p| p.into_inner());
        if !gate.accepting || gate.input.is_poisoned() {
            return Err(mpsc::error::TrySendError::Closed(bytes));
        }
        if gate.tracked_outstanding.load(Ordering::Acquire) {
            return Err(mpsc::error::TrySendError::Full(bytes));
        }
        let reservation = gate
            .input
            .try_reserve(bytes.len())
            .map_err(|err| match err {
                TryAcquireError::Closed => mpsc::error::TrySendError::Closed(bytes.clone()),
                TryAcquireError::NoPermits => mpsc::error::TrySendError::Full(bytes.clone()),
            })?;
        let permit = self.data_tx.try_reserve().map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => mpsc::error::TrySendError::Full(bytes.clone()),
            mpsc::error::TrySendError::Closed(_) => {
                mpsc::error::TrySendError::Closed(bytes.clone())
            }
        })?;
        let (reply, receipt) = std_mpsc::channel();
        gate.tracked_outstanding.store(true, Ordering::Release);
        permit.send(PtyIoDataCommand::Tracked(PendingWrite {
            bytes,
            tracked: Some(TrackedWrite {
                deadline,
                reply: Some(reply),
                outstanding: Arc::clone(&gate.tracked_outstanding),
                input: Arc::clone(&gate.input),
                partial: false,
            }),
            _reservation: reservation,
        }));
        self.wake_actor();
        Ok(receipt)
    }

    pub(crate) fn resize(
        &self,
        rows: u16,
        cols: u16,
        cell_width_px: u32,
        cell_height_px: u32,
        terminal_responses: Vec<Bytes>,
    ) {
        let input = Arc::clone(
            &self
                .user_writes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .input,
        );
        {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls.resize = None;
            let terminal_responses = reserve_responses(&input, terminal_responses);
            controls.resize = Some(PtyResizeRequest {
                resize: PtyResize {
                    rows,
                    cols,
                    cell_width_px,
                    cell_height_px,
                },
                terminal_responses,
            });
        }
        self.wake_actor();
    }

    pub(crate) fn nudge_child_redraw_after_handoff(
        &self,
        rows: u16,
        cols: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) {
        {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls.nudge = Some(PtyResize {
                rows,
                cols,
                cell_width_px,
                cell_height_px,
            });
        }
        self.wake_actor();
    }

    pub(crate) fn begin_handoff(&self, timeout: Duration) -> std::io::Result<()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if user_writes.input.is_poisoned() {
                return Err(poisoned_input_error());
            }
            user_writes.accepting = false;
            if self
                .control_tx
                .send(PtyIoControlCommand::BeginHandoff(reply_tx))
                .is_err()
            {
                user_writes.accepting = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "pty actor closed",
                ));
            }
            self.wake_actor();
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                let _ = self.rollback_handoff();
                Err(err)
            }
            Err(_) => {
                let _ = self.rollback_handoff();
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for PTY actor to quiesce",
                ))
            }
        }
    }

    pub(crate) fn duplicate_for_handoff(&self) -> std::io::Result<RawFd> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::DuplicateForHandoff(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY handoff duplicate",
            )
        })?
    }

    pub(crate) fn foreground_process_group_id(&self) -> Option<u32> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::ForegroundProcessGroup(reply_tx))
            .ok()?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).ok()?
    }

    pub(crate) fn rollback_handoff(&self) -> std::io::Result<()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::RollbackHandoff(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        let result = reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY handoff rollback",
            )
        })?;
        if result.is_ok() {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = true;
        }
        result
    }

    pub(crate) fn release_after_commit(&self) -> std::io::Result<()> {
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = false;
        }
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::ReleaseAfterCommit(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY actor release",
            )
        })?
    }

    pub(crate) fn shutdown(&self) {
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = false;
        }
        if self.control_tx.send(PtyIoControlCommand::Shutdown).is_ok() {
            self.wake_actor();
        }
    }

    fn wake_actor(&self) {
        if let Err(err) = self.wake.wake() {
            debug!(err = %err, "failed to wake PTY actor");
        }
    }
}

pub(crate) struct PtyIoActor;

impl PtyIoActor {
    pub(crate) fn spawn(config: PtyIoActorConfig) -> std::io::Result<PtyIoActorHandle> {
        Self::spawn_inner(config, None)
    }

    fn spawn_inner(
        config: PtyIoActorConfig,
        poll_observer: Option<std_mpsc::Sender<()>>,
    ) -> std::io::Result<PtyIoActorHandle> {
        fd::set_cloexec(config.master_fd.as_raw_fd())?;
        fd::set_nonblocking(config.master_fd.as_raw_fd())?;

        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (control_tx, control_rx) = std_mpsc::channel();
        let wake_pipe = fd::create_wake_pipe()?;
        let user_writes = Arc::new(Mutex::new(UserWriteGate {
            accepting: !config.initially_quiesced,
            ..UserWriteGate::default()
        }));
        let controls = Arc::new(Mutex::new(SharedPtyControls::default()));
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake: wake_pipe.writer,
            user_writes: Arc::clone(&user_writes),
            controls: Arc::clone(&controls),
        };

        let mut runner = PtyIoActorRunner {
            pane_id: config.pane_id,
            file: std::fs::File::from(config.master_fd),
            data_rx,
            control_rx,
            state: if config.initially_quiesced {
                ActorState::Quiesced
            } else {
                ActorState::Running
            },
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            wake_read_fd: wake_pipe.read_fd,
            controls,
            on_read: config.on_read,
            on_reader_exit: config.on_reader_exit,
            poll_observer,
            input: Arc::clone(&user_writes.lock().unwrap_or_else(|p| p.into_inner()).input),
            work_remaining: false,
            handoff_in_progress: false,
        };
        std::thread::Builder::new()
            .name(format!("kitsune-pty-{}", config.pane_id))
            .spawn(move || runner.run())
            .map_err(|err| std::io::Error::other(err.to_string()))?;

        Ok(handle)
    }

    #[cfg(test)]
    fn spawn_with_poll_observer(
        config: PtyIoActorConfig,
        poll_observer: std_mpsc::Sender<()>,
    ) -> std::io::Result<PtyIoActorHandle> {
        Self::spawn_inner(config, Some(poll_observer))
    }
}

struct PtyIoActorRunner {
    pane_id: u32,
    file: std::fs::File,
    data_rx: mpsc::Receiver<PtyIoDataCommand>,
    control_rx: std_mpsc::Receiver<PtyIoControlCommand>,
    state: ActorState,
    pending_writes: VecDeque<PendingWrite>,
    current_write_offset: usize,
    wake_read_fd: OwnedFd,
    controls: Arc<Mutex<SharedPtyControls>>,
    on_read: ReadCallback,
    on_reader_exit: Option<ReaderExitCallback>,
    poll_observer: Option<std_mpsc::Sender<()>>,
    input: Arc<InputBudget>,
    work_remaining: bool,
    handoff_in_progress: bool,
}

impl PtyIoActorRunner {
    #[cfg(test)]
    fn enqueue_write(&mut self, bytes: Bytes) {
        if !bytes.is_empty() && !self.input.is_poisoned() {
            let reservation = match self.input.try_reserve(bytes.len()) {
                Ok(reservation) => reservation,
                Err(_) => {
                    self.input.poison();
                    return;
                }
            };
            self.pending_writes.push_back(PendingWrite {
                bytes,
                tracked: None,
                _reservation: reservation,
            });
        }
    }

    fn run(&mut self) {
        let mut should_exit = false;
        while !should_exit {
            self.work_remaining = false;
            self.cancel_tracked_writes(Some(Instant::now()));
            should_exit = self.drain_commands();
            if should_exit || self.state == ActorState::Released {
                break;
            }

            self.apply_pending_controls();

            if !self.pending_writes.is_empty() {
                self.flush_pending_writes_once();
            }

            if let Some(poll_observer) = &self.poll_observer {
                let _ = poll_observer.send(());
            }

            match fd::poll_pty_and_wake(
                self.file.as_raw_fd(),
                self.wake_read_fd.as_raw_fd(),
                self.state == ActorState::Running,
                !self.pending_writes.is_empty(),
                self.write_poll_timeout(),
            ) {
                Ok(readiness) => {
                    if readiness.wake_ready {
                        if let Err(err) = drain_wake_once(self.wake_read_fd.as_raw_fd()) {
                            debug!(pane = self.pane_id, err = %err, "PTY actor wake drain failed");
                            break;
                        }
                    }
                    if self.state == ActorState::Running
                        && readiness.pty_read_ready
                        && !self.read_once()
                    {
                        break;
                    }
                }
                Err(err) => {
                    debug!(pane = self.pane_id, err = %err, "PTY actor poll failed");
                    break;
                }
            }
        }

        self.cancel_tracked_writes(None);
        self.data_rx.close();
        while let Ok(command) = self.data_rx.try_recv() {
            drop(command);
        }
        self.pending_writes.clear();
        self.current_write_offset = 0;
        if let Some(on_reader_exit) = self.on_reader_exit.take() {
            on_reader_exit();
        }
        debug!(pane = self.pane_id, "PTY actor exiting");
    }

    fn drain_commands(&mut self) -> bool {
        if self.drain_control_commands() {
            return true;
        }
        self.drain_data_commands()
    }

    fn drain_control_commands(&mut self) -> bool {
        let mut should_exit = false;
        for _ in 0..COMMANDS_PER_TURN {
            match self.control_rx.try_recv() {
                Ok(command) => {
                    if self.handle_control_command(command) {
                        should_exit = true;
                        break;
                    }
                }
                Err(std_mpsc::TryRecvError::Empty) => return should_exit,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    should_exit = true;
                    break;
                }
            }
        }
        self.work_remaining = true;
        should_exit
    }

    fn drain_data_commands(&mut self) -> bool {
        let mut should_exit = false;
        for _ in 0..COMMANDS_PER_TURN {
            match self.data_rx.try_recv() {
                Ok(command) => {
                    if self.handle_data_command(command) {
                        should_exit = true;
                        break;
                    }
                }
                Err(DataTryRecvError::Empty) => break,
                Err(DataTryRecvError::Disconnected) => {
                    should_exit = true;
                    break;
                }
            }
        }
        self.work_remaining |= !self.data_rx.is_empty();
        should_exit
    }

    fn handle_data_command(&mut self, command: PtyIoDataCommand) -> bool {
        match command {
            #[cfg(test)]
            PtyIoDataCommand::TestInput(bytes) => {
                if self.state == ActorState::Running {
                    self.enqueue_write(bytes);
                }
            }
            PtyIoDataCommand::Reserved(write) | PtyIoDataCommand::Tracked(write) => {
                if self.state == ActorState::Running
                    && !self.input.is_poisoned()
                    && (!write.bytes.is_empty() || write.tracked.is_some())
                {
                    self.pending_writes.push_back(write);
                }
            }
        }
        false
    }

    fn handle_control_command(&mut self, command: PtyIoControlCommand) -> bool {
        match command {
            PtyIoControlCommand::BeginHandoff(reply) => {
                let result = self.begin_handoff();
                let _ = reply.send(result);
            }
            PtyIoControlCommand::DuplicateForHandoff(reply) => {
                let result = if self.input.is_poisoned() {
                    Err(poisoned_input_error())
                } else if self.state == ActorState::Quiesced {
                    fd::duplicate_cloexec_fd(self.file.as_raw_fd())
                } else {
                    Err(std::io::Error::other(
                        "PTY actor must be quiesced before handoff duplication",
                    ))
                };
                let _ = reply.send(result);
            }
            PtyIoControlCommand::ForegroundProcessGroup(reply) => {
                let result =
                    crate::platform::foreground_process_group_id_for_tty_fd(self.file.as_raw_fd());
                let _ = reply.send(result);
            }
            PtyIoControlCommand::RollbackHandoff(reply) => {
                let result = if self.input.is_poisoned() {
                    Err(poisoned_input_error())
                } else if self.state == ActorState::Released {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "PTY actor was released before handoff rollback",
                    ))
                } else {
                    self.handoff_in_progress = false;
                    self.state = ActorState::Running;
                    Ok(())
                };
                let _ = reply.send(result);
            }
            PtyIoControlCommand::ReleaseAfterCommit(reply) => {
                self.state = ActorState::Released;
                self.cancel_tracked_writes(None);
                self.pending_writes.clear();
                let result = if self.input.is_poisoned() {
                    Err(poisoned_input_error())
                } else {
                    Ok(())
                };
                let _ = reply.send(result);
                return true;
            }
            PtyIoControlCommand::Shutdown => return true,
        }
        false
    }

    fn begin_handoff(&mut self) -> std::io::Result<()> {
        if self.handoff_in_progress {
            return Err(std::io::Error::other("PTY handoff is already in progress"));
        }
        self.handoff_in_progress = true;
        let result = self.drain_for_handoff();
        self.handoff_in_progress = false;
        result
    }

    fn drain_for_handoff(&mut self) -> std::io::Result<()> {
        self.cancel_tracked_writes(None);
        if self.input.is_poisoned() {
            return Err(poisoned_input_error());
        }
        if self.state == ActorState::Released {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "PTY actor was released before handoff quiesce",
            ));
        }
        let deadline = Instant::now() + HANDOFF_DRAIN_TIMEOUT;
        loop {
            self.work_remaining = false;
            if self.drain_control_commands() {
                self.state = ActorState::Released;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "PTY handoff interrupted by actor exit",
                ));
            }
            if !self.handoff_in_progress {
                return Err(std::io::Error::other(
                    "PTY handoff rolled back while draining",
                ));
            }
            self.drain_pre_quiesce_commands();
            self.apply_pending_controls();
            self.flush_pending_writes_once();
            if self.input.is_poisoned() {
                return Err(poisoned_input_error());
            }
            if self.pending_writes.is_empty() && self.data_rx.is_empty() {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out draining PTY writes before handoff",
                ));
            }
            let timeout_ms = if self.data_rx.is_empty() && !self.work_remaining {
                remaining.as_millis().min(i32::MAX as u128) as i32
            } else {
                0
            };
            let readiness = fd::poll_pty_and_wake(
                self.file.as_raw_fd(),
                self.wake_read_fd.as_raw_fd(),
                true,
                true,
                timeout_ms,
            )?;
            if readiness.wake_ready {
                drain_wake_once(self.wake_read_fd.as_raw_fd())?;
            }
            if readiness.pty_read_ready && !self.read_once() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "PTY closed while draining writes before handoff",
                ));
            }
        }
        self.state = ActorState::Quiesced;
        Ok(())
    }

    fn drain_pre_quiesce_commands(&mut self) {
        for _ in 0..COMMANDS_PER_TURN {
            let Ok(command) = self.data_rx.try_recv() else {
                break;
            };
            match command {
                #[cfg(test)]
                PtyIoDataCommand::TestInput(bytes) if self.state != ActorState::Released => {
                    self.enqueue_write(bytes);
                }
                PtyIoDataCommand::Reserved(write)
                    if self.state != ActorState::Released && !self.input.is_poisoned() =>
                {
                    self.pending_writes.push_back(write);
                }
                _ => {}
            }
        }
    }

    fn apply_pending_controls(&mut self) {
        let (resize, nudge) = {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (controls.resize.take(), controls.nudge.take())
        };
        if self.state == ActorState::Released {
            return;
        }
        if let Some(request) = resize {
            self.resize(request.resize);
            if !self.input.is_poisoned() {
                self.pending_writes.extend(request.terminal_responses);
            }
        }
        if let Some(nudge) = nudge {
            self.nudge(nudge);
        }
    }

    fn read_once(&mut self) -> bool {
        let mut buf = [0u8; 8192];
        match self.file.read(&mut buf) {
            Ok(0) => false,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => true,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => true,
            Err(err) => {
                debug!(pane = self.pane_id, err = %err, "PTY actor read failed");
                false
            }
            Ok(n) => {
                let result = (self.on_read)(&buf[..n]);
                self.enqueue_terminal_responses(result.terminal_responses);
                true
            }
        }
    }

    fn enqueue_terminal_responses(&mut self, terminal_responses: Vec<Bytes>) {
        if self.state == ActorState::Released {
            return;
        }
        self.pending_writes
            .extend(reserve_responses(&self.input, terminal_responses));
    }

    fn flush_pending_writes_once(&mut self) {
        if let Err(err) = flush_writes(
            &mut self.file,
            &mut self.pending_writes,
            &mut self.current_write_offset,
            &self.input,
        ) {
            warn!(pane = self.pane_id, err = %err, "PTY actor write failed");
        }
    }

    fn cancel_tracked_writes(&mut self, expired_at: Option<Instant>) {
        cancel_tracked_writes(
            &mut self.pending_writes,
            &mut self.current_write_offset,
            expired_at,
            &self.input,
        );
    }

    fn write_poll_timeout(&self) -> i32 {
        if self.work_remaining || !self.data_rx.is_empty() {
            return 0;
        }
        self.pending_writes
            .iter()
            .filter_map(|write| write.tracked.as_ref())
            .map(|tracked| {
                // Round up so sub-millisecond deadlines do not spin the actor.
                tracked
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .saturating_add(1)
                    .min(ACTOR_IDLE_POLL_MS as u128) as i32
            })
            .min()
            .unwrap_or(ACTOR_IDLE_POLL_MS)
    }

    fn resize(&self, resize: PtyResize) {
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            resize.rows,
            resize.cols,
            resize.cell_width_px,
            resize.cell_height_px,
        ));
    }

    fn nudge(&mut self, resize: PtyResize) {
        if self.state == ActorState::Released {
            return;
        }
        let nudge = if resize.rows > 2 {
            (
                resize.rows - 1,
                resize.cols,
                resize.cell_width_px,
                resize.cell_height_px,
            )
        } else {
            (
                resize.rows,
                resize.cols.saturating_sub(1).max(4),
                resize.cell_width_px,
                resize.cell_height_px,
            )
        };
        if nudge
            == (
                resize.rows,
                resize.cols,
                resize.cell_width_px,
                resize.cell_height_px,
            )
        {
            return;
        }
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            nudge.0,
            nudge.1,
            nudge.2,
            nudge.3,
        ));
        std::thread::sleep(Duration::from_millis(30));
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            resize.rows,
            resize.cols,
            resize.cell_width_px,
            resize.cell_height_px,
        ));
    }

    fn log_resize_result(&self, result: std::io::Result<()>) {
        if let Err(err) = result {
            debug!(pane = self.pane_id, err = %err, "PTY resize failed");
        }
    }
}

fn drain_wake_once(wake_fd: RawFd) -> std::io::Result<()> {
    let mut buf = [0u8; 64];
    // One nonblocking read per turn: continuous wakes must not starve PTY work.
    let read = unsafe { libc::read(wake_fd, buf.as_mut_ptr().cast(), buf.len()) };
    if read >= 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
    ) {
        Ok(())
    } else {
        Err(err)
    }
}

fn poisoned_input_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "PTY input is poisoned; restart the terminal with a fresh PTY/process session",
    )
}

fn reserve_responses(input: &InputBudget, responses: Vec<Bytes>) -> Vec<PendingWrite> {
    if input.is_poisoned() {
        return Vec::new();
    }
    if responses.len() > INPUT_ENTRY_BUDGET {
        input.poison();
        return Vec::new();
    }
    let mut writes = Vec::new();
    for bytes in responses {
        if bytes.is_empty() {
            continue;
        }
        let reservation = match input.try_reserve(bytes.len()) {
            Ok(reservation) => reservation,
            Err(_) => {
                // Internal responses cannot wait or silently truncate a protocol sequence.
                input.poison();
                return Vec::new();
            }
        };
        writes.push(PendingWrite {
            bytes,
            tracked: None,
            _reservation: reservation,
        });
    }
    writes
}

fn cancel_tracked_writes(
    pending: &mut VecDeque<PendingWrite>,
    offset: &mut usize,
    expired_at: Option<Instant>,
    input: &InputBudget,
) {
    let mut index = 0;
    pending.retain_mut(|write| {
        let cancel = write
            .tracked
            .as_ref()
            .is_some_and(|tracked| expired_at.is_none_or(|now| now >= tracked.deadline));
        if cancel {
            if index == 0 {
                // Never replay a partially written batch after failure.
                *offset = 0;
            }
            if let Some(tracked) = &mut write.tracked {
                let kind = if expired_at.is_some() {
                    std::io::ErrorKind::TimedOut
                } else {
                    std::io::ErrorKind::BrokenPipe
                };
                tracked.complete(Err(std::io::Error::new(
                    kind,
                    "tracked PTY write interrupted; completion unknown",
                )));
            }
        }
        index += 1;
        !cancel
    });
    if input.is_poisoned() {
        pending.clear();
        *offset = 0;
    }
}

fn flush_writes(
    writer: &mut impl Write,
    pending: &mut VecDeque<PendingWrite>,
    offset: &mut usize,
    input: &InputBudget,
) -> std::io::Result<()> {
    cancel_tracked_writes(pending, offset, Some(Instant::now()), input);
    let mut byte_budget = WRITE_BYTES_PER_TURN;
    for _ in 0..WRITE_STEPS_PER_TURN {
        if input.is_poisoned() {
            cancel_tracked_writes(pending, offset, None, input);
            break;
        }
        if byte_budget == 0 {
            break;
        }
        let Some(write) = pending.front_mut() else {
            break;
        };
        if write
            .tracked
            .as_ref()
            .is_some_and(|tracked| Instant::now() >= tracked.deadline)
        {
            cancel_tracked_writes(pending, offset, Some(Instant::now()), input);
            continue;
        }
        if *offset == write.bytes.len() {
            if let Some(tracked) = &mut write.tracked {
                tracked.complete(Ok(()));
            }
            pending.pop_front();
            *offset = 0;
            continue;
        }
        let end = write.bytes.len().min(*offset + byte_budget);
        match writer.write(&write.bytes[*offset..end]) {
            Ok(0) => {
                input.poison();
                for write in pending.iter_mut() {
                    if let Some(tracked) = &mut write.tracked {
                        tracked.complete(Err(std::io::Error::new(
                            std::io::ErrorKind::WriteZero,
                            "PTY write returned zero; completion unknown",
                        )));
                    }
                }
                cancel_tracked_writes(pending, offset, None, input);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "PTY write returned zero",
                ));
            }
            Ok(written) => {
                *offset += written;
                byte_budget -= written;
                if let Some(tracked) = &mut write.tracked {
                    tracked.partial = *offset > 0 && *offset < write.bytes.len();
                }
                if *offset == write.bytes.len() {
                    if let Some(tracked) = &mut write.tracked {
                        let result =
                            if Instant::now() >= tracked.deadline {
                                Err(std::io::Error::new(std::io::ErrorKind::TimedOut,
                                "tracked PTY write completed after deadline; completion unknown"))
                            } else {
                                Ok(())
                            };
                        tracked.complete(result);
                    }
                    pending.pop_front();
                    *offset = 0;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                cancel_tracked_writes(pending, offset, Some(Instant::now()), input);
                return Ok(());
            }
            Err(err) => {
                input.poison();
                for write in pending.iter_mut() {
                    if let Some(tracked) = &mut write.tracked {
                        tracked.complete(Err(std::io::Error::new(err.kind(), err.to_string())));
                    }
                }
                pending.clear();
                *offset = 0;
                return Err(err);
            }
        }
    }
    let _ = writer.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd, IntoRawFd},
        os::unix::net::UnixStream,
    };

    fn test_wake_pair() -> (fd::WakeWriter, OwnedFd) {
        let pipe = fd::create_wake_pipe().expect("wake pipe");
        (pipe.writer, pipe.read_fd)
    }

    fn actor_with_socket_pair(
        initially_quiesced: bool,
    ) -> (PtyIoActorHandle, UnixStream, std_mpsc::Receiver<Bytes>) {
        actor_with_socket_pair_and_poll_observer(initially_quiesced, None)
    }

    fn actor_with_socket_pair_and_poll_observer(
        initially_quiesced: bool,
        poll_observer: Option<std_mpsc::Sender<()>>,
    ) -> (PtyIoActorHandle, UnixStream, std_mpsc::Receiver<Bytes>) {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (read_tx, read_rx) = std_mpsc::channel();
        let config = PtyIoActorConfig {
            pane_id: 1,
            master_fd: owned,
            initially_quiesced,
            on_read: Box::new(move |bytes| {
                read_tx
                    .send(Bytes::copy_from_slice(bytes))
                    .expect("read callback receiver alive");
                PtyReadResult::empty()
            }),
            on_reader_exit: None,
        };
        let handle = if let Some(poll_observer) = poll_observer {
            PtyIoActor::spawn_with_poll_observer(config, poll_observer)
        } else {
            PtyIoActor::spawn(config)
        }
        .expect("actor spawn");
        (handle, peer, read_rx)
    }

    fn actor_runner_for_unit_test() -> (PtyIoActorRunner, UnixStream) {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (_data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (_control_tx, control_rx) = std_mpsc::channel();
        let wake_pipe = fd::create_wake_pipe().expect("wake pipe");
        let runner = PtyIoActorRunner {
            pane_id: 1,
            file: std::fs::File::from(owned),
            data_rx,
            control_rx,
            state: ActorState::Running,
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            wake_read_fd: wake_pipe.read_fd,
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            on_read: Box::new(|_| PtyReadResult::empty()),
            on_reader_exit: None,
            poll_observer: None,
            input: Arc::new(InputBudget::default()),
            work_remaining: false,
            handoff_in_progress: false,
        };
        (runner, peer)
    }

    fn tracked_test_actor(capacity: usize) -> (PtyIoActorHandle, PtyIoActorRunner, UnixStream) {
        let (mut runner, peer) = actor_runner_for_unit_test();
        let (data_tx, data_rx) = mpsc::channel(capacity);
        let (control_tx, control_rx) = std_mpsc::channel();
        let (wake, wake_read_fd) = test_wake_pair();
        runner.data_rx = data_rx;
        runner.control_rx = control_rx;
        runner.wake_read_fd = wake_read_fd;
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate {
                accepting: true,
                input: Arc::clone(&runner.input),
                ..UserWriteGate::default()
            })),
            controls: Arc::clone(&runner.controls),
        };
        (handle, runner, peer)
    }

    #[derive(Default)]
    struct ScriptedWriter {
        steps: VecDeque<std::io::Result<usize>>,
        written: Vec<u8>,
        forward: Option<std::fs::File>,
    }

    impl Write for ScriptedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let count = self.steps.pop_front().unwrap_or(Ok(bytes.len()))?;
            assert!(count <= bytes.len());
            if let Some(file) = &mut self.forward {
                file.write_all(&bytes[..count])?;
            }
            self.written.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn scripted_flush(
        runner: &mut PtyIoActorRunner,
        writer: &mut ScriptedWriter,
    ) -> std::io::Result<()> {
        flush_writes(
            writer,
            &mut runner.pending_writes,
            &mut runner.current_write_offset,
            &runner.input,
        )
    }

    #[test]
    fn tracked_write_keeps_fifo_offsets_and_receipts_until_physically_written() {
        let (handle, mut runner, _peer) = tracked_test_actor(4);
        handle
            .try_write_user_input(Bytes::from_static(b"press"))
            .expect("press");
        let receipt = handle
            .try_write_tracked_input(
                Bytes::from_static(b"release"),
                Instant::now() + Duration::from_secs(10),
            )
            .expect("release admitted");
        handle
            .try_write_user_input(Bytes::from_static(b"later"))
            .expect("later");
        assert!(matches!(
            handle.try_write_tracked_input(Bytes::new(), Instant::now()),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        runner.drain_data_commands();
        let mut writer = ScriptedWriter {
            steps: VecDeque::from([Ok(5), Ok(2), Err(std::io::ErrorKind::WouldBlock.into())]),
            ..ScriptedWriter::default()
        };
        scripted_flush(&mut runner, &mut writer).expect("partial write");
        assert_eq!(writer.written, b"pressre");
        assert_eq!(runner.current_write_offset, 2);
        assert!(matches!(
            receipt.try_recv(),
            Err(std_mpsc::TryRecvError::Empty)
        ));
        writer
            .steps
            .push_back(Err(std::io::ErrorKind::Interrupted.into()));
        scripted_flush(&mut runner, &mut writer).expect("interrupted write");
        assert_eq!(runner.current_write_offset, 2);
        scripted_flush(&mut runner, &mut writer).expect("complete write");
        receipt.try_recv().expect("receipt").expect("completed");
        assert_eq!(writer.written, b"pressreleaselater");
        assert_eq!(runner.current_write_offset, 0);
        assert!(!handle
            .user_writes
            .lock()
            .expect("gate")
            .tracked_outstanding
            .load(Ordering::Acquire));
    }

    #[test]
    fn tracked_admission_fails_immediately_on_full_closed_or_quiesced_queue() {
        let (handle, mut runner, _peer) = tracked_test_actor(1);
        handle
            .try_write_user_input(Bytes::from_static(b"fill"))
            .expect("fill");
        let bytes = Bytes::from_static(b"release");
        assert!(
            matches!(handle.try_write_tracked_input(bytes.clone(), Instant::now()),
            Err(mpsc::error::TrySendError::Full(returned)) if returned == bytes)
        );
        assert!(!handle
            .user_writes
            .lock()
            .expect("gate")
            .tracked_outstanding
            .load(Ordering::Acquire));
        runner.data_rx.close();
        assert!(
            matches!(handle.try_write_tracked_input(bytes.clone(), Instant::now()),
            Err(mpsc::error::TrySendError::Closed(returned)) if returned == bytes)
        );
        handle.user_writes.lock().expect("gate").accepting = false;
        assert!(matches!(
            handle.try_write_tracked_input(bytes, Instant::now()),
            Err(mpsc::error::TrySendError::Closed(_))
        ));
    }

    #[test]
    fn tracked_deadline_expires_before_start_and_after_partial_write_without_retry() {
        for partial in [false, true] {
            let (handle, mut runner, _peer) = tracked_test_actor(3);
            let receipt = handle
                .try_write_tracked_input(
                    Bytes::from_static(b"release"),
                    Instant::now() + Duration::from_secs(10),
                )
                .expect("admitted");
            handle
                .try_write_user_input(Bytes::from_static(b"later"))
                .expect("later");
            runner.drain_data_commands();
            let mut writer = ScriptedWriter::default();
            if partial {
                writer.steps = VecDeque::from([Ok(2), Err(std::io::ErrorKind::WouldBlock.into())]);
                scripted_flush(&mut runner, &mut writer).expect("partial");
            }
            runner
                .pending_writes
                .front_mut()
                .expect("tracked write")
                .tracked
                .as_mut()
                .expect("tracking")
                .deadline = Instant::now();
            scripted_flush(&mut runner, &mut writer).expect("timeout removes remainder");
            assert_eq!(
                receipt
                    .try_recv()
                    .expect("receipt")
                    .expect_err("timeout")
                    .kind(),
                std::io::ErrorKind::TimedOut
            );
            assert_eq!(
                writer.written,
                if partial {
                    b"re".as_slice()
                } else {
                    b"later".as_slice()
                }
            );
            assert_eq!(runner.current_write_offset, 0);
        }
    }

    #[test]
    fn tracked_deadline_expires_behind_backpressured_ordinary_write() {
        let (handle, mut runner, _peer) = tracked_test_actor(3);
        handle
            .try_write_user_input(Bytes::from_static(b"press"))
            .expect("press");
        let receipt = handle
            .try_write_tracked_input(Bytes::from_static(b"release"), Instant::now())
            .expect("admitted");
        runner.drain_data_commands();
        assert!(runner.write_poll_timeout() <= 1);
        let mut writer = ScriptedWriter {
            steps: VecDeque::from([Ok(2), Err(std::io::ErrorKind::WouldBlock.into())]),
            ..ScriptedWriter::default()
        };
        scripted_flush(&mut runner, &mut writer).expect("blocked ordinary write");
        assert_eq!(
            receipt
                .try_recv()
                .expect("receipt")
                .expect_err("timeout")
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        assert_eq!(runner.current_write_offset, 2);
        scripted_flush(&mut runner, &mut writer).expect("ordinary resumes");
        assert_eq!(writer.written, b"press");
    }

    #[test]
    fn tracked_writes_fail_on_zero_or_hard_error() {
        for zero in [false, true] {
            let (handle, mut runner, _peer) = tracked_test_actor(1);
            let receipt = handle
                .try_write_tracked_input(
                    Bytes::from_static(b"release"),
                    Instant::now() + Duration::from_secs(10),
                )
                .expect("admitted");
            runner.drain_data_commands();
            let mut writer = ScriptedWriter {
                steps: VecDeque::from([
                    Ok(2),
                    if zero {
                        Ok(0)
                    } else {
                        Err(std::io::ErrorKind::BrokenPipe.into())
                    },
                ]),
                ..ScriptedWriter::default()
            };
            scripted_flush(&mut runner, &mut writer).expect_err("write fails");
            assert!(receipt.try_recv().expect("failure receipt").is_err());
            assert!(runner.input.is_poisoned());
            assert!(runner.pending_writes.is_empty());
            assert_eq!(runner.current_write_offset, 0);
            scripted_flush(&mut runner, &mut writer).expect("no retry");
            assert_eq!(writer.written, b"re");
        }
    }

    #[test]
    fn tracked_writes_fail_on_handoff_shutdown_release_and_actor_drop() {
        for exit in ["handoff", "shutdown", "release", "drop"] {
            for queued in [false, true] {
                let (handle, mut runner, mut peer) = tracked_test_actor(2);
                let receipt = handle
                    .try_write_tracked_input(
                        Bytes::from_static(b"release"),
                        Instant::now() + Duration::from_secs(10),
                    )
                    .expect("admitted");
                if !queued {
                    runner.drain_data_commands();
                }
                match exit {
                    "handoff" => runner.begin_handoff().expect("handoff"),
                    "shutdown" => {
                        handle.shutdown();
                        runner.run();
                    }
                    "release" => {
                        let (reply, _receipt) = std_mpsc::channel();
                        handle
                            .control_tx
                            .send(PtyIoControlCommand::ReleaseAfterCommit(reply))
                            .expect("release");
                        runner.run();
                    }
                    _ => {}
                }
                drop(runner);
                assert_eq!(
                    receipt
                        .try_recv()
                        .expect("failure receipt")
                        .expect_err("interrupted")
                        .kind(),
                    std::io::ErrorKind::BrokenPipe
                );
                let mut bytes = Vec::new();
                peer.read_to_end(&mut bytes).expect("peer closed");
                assert!(bytes.is_empty());
            }
        }
    }

    #[test]
    fn tracked_write_fails_when_running_actor_observes_peer_exit() {
        let (handle, peer, _read_rx) = actor_with_socket_pair(false);
        drop(peer);
        match handle.try_write_tracked_input(
            Bytes::from_static(b"release"),
            Instant::now() + Duration::from_secs(10),
        ) {
            Ok(receipt) => assert!(receipt
                .recv_timeout(Duration::from_secs(1))
                .expect("failure receipt")
                .is_err()),
            Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(err) => panic!("unexpected admission error: {err}"),
        }
        handle.shutdown();
    }

    #[test]
    fn tracked_completion_reaches_real_fd_and_empty_batches_complete_in_fifo() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let receipt = handle
            .try_write_tracked_input(
                Bytes::from_static(b"release"),
                Instant::now() + Duration::from_secs(10),
            )
            .expect("admitted");
        receipt
            .recv_timeout(Duration::from_secs(1))
            .expect("receipt")
            .expect("written");
        let mut bytes = [0; 7];
        peer.read_exact(&mut bytes).expect("physically written");
        assert_eq!(&bytes, b"release");
        let empty = handle
            .try_write_tracked_input(Bytes::new(), Instant::now() + Duration::from_secs(10))
            .expect("empty admitted");
        empty
            .recv_timeout(Duration::from_secs(1))
            .expect("receipt")
            .expect("empty completed");
        handle.shutdown();
    }

    #[test]
    fn dropping_receipt_does_not_cancel_or_allow_another_outstanding_batch() {
        let (handle, mut runner, _peer) = tracked_test_actor(2);
        let receipt = handle
            .try_write_tracked_input(
                Bytes::from_static(b"release"),
                Instant::now() + Duration::from_secs(10),
            )
            .expect("admitted");
        drop(receipt);
        assert!(matches!(
            handle.try_write_tracked_input(Bytes::new(), Instant::now()),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        runner.drain_data_commands();
        let mut writer = ScriptedWriter::default();
        scripted_flush(&mut runner, &mut writer).expect("written despite receiver drop");
        assert_eq!(writer.written, b"release");
        assert!(handle
            .try_write_tracked_input(Bytes::new(), Instant::now())
            .is_ok());
    }

    #[tokio::test]
    async fn abandoned_escape_prefix_poison_blocks_clients_responses_and_handoff() {
        for handoff in [false, true] {
            let (handle, mut runner, mut peer) = tracked_test_actor(8);
            peer.set_nonblocking(true).expect("peer nonblocking");
            let receipt = handle
                .try_write_tracked_input(
                    Bytes::from_static(b"\x1b[97;1:3u"),
                    Instant::now() + Duration::from_secs(10),
                )
                .expect("release admitted");
            handle
                .try_write_user_input(Bytes::from_static(b"0mclient-before"))
                .expect("later client");
            runner.drain_data_commands();
            let mut writer = ScriptedWriter {
                steps: VecDeque::from([Ok(2), Err(std::io::ErrorKind::WouldBlock.into())]),
                forward: Some(runner.file.try_clone().expect("forward to real fd")),
                ..ScriptedWriter::default()
            };
            scripted_flush(&mut runner, &mut writer).expect("only ESC prefix written");
            handle
                .try_write_user_input(Bytes::from_static(b"queued-client"))
                .expect("queued later client");
            handle.resize(24, 80, 8, 16, vec![Bytes::from_static(b"\x1b[48;24;80t")]);
            runner.apply_pending_controls();
            if handoff {
                runner
                    .begin_handoff()
                    .expect_err("partial batch cannot be handed off");
            } else {
                runner
                    .pending_writes
                    .front_mut()
                    .expect("tracked")
                    .tracked
                    .as_mut()
                    .expect("tracking")
                    .deadline = Instant::now();
                scripted_flush(&mut runner, &mut writer)
                    .expect("expired partial is never continued");
            }
            assert!(receipt.try_recv().expect("receipt").is_err());
            assert!(runner.input.is_poisoned());
            assert!(matches!(
                handle.try_write_user_input(Bytes::from_static(b"new-client")),
                Err(mpsc::error::TrySendError::Closed(_))
            ));
            assert!(handle
                .write_user_input(Bytes::from_static(b"async-client"))
                .await
                .is_err());
            assert!(matches!(
                handle.try_write_tracked_input(Bytes::new(), Instant::now()),
                Err(mpsc::error::TrySendError::Closed(_))
            ));
            handle.resize(25, 81, 8, 16, vec![Bytes::from_static(b"resize-after")]);
            runner.drain_data_commands();
            runner.apply_pending_controls();
            runner.enqueue_terminal_responses(vec![Bytes::from_static(b"read-response")]);
            runner.flush_pending_writes_once();
            scripted_flush(&mut runner, &mut writer).expect("no later writes");
            assert!(handle.begin_handoff(Duration::from_secs(1)).is_err());
            for rollback in [false, true] {
                let (reply, rx) = std_mpsc::channel();
                let command = if rollback {
                    PtyIoControlCommand::RollbackHandoff(reply)
                } else {
                    PtyIoControlCommand::BeginHandoff(reply)
                };
                runner.handle_control_command(command);
                assert!(rx.try_recv().expect("handoff failure reply").is_err());
            }
            let (reply, rx) = std_mpsc::channel();
            runner.handle_control_command(PtyIoControlCommand::DuplicateForHandoff(reply));
            assert!(rx.try_recv().expect("duplicate reply").is_err());
            assert!(runner.pending_writes.is_empty());
            assert_eq!(writer.written, b"\x1b[");
            let mut prefix = [0; 2];
            peer.read_exact(&mut prefix).expect("actual ESC prefix");
            assert_eq!(&prefix, b"\x1b[");
            assert_eq!(
                peer.read(&mut [0; 1])
                    .expect_err("no spliced suffix")
                    .kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn byte_budget_stays_reserved_across_channel_deque_and_partial_turns() {
        let (handle, mut runner, _peer) = tracked_test_actor(ACTOR_COMMAND_BUFFER);
        let block = Bytes::from(vec![b'x'; INPUT_BYTE_BUDGET / 2]);
        handle
            .try_write_user_input(block.clone())
            .expect("first half");
        handle.try_write_user_input(block).expect("second half");
        runner.drain_data_commands();
        assert_eq!(runner.input.bytes.available_permits(), 0);
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"overflow")),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        assert!(matches!(
            handle.try_write_tracked_input(Bytes::from_static(b"release"), Instant::now()),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        let mut writer = ScriptedWriter::default();
        scripted_flush(&mut runner, &mut writer).expect("one byte-bounded write turn");
        assert_eq!(writer.written.len(), WRITE_BYTES_PER_TURN);
        assert_eq!(runner.current_write_offset, WRITE_BYTES_PER_TURN);
        assert_eq!(runner.input.bytes.available_permits(), 0);
        drop(runner);
        let gate = handle.user_writes.lock().expect("gate");
        assert_eq!(gate.input.bytes.available_permits(), INPUT_BYTE_BUDGET);
        assert_eq!(gate.input.entries.available_permits(), INPUT_ENTRY_BUDGET);
    }

    #[test]
    fn entry_budget_and_command_write_turns_remain_bounded_under_refill() {
        let (handle, mut runner, _peer) = tracked_test_actor(ACTOR_COMMAND_BUFFER);
        for _ in 0..INPUT_ENTRY_BUDGET {
            handle
                .try_write_user_input(Bytes::from_static(b"x"))
                .expect("entry admitted");
        }
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"overflow")),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        runner.drain_data_commands();
        assert_eq!(runner.pending_writes.len(), COMMANDS_PER_TURN);
        assert_eq!(runner.data_rx.len(), INPUT_ENTRY_BUDGET - COMMANDS_PER_TURN);
        assert_eq!(runner.write_poll_timeout(), 0);
        assert_eq!(runner.input.entries.available_permits(), 0);
        let mut writer = ScriptedWriter::default();
        scripted_flush(&mut runner, &mut writer).expect("step-bounded write turn");
        assert_eq!(writer.written.len(), WRITE_STEPS_PER_TURN);
        for _ in 0..WRITE_STEPS_PER_TURN {
            handle
                .try_write_user_input(Bytes::from_static(b"y"))
                .expect("refill freed entries");
        }
        assert_eq!(runner.input.entries.available_permits(), 0);
        handle.shutdown();
        assert!(
            runner.drain_commands(),
            "control serviced ahead of saturated input"
        );
    }

    #[test]
    fn sustained_refill_does_not_hide_unstarted_tracked_deadline() {
        let (handle, mut runner, _peer) = tracked_test_actor(ACTOR_COMMAND_BUFFER);
        for _ in 0..COMMANDS_PER_TURN * 2 {
            handle
                .try_write_user_input(Bytes::from_static(b"x"))
                .expect("ordinary input");
        }
        let receipt = handle
            .try_write_tracked_input(Bytes::from_static(b"\x1b[97;1:3u"), Instant::now())
            .expect("unstarted expired batch admitted");
        let mut writer = ScriptedWriter::default();
        for _ in 0..3 {
            runner.drain_data_commands();
            writer
                .steps
                .push_back(Err(std::io::ErrorKind::WouldBlock.into()));
            scripted_flush(&mut runner, &mut writer).expect("ordinary backpressure");
            for _ in 0..COMMANDS_PER_TURN {
                handle
                    .try_write_user_input(Bytes::from_static(b"y"))
                    .expect("continuous refill");
            }
        }
        assert_eq!(
            receipt
                .try_recv()
                .expect("deadline receipt")
                .expect_err("timed out")
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        assert!(
            !runner.input.is_poisoned(),
            "unstarted batch is safe to skip"
        );
        assert!(writer.written.is_empty());
    }

    #[test]
    fn response_overflow_poison_and_coalesced_responses_share_the_input_budget() {
        let (handle, mut runner, _peer) = tracked_test_actor(4);
        handle.resize(
            24,
            80,
            8,
            16,
            vec![Bytes::from(vec![b'a'; INPUT_BYTE_BUDGET])],
        );
        assert_eq!(runner.input.bytes.available_permits(), 0);
        handle.resize(25, 81, 8, 16, vec![Bytes::from_static(b"new")]);
        assert!(
            !runner.input.is_poisoned(),
            "replacing a coalesced response releases its budget first"
        );
        assert_eq!(
            runner.input.bytes.available_permits(),
            INPUT_BYTE_BUDGET - 3
        );
        runner.apply_pending_controls();
        assert_eq!(
            runner.input.bytes.available_permits(),
            INPUT_BYTE_BUDGET - 3
        );
        runner.enqueue_terminal_responses(vec![Bytes::from(vec![b'b'; INPUT_BYTE_BUDGET])]);
        assert!(
            runner.input.is_poisoned(),
            "responses must not silently truncate on overflow"
        );
        let mut writer = ScriptedWriter::default();
        scripted_flush(&mut runner, &mut writer).expect("poison discards input");
        assert!(writer.written.is_empty());
        assert!(runner.begin_handoff().is_err());
    }

    #[test]
    fn dropping_actor_with_partial_escape_keeps_the_shared_input_gate_poisoned() {
        let (handle, mut runner, _peer) = tracked_test_actor(2);
        let receipt = handle
            .try_write_tracked_input(
                Bytes::from_static(b"\x1b[97;1:3u"),
                Instant::now() + Duration::from_secs(10),
            )
            .expect("admitted");
        runner.drain_data_commands();
        let mut writer = ScriptedWriter {
            steps: VecDeque::from([Ok(2), Err(std::io::ErrorKind::WouldBlock.into())]),
            ..ScriptedWriter::default()
        };
        scripted_flush(&mut runner, &mut writer).expect("partial ESC prefix");
        drop(runner);
        assert!(receipt.try_recv().expect("exit receipt").is_err());
        assert!(handle.user_writes.lock().expect("gate").input.is_poisoned());
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"client")),
            Err(mpsc::error::TrySendError::Closed(_))
        ));
        assert!(handle.begin_handoff(Duration::from_secs(1)).is_err());
        assert_eq!(writer.written, b"\x1b[");
    }

    #[test]
    fn wake_and_control_floods_leave_room_for_pty_reads() {
        let (handle, mut runner, mut peer) = tracked_test_actor(ACTOR_COMMAND_BUFFER);
        let (read_tx, read_rx) = std_mpsc::channel();
        runner.on_read = Box::new(move |bytes| {
            read_tx
                .send(Bytes::copy_from_slice(bytes))
                .expect("read observer");
            PtyReadResult::empty()
        });
        for _ in 0..COMMANDS_PER_TURN * 2 {
            let (reply, _rx) = std_mpsc::channel();
            handle
                .control_tx
                .send(PtyIoControlCommand::ForegroundProcessGroup(reply))
                .expect("control");
        }
        for _ in 0..8192 {
            handle.wake_actor();
        }
        peer.write_all(b"output").expect("PTY output");
        assert!(!runner.drain_control_commands());
        assert!(
            runner.work_remaining,
            "control drain yields after its bounded pass"
        );
        let ready = fd::poll_pty_and_wake(
            runner.file.as_raw_fd(),
            runner.wake_read_fd.as_raw_fd(),
            true,
            false,
            0,
        )
        .expect("readiness");
        assert!(ready.wake_ready && ready.pty_read_ready);
        drain_wake_once(runner.wake_read_fd.as_raw_fd()).expect("one bounded wake drain");
        assert!(
            runner.read_once(),
            "read must run even when wakes are ready"
        );
        assert_eq!(
            read_rx.try_recv().expect("read serviced"),
            Bytes::from_static(b"output")
        );
        assert!(
            fd::poll_pty_and_wake(
                runner.file.as_raw_fd(),
                runner.wake_read_fd.as_raw_fd(),
                false,
                false,
                0
            )
            .expect("remaining wakes")
            .wake_ready
        );
    }

    #[test]
    fn actor_ignores_empty_user_input_write() {
        let (mut runner, _peer) = actor_runner_for_unit_test();

        assert!(!runner.handle_data_command(PtyIoDataCommand::TestInput(Bytes::new())));

        assert!(runner.pending_writes.is_empty());
    }

    #[test]
    fn actor_writes_user_input_to_owned_fd() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);

        handle
            .try_write_user_input(Bytes::from_static(b"hello"))
            .expect("write command accepted");

        let mut buf = [0u8; 5];
        peer.read_exact(&mut buf).expect("peer receives write");
        assert_eq!(&buf, b"hello");
        handle.shutdown();
    }

    #[test]
    fn actor_wakes_idle_poll_for_user_input() {
        let (poll_tx, poll_rx) = std_mpsc::channel();
        let (handle, mut peer, _read_rx) =
            actor_with_socket_pair_and_poll_observer(false, Some(poll_tx));
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("peer timeout");
        poll_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor entered idle poll");

        let start = Instant::now();
        handle
            .try_write_user_input(Bytes::from_static(b"x"))
            .expect("write command accepted");

        let mut buf = [0u8; 1];
        peer.read_exact(&mut buf)
            .expect("peer receives write without waiting for actor poll timeout");
        assert_eq!(&buf, b"x");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "actor write should be driven by wake fd, not the idle poll timeout"
        );
        handle.shutdown();
    }

    #[test]
    fn actor_reads_output_while_input_is_backpressured() {
        let (mut actor_socket, mut peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");

        let fill = [0xAA; 8192];
        let mut prefilled = 0;
        loop {
            match actor_socket.write(&fill) {
                Ok(written) => prefilled += written,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("failed to fill actor write buffer: {err}"),
            }
        }
        assert!(prefilled > 0, "actor write buffer should accept some bytes");

        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (read_tx, read_rx) = std_mpsc::channel();
        let handle = PtyIoActor::spawn(PtyIoActorConfig {
            pane_id: 1,
            master_fd: owned,
            initially_quiesced: false,
            on_read: Box::new(move |bytes| {
                read_tx
                    .send(Bytes::copy_from_slice(bytes))
                    .expect("read callback receiver alive");
                PtyReadResult::empty()
            }),
            on_reader_exit: None,
        })
        .expect("actor spawn");

        let marker = Bytes::from_static(b"queued-input");
        handle
            .try_write_user_input(marker.clone())
            .expect("write command accepted");

        const OUTPUT_LEN: usize = 128 * 1024;
        let mut peer_writer = peer.try_clone().expect("clone peer writer");
        let output_writer = std::thread::spawn(move || {
            peer_writer
                .write_all(&vec![0xBB; OUTPUT_LEN])
                .expect("peer writes sustained output");
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut output_len = 0;
        while output_len < OUTPUT_LEN {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "actor did not keep reading blocked peer output"
            );
            let output = read_rx
                .recv_timeout(remaining)
                .expect("actor keeps reading while input remains blocked");
            assert!(output.iter().all(|byte| *byte == 0xBB));
            output_len += output.len();
        }
        assert_eq!(output_len, OUTPUT_LEN);
        output_writer.join().expect("output writer joins");

        let mut received_input = vec![0; prefilled + marker.len()];
        peer.read_exact(&mut received_input)
            .expect("peer receives prefill and queued input");
        assert!(received_input[..prefilled].iter().all(|byte| *byte == 0xAA));
        assert_eq!(&received_input[prefilled..], marker.as_ref());
        handle.shutdown();
    }

    #[test]
    fn actor_wakes_idle_poll_for_handoff_control() {
        let (poll_tx, poll_rx) = std_mpsc::channel();
        let (handle, _peer, _read_rx) =
            actor_with_socket_pair_and_poll_observer(false, Some(poll_tx));
        poll_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor entered idle poll");

        let start = Instant::now();
        let handoff_handle = handle.clone();
        let handoff =
            std::thread::spawn(move || handoff_handle.begin_handoff(Duration::from_secs(1)));

        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff control should wake idle actor");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "handoff control should be driven by wake fd, not the idle poll timeout"
        );
        handle.shutdown();
    }

    #[test]
    fn poll_ignores_pty_hup_without_pty_interest() {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        drop(peer);
        let wake_pipe = fd::create_wake_pipe().expect("wake pipe");

        let readiness = fd::poll_pty_and_wake(
            actor_socket.as_raw_fd(),
            wake_pipe.read_fd.as_raw_fd(),
            false,
            false,
            10,
        )
        .expect("poll succeeds");

        assert!(!readiness.pty_read_ready);
        assert!(!readiness.wake_ready);
    }

    #[test]
    fn actor_delivers_fd_reads_to_callback() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        peer.write_all(b"from-peer").expect("peer write");

        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor read callback");
        assert_eq!(read, Bytes::from_static(b"from-peer"));
        handle.shutdown();
    }

    #[test]
    fn begin_handoff_stops_reads_and_rejects_user_writes_until_rollback() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        handle
            .begin_handoff(Duration::from_secs(1))
            .expect("handoff quiesced");
        assert!(handle
            .try_write_user_input(Bytes::from_static(b"blocked"))
            .is_err());

        peer.write_all(b"held").expect("peer write during quiesce");
        assert!(
            read_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "actor must not read while quiesced"
        );

        handle.rollback_handoff().expect("rollback resumes actor");
        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reads held bytes after rollback");
        assert_eq!(read, Bytes::from_static(b"held"));

        handle
            .try_write_user_input(Bytes::from_static(b"after"))
            .expect("write accepted after rollback");
        let mut buf = [0u8; 5];
        peer.read_exact(&mut buf).expect("peer receives after");
        assert_eq!(&buf, b"after");
        handle.shutdown();
    }

    #[test]
    fn duplicate_for_handoff_requires_quiesced_actor() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        assert!(handle.duplicate_for_handoff().is_err());
        handle
            .begin_handoff(Duration::from_secs(1))
            .expect("handoff quiesced");
        let duplicate = handle
            .duplicate_for_handoff()
            .expect("handoff duplicate created");
        assert!(duplicate >= 0);
        unsafe {
            libc::close(duplicate);
        }
        handle.rollback_handoff().expect("rollback resumes actor");

        peer.write_all(b"still-live").expect("peer write");
        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor still reads after duplicate closes");
        assert_eq!(read, Bytes::from_static(b"still-live"));
        handle.shutdown();
    }

    #[test]
    fn resize_and_nudge_keep_latest_request_when_command_queue_is_full() {
        let (data_tx, _data_rx) = mpsc::channel(1);
        let (control_tx, _control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::TestInput(Bytes::from_static(b"fill")))
            .expect("fill command queue");
        let controls = Arc::new(Mutex::new(SharedPtyControls::default()));
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate {
                accepting: true,
                ..UserWriteGate::default()
            })),
            controls: Arc::clone(&controls),
        };

        handle.resize(20, 80, 8, 16, vec![Bytes::from_static(b"old")]);
        handle.resize(40, 120, 9, 18, vec![Bytes::from_static(b"new")]);
        handle.nudge_child_redraw_after_handoff(41, 121, 10, 20);

        let controls = controls.lock().expect("controls lock");
        let request = controls.resize.as_ref().expect("latest resize");
        assert_eq!(
            request.resize,
            PtyResize {
                rows: 40,
                cols: 120,
                cell_width_px: 9,
                cell_height_px: 18,
            }
        );
        assert_eq!(request.terminal_responses.len(), 1);
        assert_eq!(
            request.terminal_responses[0].bytes,
            Bytes::from_static(b"new")
        );
        assert_eq!(
            controls.nudge,
            Some(PtyResize {
                rows: 41,
                cols: 121,
                cell_width_px: 10,
                cell_height_px: 20,
            })
        );
    }

    #[test]
    fn resize_writes_terminal_responses_after_applying_resize() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let response = Bytes::from_static(b"\x1B[48;40;100;720;900t");

        handle.resize(40, 100, 9, 18, vec![response.clone()]);

        let mut buf = vec![0; response.len()];
        peer.read_exact(&mut buf)
            .expect("peer receives resize response");
        assert_eq!(Bytes::from(buf), response);
        handle.shutdown();
    }

    #[tokio::test]
    async fn async_user_input_waits_for_queue_capacity() {
        let (data_tx, mut data_rx) = mpsc::channel(1);
        let (control_tx, _control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::TestInput(Bytes::from_static(b"fill")))
            .expect("fill data queue");
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate {
                accepting: true,
                ..UserWriteGate::default()
            })),
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
        };

        let write = tokio::spawn(async move {
            handle
                .write_user_input(Bytes::from_static(b"wait-for-capacity"))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !write.is_finished(),
            "async input should wait for queue capacity"
        );

        assert!(matches!(
            data_rx.recv().await,
            Some(PtyIoDataCommand::TestInput(_))
        ));
        write
            .await
            .expect("write task joins")
            .expect("write succeeds after capacity opens");
        match data_rx.recv().await {
            Some(PtyIoDataCommand::Reserved(write)) => {
                assert_eq!(write.bytes, Bytes::from_static(b"wait-for-capacity"));
            }
            _ => panic!("expected queued user input"),
        }
    }

    #[tokio::test]
    async fn async_user_input_waiting_for_capacity_is_rejected_after_handoff_begins() {
        let (data_tx, mut data_rx) = mpsc::channel(1);
        let (control_tx, control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::TestInput(Bytes::from_static(b"fill")))
            .expect("fill data queue");
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate {
                accepting: true,
                ..UserWriteGate::default()
            })),
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
        };
        let write_handle = handle.clone();
        let write = tokio::spawn(async move {
            write_handle
                .write_user_input(Bytes::from_static(b"after-handoff-start"))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let handoff = std::thread::spawn(move || handle.begin_handoff(Duration::from_secs(1)));
        match control_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("handoff control command")
        {
            PtyIoControlCommand::BeginHandoff(reply) => {
                reply.send(Ok(())).expect("handoff waiter alive");
            }
            _ => panic!("expected begin handoff command"),
        }
        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff succeeds");
        assert!(matches!(
            data_rx.recv().await,
            Some(PtyIoDataCommand::TestInput(_))
        ));

        let err = write.await.expect("write task joins").expect_err(
            "write waiting for capacity must be rejected after handoff closes the input gate",
        );
        assert_eq!(err.0, Bytes::from_static(b"after-handoff-start"));
        match tokio::time::timeout(Duration::from_millis(50), data_rx.recv()).await {
            Err(_) | Ok(None) => {}
            Ok(Some(_)) => panic!("rejected write must not be queued"),
        }
    }

    #[test]
    fn handoff_control_is_not_blocked_by_full_data_queue() {
        let (data_tx, _data_rx) = mpsc::channel(1);
        let (control_tx, control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::TestInput(Bytes::from_static(b"fill")))
            .expect("fill data queue");
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate {
                accepting: true,
                ..UserWriteGate::default()
            })),
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
        };

        let handoff = std::thread::spawn(move || handle.begin_handoff(Duration::from_secs(1)));
        match control_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("handoff control command")
        {
            PtyIoControlCommand::BeginHandoff(reply) => {
                reply.send(Ok(())).expect("handoff waiter alive");
            }
            _ => panic!("expected begin handoff command"),
        }

        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff succeeds despite full data queue");
    }

    #[test]
    fn begin_handoff_drains_user_writes_already_in_command_queue() {
        let (actor_socket, mut peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (_control_tx, control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::TestInput(Bytes::from_static(
                b"queued-before-ack",
            )))
            .expect("queued write");
        let mut runner = PtyIoActorRunner {
            pane_id: 1,
            file: std::fs::File::from(unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) }),
            data_rx,
            control_rx,
            state: ActorState::Running,
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            wake_read_fd: fd::create_wake_pipe().expect("wake pipe").read_fd,
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            on_read: Box::new(|_| PtyReadResult::empty()),
            on_reader_exit: None,
            poll_observer: None,
            input: Arc::new(InputBudget::default()),
            work_remaining: false,
            handoff_in_progress: false,
        };

        runner.begin_handoff().expect("handoff drains queued write");

        let mut buf = [0u8; 17];
        peer.read_exact(&mut buf)
            .expect("queued write reaches peer before quiesce ack");
        assert_eq!(&buf, b"queued-before-ack");
        assert_eq!(runner.state, ActorState::Quiesced);
    }

    #[test]
    fn release_after_commit_prevents_further_io() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        handle.release_after_commit().expect("actor released");
        assert!(handle
            .try_write_user_input(Bytes::from_static(b"blocked"))
            .is_err());

        let _ = peer.write_all(b"ignored");
        assert!(read_rx.recv_timeout(Duration::from_millis(150)).is_err());
    }
}
