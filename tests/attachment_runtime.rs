//! Real named runtimes and bridge; only the SSH executable is replaced.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

const CAPTURE_LIMIT: u64 = 8 * 1024 * 1024;
const CHECKED_PASTE: &str = "fence-paste ctrl+/";
const CHECKED_INPUT: &[u8] = b"\x1b[106;1:1u\x1b[200~fence-paste ctrl+/\x1b[201~\x1b[106;1:3u";

struct OwnedChild(Child);

impl OwnedChild {
    fn exited_by(&mut self, deadline: Instant) -> io::Result<bool> {
        loop {
            if self.0.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_and_reap(&mut self) -> io::Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0.kill()?;
        }
        self.0.wait()?;
        Ok(())
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Err(error) = self.kill_and_reap() {
            eprintln!("attachment runtime child cleanup failed: {error}");
        }
    }
}

struct Fixture {
    root: PathBuf,
    owned: bool,
    servers: Vec<(char, OwnedChild)>,
    deadline: Instant,
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

impl Fixture {
    fn new() -> Self {
        assert!(
            std::env::var_os("TMPDIR").is_some(),
            "runner must supply a short disk-backed TMPDIR"
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        // Register ownership before setup can fail; never remove a colliding path.
        let mut fixture = Self {
            root: std::env::temp_dir().join(format!("e{}", &id[..8])),
            owned: false,
            servers: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(22),
        };
        fs::create_dir(&fixture.root).unwrap();
        fixture.owned = true;
        fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();
        for dir in ["b", "p", "c", "h/l", "h/r", "s/l", "s/r", "d/l", "d/r", "t"] {
            fs::create_dir_all(fixture.root.join(dir)).unwrap();
        }
        for role in ['l', 'r'] {
            for socket in ["kitsune.sock", "kitsune-client.sock"] {
                let path = fixture.session_dir(role).join(socket);
                assert!(
                    path.as_os_str().as_bytes().len() < 104,
                    "supply a shorter disk-backed TMPDIR for Unix sockets: {path:?}"
                );
            }
            let prefix = if role == 'r' { "ctrl+a" } else { "ctrl+b" };
            let config = format!(
                "onboarding = false\n[terminal]\ndefault_shell = {}\nshell_mode = 'non_login'\n[keys]\nprefix = '{prefix}'\nnext_workspace = 'prefix+t'\n",
                serde_json::to_string(fixture.root.join("hold").to_str().unwrap()).unwrap()
            );
            fs::write(fixture.root.join(format!("{role}.toml")), config).unwrap();
        }
        // No startup files. The finite raw capture pipeline stays inside the owned
        // PTY process group; the shell otherwise blocks in read until EOF/HUP.
        fixture.executable("hold", &format!(
            "#!/bin/sh\nmarkers={}\ntrap 'printf stopped > \"$markers/exit-$$\"' 0\ntrap 'exit 0' HUP INT TERM\nprintf '%s' \"$$\" > \"$markers/shell-$$\"\nprintf 'fixture-ready\\n'\nwhile IFS= read -r line; do\n  [ \"$line\" = fixture-exit ] && exit 0\n  if [ \"$line\" = fixture-enhanced ]; then\n    /bin/stty raw -echo || exit 94\n    printf '\\033[>15u\\033[?2004hENHANCED-READY\\r\\n'\n    /bin/dd bs=1 count={} 2>/dev/null | /usr/bin/od -An -v -tx1 > \"$markers/checked-$$\"\n    /bin/dd bs=1 count=10 2>/dev/null | /usr/bin/od -An -v -tx1 >> \"$markers/checked-$$\"\n    /bin/stty sane || exit 95\n    printf '\\033[<u\\033[?2004lENHANCED-DONE\\r\\n'\n    continue\n  fi\n  printf 'seen:%s\\n' \"$line\"\ndone\n",
            quote(fixture.root.join("p").to_str().unwrap()),
            CHECKED_INPUT.len() - 10,
        ));
        symlink("/usr/bin/env", fixture.root.join("b/env")).unwrap();
        // Preserve the production quoted remote command verbatim. Both shells
        // exec, so the manager's owned SSH child becomes the actual bridge.
        fixture.executable("b/ssh", &format!(
            "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != -- ]; do shift; done\n[ \"$#\" -eq 3 ] || exit 91\nshift\ncase \"$1\" in fixture-remote|alias-self) ;; *) exit 92 ;; esac\ncase \"$2\" in *\"'client-bridge'\"*) kind=bridge ;; *\"'focus-workspace'\"*) kind=focus ;; *\"'describe'\"*) kind=describe ;; *) exit 93 ;; esac\nprintf '%s %s\\n' \"$kind\" \"$1\" >> {calls}\nprintf '%s' \"$$\" > {markers}/ssh-$$\nexec /usr/bin/env -i HOME={home} XDG_CONFIG_HOME={config} XDG_STATE_HOME={state} XDG_DATA_HOME={data} XDG_CACHE_HOME={cache} XDG_RUNTIME_DIR={runtime} TMPDIR={tmp} PATH={bin} SHELL=/bin/sh TERM=xterm-256color LANG=C LC_ALL=C /bin/sh -c \"$2\"\n",
            calls = quote(fixture.root.join("calls").to_str().unwrap()),
            markers = quote(fixture.root.join("p").to_str().unwrap()),
            home = quote(fixture.root.join("h/r").to_str().unwrap()),
            config = quote(fixture.root.join("c").to_str().unwrap()),
            state = quote(fixture.root.join("s/r").to_str().unwrap()),
            data = quote(fixture.root.join("d/r").to_str().unwrap()),
            cache = quote(fixture.root.join("h/r/cache").to_str().unwrap()),
            runtime = quote(fixture.root.join("h/r").to_str().unwrap()),
            tmp = quote(fixture.root.join("t").to_str().unwrap()),
            bin = quote(fixture.root.join("b").to_str().unwrap()),
        ));
        fixture
    }

    fn executable(&self, relative: &str, text: &str) {
        let path = self.root.join(relative);
        fs::write(&path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn session_dir(&self, role: char) -> PathBuf {
        self.root
            .join("c")
            .join(if cfg!(debug_assertions) {
                "kitsune-dev"
            } else {
                "kitsune"
            })
            .join("sessions")
            .join(role.to_string())
    }

    fn command(&self, role: char, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitsune"));
        // Do not inherit user routing, shell startup, config, agent, or SSH policy.
        command
            .env_clear()
            .args(["--session", &role.to_string()])
            .args(args)
            .current_dir(&self.root)
            .env("HOME", self.root.join(format!("h/{role}")))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_STATE_HOME", self.root.join(format!("s/{role}")))
            .env("XDG_DATA_HOME", self.root.join(format!("d/{role}")))
            .env("XDG_CACHE_HOME", self.root.join(format!("h/{role}/cache")))
            .env("XDG_RUNTIME_DIR", self.root.join(format!("h/{role}")))
            .env("TMPDIR", self.root.join("t"))
            .env(
                "KITSUNE_CONFIG_PATH",
                self.root.join(format!("{role}.toml")),
            )
            .env("KITSUNE_LOG", "error")
            .env("PATH", self.root.join("b"))
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        command
    }

    fn start(&mut self, role: char) {
        let mut command = self.command(role, &["server"]);
        command
            .stdout(File::create(self.root.join(format!("{role}.out"))).unwrap())
            .stderr(File::create(self.root.join(format!("{role}.err"))).unwrap());
        self.servers
            .push((role, OwnedChild(command.spawn().unwrap())));
    }

    fn capture(&self, role: char, args: &[&str], deadline: Instant) -> Result<Output, String> {
        let stdout = self.root.join("o");
        let stderr = self.root.join("e");
        let mut command = self.command(role, args);
        command
            .stdout(File::create(&stdout).map_err(|e| e.to_string())?)
            .stderr(File::create(&stderr).map_err(|e| e.to_string())?);
        let mut child = OwnedChild(command.spawn().map_err(|e| e.to_string())?);
        let deadline = deadline.min(Instant::now() + Duration::from_secs(2));
        let status = loop {
            for path in [&stdout, &stderr] {
                if fs::metadata(path).map_err(|e| e.to_string())?.len() > CAPTURE_LIMIT {
                    return Err(format!("capture limit exceeded: {role} {args:?}"));
                }
            }
            if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(format!("command watchdog expired: {role} {args:?}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let bounded_read = |path: &PathBuf| -> Result<Vec<u8>, String> {
            let mut bytes = Vec::new();
            File::open(path)
                .map_err(|e| e.to_string())?
                .take(CAPTURE_LIMIT + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() as u64 > CAPTURE_LIMIT {
                return Err(format!("capture limit exceeded: {path:?}"));
            }
            Ok(bytes)
        };
        Ok(Output {
            status,
            stdout: bounded_read(&stdout)?,
            stderr: bounded_read(&stderr)?,
        })
    }

    fn cli(&self, role: char, args: &[&str]) -> Output {
        assert!(
            Instant::now() < self.deadline,
            "workflow exceeded its 22-second budget"
        );
        for (role, _) in &self.servers {
            for suffix in ["out", "err"] {
                assert!(
                    fs::metadata(self.root.join(format!("{role}.{suffix}")))
                        .unwrap()
                        .len()
                        <= CAPTURE_LIMIT
                );
            }
        }
        self.capture(role, args, self.deadline).unwrap()
    }

    fn ok(&self, role: char, args: &[&str]) -> Value {
        let output = self.cli(role, args);
        assert!(output.status.success(), "{role} {args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{role} {args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn poll(&self, label: &str, mut check: impl FnMut() -> bool) {
        loop {
            if check() {
                return;
            }
            assert!(Instant::now() < self.deadline, "timed out: {label}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn describe(&self, role: char) -> Value {
        self.ok(role, &["api", "describe"])["result"]["runtime"].clone()
    }

    fn attachment(&self, operation: &str, id: &str, generation: &str, extra: &[&str]) -> Value {
        let mut args = vec!["attachment", operation, id, "--generation", generation];
        args.extend_from_slice(extra);
        self.ok('l', &args)["result"].clone()
    }

    fn write(&self, id: &str, generation: &str, bytes: &[u8]) {
        let encoded = STANDARD.encode(bytes);
        let result = self.attachment("write", id, generation, &["--data-base64", &encoded]);
        assert_eq!(result["accepted_bytes"].as_u64(), Some(bytes.len() as u64));
    }

    fn checked_input(&self) -> Vec<u8> {
        let files: Vec<_> = fs::read_dir(self.root.join("p"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("checked-"))
            .collect();
        assert!(
            files.len() <= 1,
            "only the old workspace may enter raw capture"
        );
        let Some(file) = files.first() else {
            return Vec::new();
        };
        assert!(
            file.metadata().unwrap().len() <= 1024,
            "raw byte proof must remain bounded"
        );
        fs::read_to_string(file.path())
            .unwrap()
            .split_whitespace()
            .map(|hex| u8::from_str_radix(hex, 16).unwrap())
            .collect()
    }

    fn expect_checked_input(&self, label: &str, expected: &[u8]) {
        let deadline = self.deadline;
        loop {
            let actual = self.checked_input();
            if actual == expected {
                return;
            }
            let mismatch = actual
                .iter()
                .zip(expected)
                .position(|(actual, expected)| actual != expected)
                .or_else(|| {
                    (actual.len() != expected.len()).then_some(actual.len().min(expected.len()))
                });
            assert!(Instant::now() < deadline,
                "{label}: first differing byte {mismatch:?}; expected {} bytes {expected:02x?}; captured {} bytes {actual:02x?}",
                expected.len(), actual.len());
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn live_markers(&self, prefix: &str) -> io::Result<Vec<i32>> {
        let markers = self.root.join("p");
        if !markers.exists() {
            return Ok(Vec::new());
        }
        let mut live = Vec::new();
        for entry in fs::read_dir(markers)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(prefix) {
                continue;
            }
            let Some((kind, raw)) = name.split_once('-') else {
                continue;
            };
            if !matches!(kind, "shell" | "ssh") {
                continue;
            }
            let pid: i32 = raw.parse().map_err(io::Error::other)?;
            if pid <= 0 {
                return Err(io::Error::other("invalid owned PID marker"));
            }
            // Observation only, never a terminating signal. PID reuse is handled
            // conservatively as still live; no recorded PID is killed by this test.
            if unsafe { libc::kill(pid, 0) } == 0 {
                live.push(pid);
            } else if io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(live)
    }

    fn cleanup(&mut self) -> Result<(), String> {
        if !self.owned {
            return Ok(());
        }
        let mut errors = Vec::new();
        // Local first: manager Drop must cancel/join SSH before remote shutdown.
        for index in 0..self.servers.len() {
            let role = self.servers[index].0;
            if matches!(self.servers[index].1 .0.try_wait(), Ok(Some(_))) {
                continue;
            }
            let _ = self.capture(
                role,
                &["server", "stop"],
                Instant::now() + Duration::from_secs(1),
            );
            let child = &mut self.servers[index].1;
            if !child
                .exited_by(Instant::now() + Duration::from_millis(500))
                .unwrap_or(false)
            {
                // This is our direct, unreaped Child, not a marker/guessed PID.
                unsafe {
                    libc::kill(child.0.id() as i32, libc::SIGINT);
                }
                if !child
                    .exited_by(Instant::now() + Duration::from_millis(500))
                    .unwrap_or(false)
                {
                    if let Err(error) = child.kill_and_reap() {
                        errors.push(error.to_string());
                    }
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.live_markers("") {
                Ok(live) if live.is_empty() => break,
                Ok(live) if Instant::now() >= deadline => {
                    errors.push(format!(
                        "owned shell/helper PIDs not confirmed stopped: {live:?}"
                    ));
                    break;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(20)),
                Err(error) => {
                    errors.push(error.to_string());
                    break;
                }
            }
        }
        if errors.is_empty() {
            match fs::remove_dir_all(&self.root) {
                Ok(()) => {
                    self.owned = false;
                    return Ok(());
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        // The outer run's EXIT trap must retain its parent too. Append rather
        // than replacing evidence from an earlier explicit cleanup/Drop attempt.
        let marker = self
            .root
            .parent()
            .expect("fixture has a TMPDIR parent")
            .join("attachment-runtime-cleanup-failed");
        let record = format!(
            "{}: owned-process cleanup or fixture removal could not be verified; retain the enclosing run until active ownership is checked\n",
            self.root.display()
        );
        if let Err(error) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&marker)
            .and_then(|mut file| file.write_all(record.as_bytes()))
        {
            errors.push(format!(
                "could not write cleanup-failure marker {}: {error}",
                marker.display()
            ));
        }
        Err(format!(
            "retaining bounded fixture {} until owned-process cleanup can be verified: {}",
            self.root.display(),
            errors.join("; ")
        ))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("{error}");
        }
    }
}

fn frame_bytes(frame: &Value) -> Vec<u8> {
    let bytes = STANDARD
        .decode(frame["data_base64"].as_str().unwrap())
        .unwrap();
    assert!(!bytes.is_empty());
    assert!(bytes.contains(&0x1b), "actual renderer must produce ANSI");
    bytes
}

#[test]
fn managed_attachment_runs_actual_bridge_and_preserves_remote_native_input_and_workloads() {
    let mut fixture = Fixture::new();
    fixture.start('l');
    fixture.start('r');
    for role in ['l', 'r'] {
        fixture.poll("private runtime readiness", || {
            let output = fixture.cli(role, &["api", "describe"]);
            output.status.success()
        });
    }
    let local = fixture.describe('l');
    let remote = fixture.describe('r');
    assert_eq!(local["session"], "l");
    assert_eq!(remote["session"], "r");
    assert_eq!(local["workspaces"], json!([]));
    assert_eq!(
        remote["workspaces"],
        json!([]),
        "discovery must not bootstrap a shell"
    );
    assert!(fs::read_dir(fixture.root.join("p"))
        .unwrap()
        .next()
        .is_none());
    assert_eq!(remote["embedded_attachment"]["version"], 1);
    assert_eq!(remote["attachment_stream"]["version"], 1);
    assert_eq!(remote["attachment_control"]["version"], 1);
    assert_eq!(remote["attachment_input_fence"]["version"], 1);
    let owner = remote["incarnation"].as_str().unwrap();
    assert_ne!(local["incarnation"], remote["incarnation"]);
    let cwd = fixture.root.to_str().unwrap();
    let first = fixture.ok(
        'r',
        &[
            "workspace",
            "create",
            "--cwd",
            cwd,
            "--label",
            "one",
            "--focus",
        ],
    );
    let second = fixture.ok(
        'r',
        &[
            "workspace",
            "create",
            "--cwd",
            cwd,
            "--label",
            "two",
            "--focus",
        ],
    );
    let first_id = first["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap();
    let second_id = second["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap();
    let first_pane = first["result"]["root_pane"]["pane_id"].as_str().unwrap();
    let second_pane = second["result"]["root_pane"]["pane_id"].as_str().unwrap();
    assert_ne!(first_id, second_id);
    assert_eq!(fixture.describe('r')["focused_workspace_id"], second_id);
    let binary = fs::canonicalize(env!("CARGO_BIN_EXE_kitsune")).unwrap();
    let opened = fixture.ok(
        'l',
        &[
            "attachment",
            "open",
            "fixture-remote",
            "--remote-session",
            "r",
            "--expected-incarnation",
            owner,
            "--binary",
            binary.to_str().unwrap(),
        ],
    );
    let info = &opened["result"]["attachment"];
    let id = info["attachment_id"].as_str().unwrap();
    let generation = info["generation"].as_u64().unwrap().to_string();
    fixture.poll("actual guarded bridge admission and full frame", || {
        let result = fixture.attachment("inspect", id, &generation, &[]);
        let info = &result["attachment"];
        assert_ne!(info["phase"], "failed", "{info}");
        info["phase"] == "ready"
    });
    let page = fixture.attachment("read", id, &generation, &[]);
    assert_eq!(page["reset_required"], false);
    assert_eq!(page["attachment"]["discovered_incarnation"], owner);
    assert_eq!(
        page["attachment"]["observed_geometry"],
        json!({"cols":80,"rows":24})
    );
    let frames = page["frames"].as_array().unwrap();
    assert!(!frames.is_empty());
    assert_eq!(frames[0]["full"], true);
    assert_eq!(frames[0]["cols"], 80);
    assert_eq!(frames[0]["rows"], 24);
    frame_bytes(&frames[0]);
    let old_cursor = page["next_cursor"].as_u64().unwrap();
    let listed = fixture.ok('l', &["attachment", "list"]);
    assert_eq!(listed["result"]["attachments"].as_array().unwrap().len(), 1);
    // The local runtime uses ctrl+b. Only the remote's ctrl+a prefix+t can
    // wrap its second workspace to the first; assert state, not screen heuristics.
    fixture.write(id, &generation, &[0x01, b't']);
    fixture.poll("remote-native prefix binding", || {
        fixture.describe('r')["focused_workspace_id"] == first_id
    });
    assert_eq!(fixture.describe('l')["workspaces"], json!([]));
    fixture.write(id, &generation, b"attachment-marker\r");
    fixture.poll("attachment input reached configured remote shell", || {
        let output = fixture.cli('r', &["pane", "read", first_pane, "--format", "text"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("seen:attachment-marker")
    });
    fixture.attachment("resize", id, &generation, &["--cols", "90", "--rows", "30"]);
    fixture.poll("resized actual full repaint with shell output", || {
        let page = fixture.attachment("read", id, &generation, &[]);
        page["frames"].as_array().unwrap().iter().any(|frame| {
            frame["full"] == true
                && frame["cols"] == 90
                && frame["rows"] == 30
                && frame["cursor"].as_u64().unwrap() > old_cursor
                && frame_bytes(frame)
                    .windows(b"seen:attachment-marker".len())
                    .any(|part| part == b"seen:attachment-marker")
        })
    });
    // Switch only this old workspace's shell to raw enhanced-keyboard/paste mode.
    // Its capture blocks awaiting the held j key's release, which only the actual
    // bridge/server InputFence path can supply before auxiliary workspace focus.
    // The earlier typed command left a physical Enter press owned by the bridge.
    // Balance it while releases still encode to no bytes in legacy mode. Start
    // the raw-mode command as paste, so its newline creates no new held Enter.
    // Otherwise the fence correctly releases Enter as well as j, in either order.
    assert_eq!(
        fixture.attachment("inspect", id, &generation, &[])["attachment"]["modes"]
            ["kitty_report_all"],
        false
    );
    fixture.write(id, &generation, b"\x1b[13;1:3u");
    let enable = "fixture-enhanced\n";
    let prepared = fixture.attachment("paste", id, &generation, &["--text", enable]);
    assert_eq!(
        prepared["accepted_bytes"].as_u64(),
        Some(enable.len() as u64)
    );
    fixture.poll(
        "old workspace requests enhanced keyboard and bracketed paste",
        || {
            let output = fixture.cli('r', &["pane", "read", first_pane, "--format", "text"]);
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("ENHANCED-READY")
                && fixture.attachment("inspect", id, &generation, &[])["attachment"]["modes"]
                    ["kitty_report_all"]
                    == true
        },
    );
    fixture.write(id, &generation, b"\x1b[106u");
    let pasted = fixture.attachment("paste", id, &generation, &["--text", CHECKED_PASTE]);
    assert_eq!(
        pasted["accepted_bytes"].as_u64(),
        Some(CHECKED_PASTE.len() as u64)
    );
    fixture.expect_checked_input(
        "old PTY physically consumed held press and literal bracketed paste",
        &CHECKED_INPUT[..CHECKED_INPUT.len() - 10],
    );
    let operation = fixture.attachment(
        "focus",
        id,
        &generation,
        &["--expected-incarnation", owner, "--workspace-id", second_id],
    );
    let operation_id = operation["operation"]["operation_id"].as_str().unwrap();
    fixture.poll(
        "checked remote workspace focus succeeds after input fence ACK",
        || {
            let result = fixture.attachment(
                "focus-status",
                id,
                &generation,
                &["--operation-id", operation_id],
            );
            let state = &result["status"]["state"];
            assert!(
                !matches!(state.as_str(), Some("failed" | "superseded")),
                "{result}"
            );
            state == "succeeded"
        },
    );
    assert_eq!(fixture.describe('r')["focused_workspace_id"], second_id);
    fixture.expect_checked_input(
        "checked keyup reached the old PTY exactly once",
        CHECKED_INPUT,
    );
    assert_eq!(fixture.checked_input(), CHECKED_INPUT);
    fixture.write(id, &generation, b"after-fence-two\r");
    fixture.poll(
        "input continues in the newly focused remote workspace",
        || {
            let output = fixture.cli('r', &["pane", "read", second_pane, "--format", "text"]);
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("seen:after-fence-two")
        },
    );
    let old = fixture.cli('r', &["pane", "read", first_pane, "--format", "text"]);
    assert!(old.status.success(), "{old:?}");
    assert!(
        !String::from_utf8(old.stdout)
            .unwrap()
            .contains("after-fence-two"),
        "post-fence input must not retarget the old workspace"
    );
    let calls = fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| *line == "bridge fixture-remote")
            .count(),
        1,
        "exactly one bridge, no retry/fallback"
    );
    assert!(calls.lines().any(|line| line == "describe fixture-remote"));
    assert_eq!(
        calls
            .lines()
            .filter(|line| *line == "focus fixture-remote")
            .count(),
        1,
        "one checked mutation, no retries"
    );
    assert!(calls.lines().all(|line| matches!(
        line,
        "describe fixture-remote" | "bridge fixture-remote" | "focus fixture-remote"
    )));
    fixture.attachment("close", id, &generation, &[]);
    fixture.poll("close completes worker cleanup", || {
        let info = fixture.attachment("inspect", id, &generation, &[]);
        assert_ne!(info["attachment"]["phase"], "failed", "{info}");
        info["attachment"]["phase"] == "closed"
    });
    assert!(
        fixture.live_markers("ssh-").unwrap().is_empty(),
        "closed must follow helper reaping"
    );
    // Completion-based inventory refresh may legitimately race with close. After
    // cleanup there must be exactly one bridge and no further SSH operations.
    let calls = fs::read_to_string(fixture.root.join("calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| *line == "bridge fixture-remote")
            .count(),
        1
    );
    assert!(calls.lines().all(|line| matches!(
        line,
        "describe fixture-remote" | "bridge fixture-remote" | "focus fixture-remote"
    )));
    let after = fixture.describe('r');
    assert_eq!(after["incarnation"], owner);
    let ids: Vec<_> = after["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|ws| ws["workspace_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [first_id, second_id]);
    for (pane, marker) in [
        (first_pane, "after-close-one"),
        (second_pane, "after-close-two"),
    ] {
        let output = fixture.cli('r', &["pane", "send-text", pane, marker]);
        assert!(output.status.success(), "{output:?}");
        let output = fixture.cli('r', &["pane", "send-keys", pane, "enter"]);
        assert!(output.status.success(), "{output:?}");
        fixture.poll("remote workloads remain usable after close", || {
            let output = fixture.cli('r', &["pane", "read", pane, "--format", "text"]);
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .contains(&format!("seen:{marker}"))
        });
    }
    let rejected = fixture.cli(
        'l',
        &[
            "attachment",
            "open",
            "alias-self",
            "--remote-session",
            "r",
            "--expected-incarnation",
            local["incarnation"].as_str().unwrap(),
            "--binary",
            binary.to_str().unwrap(),
        ],
    );
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    let error: Value = serde_json::from_slice(&rejected.stderr).unwrap();
    assert_eq!(error["error"]["code"], "attachment_self_owner");
    assert_eq!(
        fs::read_to_string(fixture.root.join("calls")).unwrap(),
        calls,
        "self-owner rejection must precede SSH"
    );
    assert_eq!(fixture.describe('l')["workspaces"], json!([]));
    fixture.cleanup().unwrap();
}
