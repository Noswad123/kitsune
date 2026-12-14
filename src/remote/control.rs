//! Bounded, one-shot SSH control. This is not an attachment or connection manager.

mod validation;

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

const STDOUT_LIMIT: usize = 1024 * 1024;
const STDERR_LIMIT: usize = 64 * 1024;
const EXECUTION_BUDGET: Duration = Duration::from_secs(10);

// Unlike the local environment, the remote environment cannot be enumerated
// without running another command. Clear every known routing/reporting override.
const REMOTE_ENV_KEYS: &[&str] = &[
    "KITSUNE_SOCKET_PATH",
    "KITSUNE_CLIENT_SOCKET_PATH",
    "KITSUNE_SESSION",
    "KITSUNE_PANE_ID",
    "KITSUNE_TAB_ID",
    "KITSUNE_WORKSPACE_ID",
    "KITSUNE_BIN_PATH",
    "KITSUNE_ENV",
    "KITSUNE_CONFIG_PATH",
    "KITSUNE_REATTACH_COMMAND",
    "KITSUNE_REMOTE_KEYBINDINGS",
    "KITSUNE_INTEGRATION_SOURCE",
    "KITSUNE_INTEGRATION_REPORT_COMMAND",
    "KITSUNE_AGENT_MANAGEMENT",
    "KITSUNE_INTEGRATION_ID",
    "KITSUNE_STARTUP_CWD",
    "KITSUNE_RENDER_ENCODING",
];

#[derive(Debug, Clone)]
pub(crate) struct Endpoint {
    target: String,
    session: String,
    binary: String,
    #[cfg(test)]
    ssh_program: Option<std::path::PathBuf>,
}

impl Endpoint {
    #[cfg(test)]
    pub(crate) fn with_ssh_program(mut self, program: std::path::PathBuf) -> Self {
        self.ssh_program = Some(program);
        self
    }

    pub(super) fn stream_command(&self, args: &[String]) -> Command {
        let mut argv = remote_prefix(self);
        argv.extend_from_slice(args);
        let mut command = ssh_base(self);
        for option in [
            "EscapeChar=none",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=3",
        ] {
            command.args(["-o", option]);
        }
        command.args(["--", &self.target, &quoted_command(&argv)]);
        strip_local_environment(&mut command);
        command
    }

    pub(crate) fn new(
        target: String,
        session: String,
        binary: String,
    ) -> Result<Self, ControlError> {
        if target.is_empty()
            || target.len() > 256
            || target.starts_with('-')
            || !target.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'@' | b'.' | b'_' | b'-' | b':' | b'[' | b']' | b'%')
            })
        {
            return Err(ControlError::new(
                "invalid_target",
                "expected an SSH alias or user@host (at most 256 ASCII bytes)",
            ));
        }
        crate::session::validate_name(&session)
            .map_err(|message| ControlError::new("invalid_session", message))?;
        bounded_input(&binary, 4096, "invalid_binary")?;
        // env treats NAME=VALUE as an assignment even after its option terminator.
        if binary.starts_with('-') || binary.contains('=') {
            return Err(ControlError::new(
                "invalid_binary",
                "executable must not begin with '-' or contain an env assignment ('=')",
            ));
        }
        Ok(Self {
            target,
            session,
            binary,
            #[cfg(test)]
            ssh_program: None,
        })
    }
}

#[derive(Debug)]
pub(crate) enum ControlOperation {
    Describe,
    FocusTarget {
        target: crate::api::schema::RuntimeFocusTarget,
        expected_incarnation: String,
    },
    FocusWorkspace {
        workspace_id: String,
        expected_incarnation: String,
    },
}

impl ControlOperation {
    fn validate(&self) -> Result<(), ControlError> {
        if let Self::FocusTarget {
            target,
            expected_incarnation,
        } = self
        {
            bounded_input(expected_incarnation, 256, "invalid_incarnation")?;
            if !target.valid_tokens() {
                return Err(ControlError::new(
                    "invalid_target",
                    "focus target must contain bounded exact IDs and generation",
                ));
            }
        }
        if let Self::FocusWorkspace {
            workspace_id,
            expected_incarnation,
        } = self
        {
            bounded_input(workspace_id, 256, "invalid_workspace_id")?;
            bounded_input(expected_incarnation, 256, "invalid_incarnation")?;
        }
        Ok(())
    }

    fn request_id(&self) -> &'static str {
        match self {
            Self::Describe => "cli:api:describe",
            Self::FocusTarget { .. } => "cli:api:focus-target",
            Self::FocusWorkspace { .. } => "cli:api:focus-workspace",
        }
    }

    fn after_spawn(&self, error: ControlError) -> ControlError {
        match self {
            Self::Describe => error,
            Self::FocusWorkspace { .. } | Self::FocusTarget { .. } => ControlError::new(
                "remote_outcome_unknown",
                format!(
                    "remote focus outcome is unknown; do not retry automatically: {}",
                    error.message
                ),
            ),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ControlError {
    pub code: &'static str,
    pub message: String,
}

impl ControlError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ControlError {}

fn bounded_input(value: &str, limit: usize, code: &'static str) -> Result<(), ControlError> {
    if value.is_empty() || value.len() > limit || value.chars().any(char::is_control) {
        return Err(ControlError::new(
            code,
            format!(
                "value must be nonempty, at most {limit} bytes, and contain no control characters"
            ),
        ));
    }
    Ok(())
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn remote_prefix(endpoint: &Endpoint) -> Vec<String> {
    let mut argv = vec!["exec".to_owned(), "env".to_owned()];
    for key in REMOTE_ENV_KEYS {
        argv.extend(["-u".to_owned(), (*key).to_owned()]);
    }
    argv.push("--".to_owned());
    super::binary::append_command(&mut argv, &endpoint.binary);
    argv.push(format!("--session={}", endpoint.session));
    argv
}

fn remote_command(endpoint: &Endpoint, operation: &ControlOperation) -> String {
    let mut argv = remote_prefix(endpoint);
    argv.push("api".to_owned());
    match operation {
        ControlOperation::Describe => argv.push("describe".to_owned()),
        ControlOperation::FocusTarget {
            target,
            expected_incarnation,
        } => argv.extend([
            "focus-target".to_owned(),
            format!("--expected-incarnation={expected_incarnation}"),
            format!("--target={}", serde_json::json!(target)),
        ]),
        ControlOperation::FocusWorkspace {
            workspace_id,
            expected_incarnation,
        } => argv.extend([
            "focus-workspace".to_owned(),
            format!("--expected-incarnation={expected_incarnation}"),
            "--".to_owned(),
            workspace_id.clone(),
        ]),
    }
    quoted_command(&argv)
}

fn quoted_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn ssh_base(_endpoint: &Endpoint) -> Command {
    let program = std::ffi::OsStr::new("ssh");
    #[cfg(test)]
    let program = _endpoint
        .ssh_program
        .as_deref()
        .map(std::path::Path::as_os_str)
        .unwrap_or(program);
    let mut command = Command::new(program);
    command.arg("-T");
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "CheckHostIP=no",
        "UpdateHostKeys=no",
        "ConnectTimeout=5",
        "ConnectionAttempts=1",
        "ControlMaster=no",
        "ControlPath=none",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "PermitLocalCommand=no",
    ] {
        command.args(["-o", option]);
    }
    command
}

fn ssh_command(endpoint: &Endpoint, operation: &ControlOperation) -> Command {
    let mut command = ssh_base(endpoint);
    command.args(["--", &endpoint.target, &remote_command(endpoint, operation)]);
    command
}

fn strip_local_environment(command: &mut Command) {
    let mut keys: Vec<_> = std::env::vars_os().map(|(key, _)| key).collect();
    keys.extend(command.get_envs().map(|(key, _)| key.to_owned()));
    for key in keys {
        if key.to_string_lossy().starts_with("KITSUNE_") {
            command.env_remove(key);
        }
    }
}

pub(crate) fn execute(
    endpoint: &Endpoint,
    operation: &ControlOperation,
    cancelled: &AtomicBool,
) -> Result<Value, ControlError> {
    let started = Instant::now();
    operation.validate()?;
    run(
        ssh_command(endpoint, operation),
        endpoint,
        operation,
        cancelled,
        started,
        EXECUTION_BUDGET,
        crate::platform::nonblocking_child_pipes,
    )
}

fn check_execution(
    cancelled: &AtomicBool,
    started: Instant,
    budget: Duration,
) -> Result<(), ControlError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(ControlError::new(
            "remote_cancelled",
            "remote operation cancelled",
        ));
    }
    if started.elapsed() >= budget {
        return Err(ControlError::new(
            "remote_deadline",
            "remote operation exceeded its execution deadline",
        ));
    }
    Ok(())
}

/// Only called with a fully validated envelope. A rejection is a known terminal
/// outcome, even if cancellation or the deadline became observable in validation.
fn complete_response(
    value: Value,
    cancelled: &AtomicBool,
    started: Instant,
    budget: Duration,
) -> Result<Value, ControlError> {
    if value.get("error").is_none() {
        check_execution(cancelled, started, budget)?;
    }
    Ok(value)
}

type PipeSetup = fn(&std::process::ChildStdout, &std::process::ChildStderr) -> io::Result<()>;

fn run(
    mut command: Command,
    endpoint: &Endpoint,
    operation: &ControlOperation,
    cancelled: &AtomicBool,
    started: Instant,
    budget: Duration,
    setup: PipeSetup,
) -> Result<Value, ControlError> {
    operation.validate()?;
    check_execution(cancelled, started, budget)?;
    // Also remove explicitly injected overrides in private test commands.
    strip_local_environment(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    check_execution(cancelled, started, budget)?;
    let mut process = crate::platform::OwnedProcessGroup::spawn(&mut command).map_err(|error| {
        let code = if error.kind() == io::ErrorKind::Unsupported {
            "remote_unsupported"
        } else {
            "remote_spawn_failed"
        };
        ControlError::new(code, diagnostic(error.to_string().as_bytes()))
    })?;
    // The guard precedes all fallible post-spawn setup, including both pipe hooks.
    let outcome = (|| {
        check_execution(cancelled, started, budget)?;
        let mut stdout = process
            .child
            .stdout
            .take()
            .ok_or_else(|| ControlError::new("remote_io", "missing child stdout pipe"))?;
        let mut stderr = process
            .child
            .stderr
            .take()
            .ok_or_else(|| ControlError::new("remote_io", "missing child stderr pipe"))?;
        setup(&stdout, &stderr).map_err(io_error)?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut out_eof = false;
        let mut err_eof = false;
        let mut exited = false;
        loop {
            check_execution(cancelled, started, budget)?;
            let out_progress = read_chunk(&mut stdout, &mut out, &mut out_eof, STDOUT_LIMIT)?;
            check_execution(cancelled, started, budget)?;
            let err_progress = read_chunk(&mut stderr, &mut err, &mut err_eof, STDERR_LIMIT)?;
            check_execution(cancelled, started, budget)?;
            if out.len() + err.len() > STDOUT_LIMIT + STDERR_LIMIT {
                return Err(ControlError::new(
                    "remote_output_limit",
                    "combined remote output exceeded limit",
                ));
            }
            if !exited {
                exited = process.has_exited().map_err(io_error)?;
            }
            if exited && out_eof && err_eof {
                let status = process.finish().map_err(io_error)?;
                let value = validation::response(endpoint, operation, status, &out, &err)?;
                return complete_response(value, cancelled, started, budget);
            }
            if !out_progress && !err_progress {
                std::thread::sleep(
                    Duration::from_millis(2).min(budget.saturating_sub(started.elapsed())),
                );
            }
        }
    })();
    // Kill the owned group even on success: a descendant may have closed its pipes.
    drop(process);
    outcome.map_err(|error| operation.after_spawn(error))
}

fn io_error(error: io::Error) -> ControlError {
    ControlError::new("remote_io", diagnostic(error.to_string().as_bytes()))
}

/// One read per stream per turn, even during a continuous flood or EINTR storm.
fn read_chunk(
    pipe: &mut impl Read,
    bytes: &mut Vec<u8>,
    eof: &mut bool,
    limit: usize,
) -> Result<bool, ControlError> {
    if *eof {
        return Ok(false);
    }
    let mut chunk = [0; 8192];
    let length = chunk.len().min(limit.saturating_sub(bytes.len()) + 1);
    match pipe.read(&mut chunk[..length]) {
        Ok(0) => {
            *eof = true;
            Ok(true)
        }
        Ok(count) => {
            if count > limit.saturating_sub(bytes.len()) {
                return Err(ControlError::new(
                    "remote_output_limit",
                    "remote output exceeded stream limit",
                ));
            }
            bytes.extend_from_slice(&chunk[..count]);
            Ok(true)
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(io_error(error)),
    }
}

fn diagnostic(bytes: &[u8]) -> String {
    let mut result = String::new();
    for character in String::from_utf8_lossy(bytes).chars() {
        let escaped = if character.is_control() {
            character.escape_default().to_string()
        } else {
            character.to_string()
        };
        if result.len() + escaped.len() > 4096 {
            break;
        }
        result.push_str(&escaped);
    }
    result
}

#[cfg(test)]
mod tests;
