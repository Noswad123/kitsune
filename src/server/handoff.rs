#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Child, Command};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tracing::{info, warn};

#[cfg(unix)]
const HANDOFF_VERSION: u32 = 1;
#[cfg(unix)]
const READY_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(unix)]
const OWNED_ACK_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(unix)]
pub(crate) const MAX_FDS_PER_HANDOFF: usize = 64;
#[cfg(unix)]
pub(crate) const MAX_REPLAY_BYTES_PER_PANE: usize = 8 * 1024;
#[cfg(unix)]
pub(crate) const COMMIT_TIMEOUT: Duration = READY_TIMEOUT;

#[cfg(unix)]
#[derive(Serialize, Deserialize)]
pub(crate) struct HandoffManifest {
    pub version: u32,
    pub source_version: String,
    pub source_protocol: u32,
    pub expected_version: Option<String>,
    pub expected_protocol: Option<u32>,
    pub snapshot: crate::persist::SessionSnapshot,
    pub panes: Vec<crate::handoff_runtime::HandoffRuntimeState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<super::handoff_routing::HandoffRouting>,
}

#[cfg(unix)]
pub(crate) struct ReceivedHandoff {
    pub manifest: HandoffManifest,
    pub fds: Vec<RawFd>,
    pub stream: UnixStream,
}

#[cfg(unix)]
pub(crate) fn handoff_socket_path() -> PathBuf {
    crate::session::data_dir().join(format!("kitsune-handoff-{}.sock", std::process::id()))
}

#[cfg(unix)]
pub(crate) fn spawn_handoff_import(
    import_exe: Option<&Path>,
    socket_path: &Path,
    token: &str,
) -> io::Result<Child> {
    let fallback_exe;
    let exe = if let Some(import_exe) = import_exe {
        import_exe
    } else {
        fallback_exe = std::env::current_exe().map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("failed to determine kitsune executable path: {err}"),
            )
        })?;
        &fallback_exe
    };
    let mut command = Command::new(exe);
    command
        .arg("server")
        .arg("--handoff-import")
        .arg(socket_path)
        .arg(token)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if crate::session::explicit_session_requested() {
        // The import child no longer has the original `--session` argument, so
        // stale socket overrides must not mask the inherited KITSUNE_SESSION.
        command
            .env_remove(crate::api::SOCKET_PATH_ENV_VAR)
            .env_remove(crate::server::socket_paths::CLIENT_SOCKET_PATH_ENV_VAR);
    }
    crate::platform::detach_server_daemon_command(&mut command);
    command.spawn().map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "failed to spawn handoff import server at {}: {err}",
                exe.display()
            ),
        )
    })
}

#[cfg(unix)]
pub(crate) fn cleanup_failed_import_child(child: &mut Child) {
    let pid = child.id();
    match child.try_wait() {
        Ok(Some(status)) => {
            info!(pid, status = %status, "handoff import server exited during rollback");
            return;
        }
        Ok(None) => {}
        Err(err) => {
            warn!(pid, err = %err, "failed to inspect handoff import server before rollback");
        }
    }

    if let Err(err) = child.kill() {
        warn!(pid, err = %err, "failed to kill handoff import server during rollback");
    }
    match child.wait() {
        Ok(status) => {
            info!(pid, status = %status, "handoff import server reaped during rollback");
        }
        Err(err) => {
            warn!(pid, err = %err, "failed to reap handoff import server during rollback");
        }
    }
}

#[cfg(unix)]
pub(crate) fn bind_listener(socket_path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)?;
    listener.set_nonblocking(true)?;
    restrict_socket_permissions(socket_path)?;
    Ok(listener)
}

#[cfg(unix)]
pub(crate) fn accept_and_validate_on(
    listener: UnixListener,
    socket_path: &Path,
    token: &str,
    manifest: &HandoffManifest,
) -> io::Result<UnixStream> {
    let (mut stream, _) = accept_with_timeout(&listener, READY_TIMEOUT)?;
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    stream.set_write_timeout(Some(READY_TIMEOUT))?;
    let token_line = read_line_unbuffered(&mut stream)?;
    if token_line.trim_end() != token {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "handoff import token mismatch",
        ));
    }

    serde_json::to_writer(&mut stream, manifest).map_err(io::Error::other)?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    let validated = read_line_unbuffered(&mut stream)?;
    if validated.trim_end() != "validated" {
        return Err(io::Error::other("handoff import did not validate manifest"));
    }
    let _ = std::fs::remove_file(socket_path);
    Ok(stream)
}

#[cfg(unix)]
pub(crate) fn send_fds_and_wait_restored(stream: &mut UnixStream, fds: &[RawFd]) -> io::Result<()> {
    if fds.len() > MAX_FDS_PER_HANDOFF {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("handoff supports at most {MAX_FDS_PER_HANDOFF} pane file descriptors at once"),
        ));
    }
    send_fds(stream, fds)?;

    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    let restored = read_line_unbuffered(&mut *stream)?;
    if restored.trim_end() != "restored" {
        return Err(io::Error::other(
            "handoff import did not report restored runtimes",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn wait_ready(stream: &mut UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    let ready = read_line_unbuffered(&mut *stream)?;
    if ready.trim_end() != "ready" {
        return Err(io::Error::other("handoff import did not report ready"));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn report_committed(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(b"committed\n")?;
    stream.flush()
}

#[cfg(unix)]
pub(crate) fn wait_owned_ack(stream: &mut UnixStream) {
    if let Err(err) = stream.set_read_timeout(Some(OWNED_ACK_TIMEOUT)) {
        warn!(err = %err, "failed to set handoff ownership ack timeout");
        return;
    }
    match read_line_unbuffered(&mut *stream) {
        Ok(owned) if owned.trim_end() == "owned" => {}
        Ok(other) => {
            warn!(
                response = %other.trim_end(),
                "handoff import sent unexpected ownership ack after commit"
            );
        }
        Err(err) => {
            warn!(err = %err, "handoff import ownership ack was not received after commit");
        }
    }
}

#[cfg(unix)]
pub(crate) fn receive(socket_path: &Path, token: &str) -> io::Result<ReceivedHandoff> {
    let socket_path = std::fs::canonicalize(socket_path)?;
    let socket_path = socket_path.as_path();
    let mut stream = crate::platform::connect_handoff_socket(socket_path)?;
    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    stream.set_write_timeout(Some(READY_TIMEOUT))?;
    let source_pid = crate::platform::handoff_source_pid(socket_path, &stream)?;
    if socket_path.file_name().and_then(|name| name.to_str())
        != Some(format!("kitsune-handoff-{source_pid}.sock").as_str())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "handoff private socket name does not match source peer PID",
        ));
    }
    stream.write_all(token.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let manifest_line = read_line_unbuffered(&mut stream)?;
    let mut manifest: HandoffManifest =
        serde_json::from_str(&manifest_line).map_err(io::Error::other)?;
    if manifest.version != HANDOFF_VERSION {
        return Err(io::Error::other(format!(
            "unsupported handoff version {}",
            manifest.version
        )));
    }
    if manifest
        .expected_protocol
        .is_some_and(|protocol| protocol != crate::protocol::PROTOCOL_VERSION)
    {
        return Err(io::Error::other(format!(
            "handoff expected protocol {}, but this server speaks protocol {}",
            manifest.expected_protocol.unwrap_or_default(),
            crate::protocol::PROTOCOL_VERSION
        )));
    }
    if manifest
        .expected_version
        .as_deref()
        .is_some_and(|version| version != crate::build_info::version())
    {
        return Err(io::Error::other(format!(
            "handoff expected kitsune v{}, but this server is v{}",
            manifest.expected_version.as_deref().unwrap_or("unknown"),
            crate::build_info::version()
        )));
    }
    let routing = super::handoff_routing::resolve(socket_path, manifest.routing.take())?;
    let canonical_endpoint = |path: &Path| {
        std::fs::canonicalize(path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "handoff routing: cannot resolve source endpoint {}: {error}",
                    path.display()
                ),
            )
        })
    };
    if canonical_endpoint(&routing.api_socket_path)?
        == canonical_endpoint(&routing.client_socket_path)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "handoff routing: public endpoints alias the same socket",
        ));
    }
    // Connect only to inspect kernel credentials, never write a source API
    // request: its event loop is synchronously waiting for this handshake.
    for endpoint in [&routing.api_socket_path, &routing.client_socket_path] {
        crate::platform::validate_handoff_endpoint(endpoint, source_pid).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "handoff routing: cannot verify source endpoint {}: {error}",
                    endpoint.display()
                ),
            )
        })?;
    }
    super::handoff_routing::install(routing)?;
    stream.write_all(b"validated\n")?;
    stream.flush()?;
    let fds = recv_fds(&stream, manifest.panes.len())?;
    Ok(ReceivedHandoff {
        manifest,
        fds,
        stream,
    })
}

#[cfg(unix)]
pub(crate) fn report_restored(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(b"restored\n")?;
    stream.flush()
}

#[cfg(unix)]
pub(crate) fn report_ready(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(b"ready\n")?;
    stream.flush()
}

#[cfg(unix)]
pub(crate) fn wait_committed(stream: &mut UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(READY_TIMEOUT))?;
    let committed = read_line_unbuffered(&mut *stream)?;
    if committed.trim_end() != "committed" {
        return Err(io::Error::other("handoff source did not commit"));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn report_owned(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(b"owned\n")?;
    stream.flush()
}

#[cfg(unix)]
pub(crate) fn manifest_for(
    snapshot: crate::persist::SessionSnapshot,
    panes: Vec<crate::handoff_runtime::HandoffRuntimeState>,
    expected_protocol: Option<u32>,
    expected_version: Option<String>,
) -> io::Result<HandoffManifest> {
    Ok(HandoffManifest {
        version: HANDOFF_VERSION,
        source_version: crate::build_info::version(),
        source_protocol: crate::protocol::PROTOCOL_VERSION,
        expected_version,
        expected_protocol,
        snapshot,
        panes,
        routing: Some(super::handoff_routing::HandoffRouting::capture()?),
    })
}

#[cfg(unix)]
fn restrict_socket_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(unix)]
fn accept_with_timeout(
    listener: &UnixListener,
    timeout: Duration,
) -> io::Result<(UnixStream, std::os::unix::net::SocketAddr)> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok(accepted) => return Ok(accepted),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for handoff import connection",
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
fn read_line_unbuffered(stream: &mut UnixStream) -> io::Result<String> {
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let read = stream.read(&mut byte)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "handoff stream closed while reading line",
            ));
        }
        bytes.push(byte[0]);
        if byte[0] == b'\n' {
            return String::from_utf8(bytes)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
        }
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "handoff line exceeded maximum size",
            ));
        }
    }
}

#[cfg(unix)]
fn send_fds(stream: &UnixStream, fds: &[RawFd]) -> io::Result<()> {
    if fds.is_empty() {
        return Ok(());
    }
    let byte = *b"F";
    let iov = [libc::iovec {
        iov_base: byte.as_ptr() as *mut libc::c_void,
        iov_len: byte.len(),
    }];
    let fd_bytes = std::mem::size_of_val(fds);
    let mut control = vec![0u8; unsafe { libc::CMSG_SPACE(fd_bytes as u32) as usize }];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_ptr() as *mut libc::iovec;
    msg.msg_iovlen = iov.len() as _;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len() as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("failed to allocate fd control message"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_bytes as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, libc::CMSG_DATA(cmsg), fd_bytes);
        if libc::sendmsg(stream.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn recv_fds(stream: &UnixStream, expected: usize) -> io::Result<Vec<RawFd>> {
    recv_fds_with_protection(stream, expected, crate::platform::protect_handoff_fd)
}

#[cfg(unix)]
fn recv_fds_with_protection(
    stream: &UnixStream,
    expected: usize,
    mut protect: impl FnMut(&std::os::fd::OwnedFd) -> io::Result<()>,
) -> io::Result<Vec<RawFd>> {
    use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
    if expected == 0 {
        return Ok(Vec::new());
    }
    if expected > MAX_FDS_PER_HANDOFF {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "handoff descriptor count exceeds limit",
        ));
    }
    let mut byte = [0u8; 1];
    let mut iov = [libc::iovec {
        iov_base: byte.as_mut_ptr() as *mut libc::c_void,
        iov_len: byte.len(),
    }];
    let fd_bytes = expected * std::mem::size_of::<RawFd>();
    let control_len = unsafe { libc::CMSG_SPACE(fd_bytes as u32) as usize };
    // cmsghdr must be aligned, not merely backed by a byte allocation.
    let mut control = vec![0usize; control_len.div_ceil(std::mem::size_of::<usize>())];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = iov.len() as _;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control_len as _;

    let mut out = Vec::with_capacity(MAX_FDS_PER_HANDOFF);
    let read = crate::platform::receive_handoff_message(stream.as_raw_fd(), &mut msg)?;
    let mut malformed = false;
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let offset = (cmsg as usize).saturating_sub(msg.msg_control as usize);
            let available = (msg.msg_controllen as usize)
                .min(control_len)
                .saturating_sub(offset);
            let header_len = libc::CMSG_LEN(0) as usize;
            if available < header_len {
                malformed = true;
                break;
            }
            let length = (*cmsg).cmsg_len as usize;
            if length < header_len {
                malformed = true;
                break;
            }
            malformed |= length > available;
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = length.min(available) - header_len;
                malformed |= !data_len.is_multiple_of(std::mem::size_of::<RawFd>());
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for index in 0..data_len / std::mem::size_of::<RawFd>() {
                    let fd = std::ptr::read_unaligned(data.add(index));
                    if fd < 0 {
                        malformed = true;
                    } else {
                        // Kernel-created SCM_RIGHTS entries are distinct owned
                        // descriptors, including those delivered with CTRUNC.
                        out.push(OwnedFd::from_raw_fd(fd));
                    }
                }
            } else {
                malformed = true;
            }
            if length > available {
                break;
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    // Own the entire delivered batch before any fallible sealing/validation.
    // A Darwin fcntl failure must also close descriptors later in the message.
    for fd in &out {
        protect(fd)?;
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other("handoff fd control message was truncated"));
    }
    if malformed || read != 1 || byte != *b"F" || out.is_empty() {
        return Err(io::Error::other("invalid handoff SCM_RIGHTS message"));
    }
    if out.len() != expected {
        return Err(io::Error::other(format!(
            "expected {expected} handoff fds, received {}",
            out.len()
        )));
    }
    Ok(out.into_iter().map(IntoRawFd::into_raw_fd).collect())
}

#[cfg(unix)]
pub(crate) fn log_import_result(panes: usize) {
    info!(panes, "handoff import ready");
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};

    #[test]
    fn received_pty_fd_is_cloexec_before_app_and_native_config_helper_exec() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let pty = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        send_fds(&sender, &[pty.master.as_raw_fd().unwrap()]).unwrap();
        // This is exactly the receipt boundary, before config/App/actor setup.
        let received: Vec<OwnedFd> = recv_fds(&receiver, 1)
            .unwrap()
            .into_iter()
            .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
            .collect();
        for fd in &received {
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            assert!(
                flags >= 0 && flags & libc::FD_CLOEXEC != 0,
                "received PTY must already be CLOEXEC"
            );
        }
        // Positive control proves the native probe really observes inherited
        // descriptors rather than silently closing everything at startup.
        let (control_source, _control_peer) = UnixStream::pair().unwrap();
        let raw = unsafe { libc::fcntl(control_source.as_raw_fd(), libc::F_DUPFD, 64) };
        assert!(raw >= 0);
        let control = unsafe { OwnedFd::from_raw_fd(raw) };
        assert_eq!(
            unsafe { libc::fcntl(control.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let identity = fd_identity(received[0].as_raw_fd()).unwrap();
        let control_identity = fd_identity(control.as_raw_fd()).unwrap();
        let probes = [
            (received[0].as_raw_fd(), identity.0, identity.1, false),
            (
                pty.master.as_raw_fd().unwrap(),
                identity.0,
                identity.1,
                false,
            ),
            (
                control.as_raw_fd(),
                control_identity.0,
                control_identity.1,
                true,
            ),
        ];
        let mut probe = NativeFdProbe::new();
        probe.child = Some(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "server::handoff::tests::handoff_fd_native_exec_probe",
                    "--test-threads=1",
                ])
                .env_clear()
                .env("HOME", probe.root.join("h"))
                .env("XDG_CONFIG_HOME", probe.root.join("c"))
                .env("XDG_DATA_HOME", probe.root.join("d"))
                .env("XDG_STATE_HOME", probe.root.join("s"))
                .env("XDG_CACHE_HOME", probe.root.join("cache"))
                .env("XDG_RUNTIME_DIR", probe.root.join("r"))
                .env("TMPDIR", probe.root.join("t"))
                .env(
                    "KITSUNE_TEST_HANDOFF_FD_PROBES",
                    serde_json::to_string(&probes).unwrap(),
                )
                .env(
                    "KITSUNE_TEST_HANDOFF_FD_PROBE_MARKER",
                    probe.root.join("checked"),
                )
                .current_dir(&probe.root)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = probe.child.as_mut().unwrap().try_wait().unwrap() {
                assert!(status.success(), "native pre-App FD probe failed: {status}");
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "native FD probe timed out"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read_to_string(probe.root.join("checked")).unwrap(),
            "checked"
        );
    }

    #[test]
    fn handoff_fd_native_exec_probe() {
        let Ok(probes) = std::env::var("KITSUNE_TEST_HANDOFF_FD_PROBES") else {
            return;
        };
        let probes: Vec<(RawFd, u64, u64, bool)> = serde_json::from_str(&probes).unwrap();
        for (fd, dev, ino, inherited) in probes {
            // The exec'd test harness may reuse a closed FD number. Compare
            // the resource too, without ever constructing an App or provider.
            assert_eq!(
                fd_identity(fd) == Some((dev, ino)),
                inherited,
                "unexpected inheritance for fd {fd}"
            );
        }
        std::fs::write(
            std::env::var_os("KITSUNE_TEST_HANDOFF_FD_PROBE_MARKER").unwrap(),
            "checked",
        )
        .unwrap();
    }

    fn fd_identity(fd: RawFd) -> Option<(u64, u64)> {
        use std::os::{fd::BorrowedFd, unix::fs::MetadataExt};
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
            return None;
        }
        let duplicate = unsafe { BorrowedFd::borrow_raw(fd) }
            .try_clone_to_owned()
            .ok()?;
        let metadata = std::fs::File::from(duplicate).metadata().ok()?;
        Some((metadata.dev(), metadata.ino()))
    }

    #[test]
    fn rejected_handoff_rights_close_every_delivered_fd() {
        for (marker, expected, fail_at, reason) in [
            (b'F', 1, None, "truncated"),
            (b'F', 5, None, "expected 5"),
            (b'X', 4, None, "invalid handoff"),
            (b'F', 4, Some(0), "injected CLOEXEC"),
            (b'F', 4, Some(2), "injected CLOEXEC"),
        ] {
            let (sender, receiver) = UnixStream::pair().unwrap();
            receiver
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut sent = Vec::new();
            let mut observers = Vec::new();
            for _ in 0..4 {
                let (fd, observer) = UnixStream::pair().unwrap();
                observer
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                sent.push(fd);
                observers.push(observer);
            }
            send_test_rights(
                &sender,
                &sent.iter().map(AsRawFd::as_raw_fd).collect::<Vec<_>>(),
                marker,
            );
            drop(sent);
            let mut index = 0;
            let result = recv_fds_with_protection(&receiver, expected, |fd| {
                crate::platform::protect_handoff_fd(fd)?;
                let current = index;
                index += 1;
                if fail_at == Some(current) {
                    return Err(io::Error::other("injected CLOEXEC setting failure"));
                }
                Ok(())
            });
            let error = match result {
                Err(error) => error,
                Ok(fds) => {
                    let _owned: Vec<OwnedFd> = fds
                        .into_iter()
                        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
                        .collect();
                    panic!("expected rejection for {reason}");
                }
            };
            assert!(error.to_string().contains(reason), "{error}");
            // Each peer gets EOF only when every receiver-side reference was
            // closed, including delivered rights on MSG_CTRUNC and sealing failure.
            for mut observer in observers {
                assert_eq!(
                    observer.read(&mut [0]).unwrap(),
                    0,
                    "descriptor leaked on {reason}"
                );
            }
        }
    }

    fn send_test_rights(stream: &UnixStream, fds: &[RawFd], marker: u8) {
        let mut marker = marker;
        let mut iov = libc::iovec {
            iov_base: (&mut marker as *mut u8).cast(),
            iov_len: 1,
        };
        let bytes = std::mem::size_of_val(fds);
        let control_len = unsafe { libc::CMSG_SPACE(bytes as u32) as usize };
        let mut control = vec![0usize; control_len.div_ceil(std::mem::size_of::<usize>())];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control_len as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(cmsg), bytes);
            assert_eq!(libc::sendmsg(stream.as_raw_fd(), &msg, 0), 1);
        }
    }

    struct NativeFdProbe {
        root: PathBuf,
        child: Option<Child>,
        owned: bool,
    }

    impl NativeFdProbe {
        fn new() -> Self {
            assert!(
                std::env::var_os("TMPDIR").is_some(),
                "runner must supply disk-backed TMPDIR"
            );
            let mut probe = Self {
                root: std::env::temp_dir()
                    .join(format!("fd-probe-{}", uuid::Uuid::new_v4().simple())),
                child: None,
                owned: false,
            };
            std::fs::create_dir(&probe.root).unwrap();
            probe.owned = true;
            for dir in ["h", "c", "d", "s", "cache", "r", "t"] {
                std::fs::create_dir(probe.root.join(dir)).unwrap();
            }
            probe
        }
    }

    impl Drop for NativeFdProbe {
        fn drop(&mut self) {
            if !self.owned {
                return;
            }
            let mut failure = None;
            if let Some(child) = &mut self.child {
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    let _ = child.kill();
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) if std::time::Instant::now() < deadline => {
                                std::thread::sleep(Duration::from_millis(10))
                            }
                            result => {
                                failure = Some(format!(
                                    "native probe child {} not confirmed reaped: {result:?}",
                                    child.id()
                                ));
                                break;
                            }
                        }
                    }
                }
            }
            if failure.is_none() {
                if let Err(error) = std::fs::remove_dir_all(&self.root) {
                    failure = Some(error.to_string());
                }
            }
            if let Some(failure) = failure {
                let marker = self.root.with_extension("cleanup-failed");
                if let Err(error) = std::fs::write(&marker, &failure) {
                    eprintln!("cannot write native probe cleanup marker {marker:?}: {error}");
                }
                eprintln!(
                    "native probe cleanup failed; retained {}: {failure}",
                    self.root.display()
                );
                assert!(std::thread::panicking(), "{failure}");
            }
        }
    }

    #[test]
    fn v1_routing_is_optional_and_new_payload_is_accepted_by_historical_reader() {
        #[derive(Deserialize)]
        struct HistoricalManifest {
            version: u32,
            source_version: String,
            source_protocol: u32,
            expected_version: Option<String>,
            expected_protocol: Option<u32>,
            snapshot: crate::persist::SessionSnapshot,
            panes: Vec<crate::handoff_runtime::HandoffRuntimeState>,
        }
        let literal = r#"{"version":1,"source_version":"historical","source_protocol":18,"expected_version":null,"expected_protocol":null,"snapshot":{"version":3,"workspaces":[],"active":null,"selected":0},"panes":[]}"#;
        let mut current: HandoffManifest = serde_json::from_str(literal).unwrap();
        assert!(current.routing.is_none());
        let old_shape = serde_json::to_value(&current).unwrap();
        assert!(old_shape.get("routing").is_none());
        current.routing = Some(super::super::handoff_routing::HandoffRouting {
            api_socket_path: "/fixture/c/kitsune/kitsune.sock".into(),
            client_socket_path: "/fixture/c/kitsune/kitsune-client.sock".into(),
            data_dir: "/fixture/c/kitsune".into(),
            normalized_session_name: "default".into(),
            config_path: "/fixture/c/kitsune/config.toml".into(),
        });
        let bytes = serde_json::to_vec(&current).unwrap();
        let old: HistoricalManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(old.version, 1);
        assert_eq!(old.source_version, "historical");
        assert_eq!(old.source_protocol, 18);
        assert!(old.expected_version.is_none());
        assert!(old.expected_protocol.is_none());
        assert!(old.snapshot.workspaces.is_empty());
        assert!(old.panes.is_empty());
        let roundtrip: HandoffManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(roundtrip.routing, current.routing);
    }
}
