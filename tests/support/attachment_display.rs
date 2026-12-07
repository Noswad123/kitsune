//! Private physical-terminal driver, not a wire client or an ANSI-history matcher.
use std::io::{self, Read, Write};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

// Reuse the checked-in ABI, including its layout assertions. Most generated
// declarations are deliberately unused by this small test-only consumer.
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all
)]
#[path = "../../src/ghostty/bindings.rs"]
mod ffi;

pub const COLS: u16 = 160;
pub const ROWS: u16 = 50;
pub const SIDEBAR: usize = 36;

struct Screen(ffi::GhosttyTerminal);

// The handle has no thread affinity; all FFI access is serialized by the mutex.
unsafe impl Send for Screen {}

impl Screen {
    fn new() -> Self {
        let mut raw = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                ffi::ghostty_terminal_new(
                    std::ptr::null(),
                    &mut raw,
                    ffi::GhosttyTerminalOptions {
                        cols: COLS,
                        rows: ROWS,
                        max_scrollback: 0,
                    },
                )
            },
            0
        );
        let screen = Self(raw);
        // No graphics storage or host callbacks. Queries and clipboard effects
        // are ignored by the native parser's default callback policy.
        let no_images = 0u64;
        assert_eq!(
            unsafe {
                ffi::ghostty_terminal_set(
                    screen.0,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                    (&no_images as *const u64).cast(),
                )
            },
            0
        );
        let max_apc = 65536usize;
        assert_eq!(
            unsafe {
                ffi::ghostty_terminal_set(
                    screen.0,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES,
                    (&max_apc as *const usize).cast(),
                )
            },
            0
        );
        let no_glyphs = false;
        assert_eq!(
            unsafe {
                ffi::ghostty_terminal_set(
                    screen.0,
                    ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_GLYPH_PROTOCOL,
                    (&no_glyphs as *const bool).cast(),
                )
            },
            0
        );
        screen
    }

    fn rows(&self) -> Vec<String> {
        (0..ROWS)
            .map(|y| {
                let grid = |x| {
                    let mut reference = ffi::GhosttyGridRef {
                        size: std::mem::size_of::<ffi::GhosttyGridRef>(),
                        ..Default::default()
                    };
                    assert_eq!(
                        unsafe {
                            ffi::ghostty_terminal_grid_ref(
                                self.0,
                                ffi::GhosttyPoint {
                                    tag: ffi::GhosttyPointTag_GHOSTTY_POINT_TAG_VIEWPORT,
                                    value: ffi::GhosttyPointValue {
                                        coordinate: ffi::GhosttyPointCoordinate {
                                            x,
                                            y: u32::from(y),
                                        },
                                    },
                                },
                                &mut reference,
                            )
                        },
                        0
                    );
                    reference
                };
                let selection = ffi::GhosttySelection {
                    size: std::mem::size_of::<ffi::GhosttySelection>(),
                    start: grid(0),
                    end: grid(COLS - 1),
                    rectangle: true,
                };
                let mut formatter = std::ptr::null_mut();
                assert_eq!(
                    unsafe {
                        ffi::ghostty_formatter_terminal_new(
                            std::ptr::null(),
                            &mut formatter,
                            self.0,
                            ffi::GhosttyFormatterTerminalOptions {
                                size: std::mem::size_of::<ffi::GhosttyFormatterTerminalOptions>(),
                                emit: ffi::GhosttyFormatterFormat_GHOSTTY_FORMATTER_FORMAT_PLAIN,
                                unwrap: false,
                                trim: false,
                                selection: &selection,
                                extra: ffi::GhosttyFormatterTerminalExtra {
                                    size: std::mem::size_of::<ffi::GhosttyFormatterTerminalExtra>(),
                                    screen: ffi::GhosttyFormatterScreenExtra {
                                        size: std::mem::size_of::<ffi::GhosttyFormatterScreenExtra>(
                                        ),
                                        ..Default::default()
                                    },
                                    ..Default::default()
                                },
                            },
                        )
                    },
                    0
                );
                // Fixed storage: no output history, formatter allocation, or growing log.
                let mut bytes = [0u8; 16384];
                let mut len = 0;
                let result = unsafe {
                    ffi::ghostty_formatter_format_buf(
                        formatter,
                        bytes.as_mut_ptr(),
                        bytes.len(),
                        &mut len,
                    )
                };
                unsafe { ffi::ghostty_formatter_free(formatter) };
                assert_eq!(result, 0, "bounded viewport row formatting");
                String::from_utf8(bytes[..len].to_vec())
                    .unwrap()
                    .trim_end_matches('\n')
                    .to_owned()
            })
            .collect()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        unsafe { ffi::ghostty_terminal_free(self.0) };
    }
}

pub struct Display {
    child: Option<Box<dyn Child + Send + Sync>>,
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    screen: Arc<Mutex<Screen>>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<io::Result<()>>>,
}

fn reap_client(
    owned: &mut Option<Box<dyn Child + Send + Sync>>,
    deadline: Instant,
    mut signal: impl FnMut(&mut (dyn Child + Send + Sync), i32) -> io::Result<()>,
) -> Result<(), String> {
    let Some(child) = owned.as_mut() else {
        return Ok(());
    };
    let escalate = Instant::now()
        + (deadline.saturating_duration_since(Instant::now()) / 2).min(Duration::from_millis(100));
    let mut hup_sent = false;
    let mut kill_sent = false;
    let mut last_error = None;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                *owned = None;
                return Ok(());
            }
            Ok(None) => {
                // Signal only a currently owned, confirmed-unreaped child. Never
                // signal a marker PID or guess after try_wait reports an error.
                let next = if !hup_sent {
                    hup_sent = true;
                    Some(libc::SIGHUP)
                } else if !kill_sent && Instant::now() >= escalate {
                    kill_sent = true;
                    Some(libc::SIGKILL)
                } else {
                    None
                };
                if let Some(next) = next {
                    if let Err(error) = signal(child.as_mut(), next) {
                        last_error = Some(error.to_string());
                    }
                }
            }
            Err(error) => last_error = Some(error.to_string()),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "outer client {:?} not confirmed reaped by deadline: {}",
                child.process_id(),
                last_error.as_deref().unwrap_or("still running")
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Display {
    pub fn spawn(command: CommandBuilder) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let fd = pair.master.as_raw_fd().expect("Unix PTY fd");
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let mut display = Self {
            child: None,
            master: Some(pair.master),
            writer: Some(writer),
            screen: Arc::new(Mutex::new(Screen::new())),
            stop: Arc::new(AtomicBool::new(false)),
            reader: None,
        };
        display.child = Some(pair.slave.spawn_command(command).unwrap());
        drop(pair.slave);
        let screen = Arc::clone(&display.screen);
        let stop = Arc::clone(&display.stop);
        display.reader = Some(std::thread::spawn(move || {
            let mut bytes = [0u8; 8192];
            while !stop.load(Ordering::Acquire) {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = unsafe { libc::poll(&mut poll, 1, 20) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if ready == 0 {
                    continue;
                }
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(len) => {
                        let screen = screen.lock().unwrap();
                        unsafe { ffi::ghostty_terminal_vt_write(screen.0, bytes.as_ptr(), len) };
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }));
        display
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.writer.as_mut().unwrap().write_all(bytes).unwrap();
        self.writer.as_mut().unwrap().flush().unwrap();
    }

    pub fn process_id(&self) -> Option<u32> {
        self.child.as_ref().and_then(|child| child.process_id())
    }

    pub fn paste(&mut self, text: &str) {
        self.send(format!("\x1b[200~{text}\x1b[201~").as_bytes());
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.screen.lock().unwrap().rows()
    }

    pub fn wait(
        &self,
        deadline: Instant,
        label: &str,
        check: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        loop {
            let rows = self.snapshot();
            if check(&rows) {
                return rows;
            }
            assert!(
                !self.reader.as_ref().unwrap().is_finished(),
                "PTY reader stopped: {label}\n{}",
                rows.join("\n")
            );
            assert!(
                Instant::now() < deadline,
                "current display timeout: {label}\n{}",
                rows.join("\n")
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn click_row(&mut self, rows: &[String], label: &str) {
        let y = rows
            .iter()
            .position(|row| sidebar(row).contains(label))
            .unwrap_or_else(|| panic!("missing visible sidebar row {label:?}"));
        // The label, not a hardcoded row index, locates the hit. Column 5 is inside
        // both machine headings and workspace cards, outside the fold/new controls.
        self.send(format!("\x1b[<0;5;{}M\x1b[<0;5;{}m", y + 1, y + 1).as_bytes());
    }

    pub fn cleanup(&mut self) -> Result<(), String> {
        self.cleanup_by(Instant::now() + Duration::from_millis(500))
    }

    fn cleanup_by(&mut self, deadline: Instant) -> Result<(), String> {
        let mut errors = Vec::new();
        if let Err(error) = reap_client(&mut self.child, deadline, |child, signal| {
            let pid = child
                .process_id()
                .filter(|pid| *pid > 0 && *pid <= i32::MAX as u32)
                .ok_or_else(|| io::Error::other("owned outer client has no valid PID"))?;
            // portable_pty's kill may sleep internally. Direct signals plus
            // try_wait keep this Unix-only driver's teardown deadline-bounded.
            if unsafe { libc::kill(pid as i32, signal) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }) {
            errors.push(error);
        }
        self.stop.store(true, Ordering::Release);
        // Nonblocking PTY reads and a 20ms poll normally finish immediately.
        // A wedged decoder must not turn failure cleanup into a blocking join.
        let reader_deadline = Instant::now() + Duration::from_millis(200);
        while self
            .reader
            .as_ref()
            .is_some_and(|reader| !reader.is_finished())
            && Instant::now() < reader_deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.reader.as_ref().is_some_and(JoinHandle::is_finished) {
            let reader = self.reader.take().expect("finished reader still owned");
            match reader.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => errors.push(error.to_string()),
                Err(_) => errors.push("PTY decoder reader panicked".into()),
            }
        } else if self.reader.is_some() {
            errors.push(
                "outer PTY reader did not finish by cleanup deadline; handle retained".into(),
            );
        }
        if self.child.is_none() && self.reader.is_none() {
            self.writer = None;
            self.master = None;
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("outer PTY cleanup failed: {error}");
            if self.child.is_some() || self.reader.is_some() {
                // Fixture retains this Display for explicit retries. At final
                // destruction, retain unresolved ownership instead of detaching
                // a reader onto a closed/reused fd or silently losing a Child.
                // Fixture's persistent failure marker forbids parent removal.
                eprintln!("retaining unresolved outer client/reader and PTY handles at final drop");
                std::mem::forget(self.child.take());
                std::mem::forget(self.reader.take());
                std::mem::forget(self.writer.take());
                std::mem::forget(self.master.take());
            }
        }
    }
}

pub fn sidebar(row: &str) -> String {
    region(row, false)
}
pub fn main_region(row: &str) -> String {
    region(row, true)
}

fn region(row: &str, main: bool) -> String {
    let mut column = 0;
    row.chars()
        .filter(|ch| {
            let here = column;
            column += unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0);
            (here >= SIDEBAR) == main
        })
        .collect()
}

#[test]
fn decoder_observes_current_viewport_cells_not_erased_output_history() {
    let screen = Screen::new();
    let write = |bytes: &[u8]| unsafe {
        ffi::ghostty_terminal_vt_write(screen.0, bytes.as_ptr(), bytes.len());
    };
    write(b"\x1b[?1049h\x1b[2J\x1b[4;5Hstale-heading");
    assert!(screen.rows()[3].starts_with("    stale-heading"));
    write(b"\x1b[4;1H\x1b[2K\x1b[4;5Hcurrent-heading");
    let rows = screen.rows();
    assert!(rows[3].starts_with("    current-heading"));
    assert!(!rows.iter().any(|row| row.contains("stale-heading")));
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[derive(Clone, Debug)]
    struct FailingChild {
        exited: Arc<AtomicBool>,
    }

    impl portable_pty::ChildKiller for FailingChild {
        fn kill(&mut self) -> io::Result<()> {
            Err(io::Error::other("injected kill failure"))
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for FailingChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            Ok(self
                .exited
                .load(Ordering::Acquire)
                .then(|| portable_pty::ExitStatus::with_exit_code(0)))
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            panic!("cleanup must never call blocking wait")
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    #[test]
    fn failed_kill_escalates_but_retains_child_until_confirmed_reaped() {
        let exited = Arc::new(AtomicBool::new(false));
        let mut child: Option<Box<dyn Child + Send + Sync>> = Some(Box::new(FailingChild {
            exited: Arc::clone(&exited),
        }));
        let start = Instant::now();
        let mut signals = Vec::new();
        let result = reap_client(
            &mut child,
            start + Duration::from_millis(40),
            |child, signal| {
                signals.push(signal);
                child.kill()
            },
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(result.unwrap_err().contains("injected kill failure"));
        assert_eq!(signals, [libc::SIGHUP, libc::SIGKILL]);
        assert!(
            child.is_some(),
            "failed cleanup must retain the owned Child"
        );
        exited.store(true, Ordering::Release);
        reap_client(
            &mut child,
            Instant::now() + Duration::from_millis(40),
            |_, _| panic!("already reaped child must not be signalled"),
        )
        .unwrap();
        assert!(child.is_none());
    }

    #[test]
    fn unfinished_reader_and_unreaped_client_survive_bounded_cleanup_for_retry() {
        let exited = Arc::new(AtomicBool::new(false));
        let (release, blocked) = std::sync::mpsc::channel();
        let mut display = Display {
            child: Some(Box::new(FailingChild {
                exited: Arc::clone(&exited),
            })),
            master: None,
            writer: None,
            screen: Arc::new(Mutex::new(Screen::new())),
            stop: Arc::new(AtomicBool::new(false)),
            reader: Some(std::thread::spawn(move || {
                blocked.recv().map_err(io::Error::other)?;
                Ok(())
            })),
        };
        let start = Instant::now();
        let error = display
            .cleanup_by(start + Duration::from_millis(40))
            .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(error.contains("not confirmed reaped"));
        assert!(error.contains("reader did not finish"));
        assert!(display.child.is_some());
        assert!(
            display.reader.is_some(),
            "unfinished reader must not be detached"
        );
        exited.store(true, Ordering::Release);
        release.send(()).unwrap();
        display.cleanup().unwrap();
        assert!(display.child.is_none());
        assert!(display.reader.is_none());
    }
}
