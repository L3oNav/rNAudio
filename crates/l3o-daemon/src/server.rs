//! Unix socket server: user-session only, same-user peer check, bounded
//! reads, one thread per connection. Control requests get one response
//! each; a connection that sends `Subscribe` additionally receives push
//! frames (meters/status) at the subscribed rate until it disconnects.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::daemon::Daemon;
use crate::ipc::{
    MAX_FRAME_BYTES, READ_TIMEOUT, Request, RequestFrame, ResponseFrame, WireError, parse_request,
    validate_subscribe, write_push, write_response,
};

/// Where the control socket lives: `$XDG_RUNTIME_DIR/l3o` or the per-user
/// runtime dir. Nothing here is reachable from other users' sessions.
pub fn socket_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // The uid, not the pid: daemon and clients must resolve the same
        // path when the desktop session did not export XDG_RUNTIME_DIR.
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    base.join("l3o")
}

pub fn socket_path() -> PathBuf {
    socket_dir().join("control.sock")
}

/// Creates the socket directory (0700) and binds the socket (0600 via
/// umask). Removes a stale socket file from a previous run.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    if path.exists() {
        // A live daemon already owns this path: refuse instead of stealing
        // its socket. Two daemons would each render the engine to the same
        // output, doubling everything the user hears.
        if UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("{} is already in use by a running daemon", path.display()),
            ));
        }
        std::fs::remove_file(path)?;
    }
    // Restrictive umask so the bound socket is 0600.
    let old_mask = unsafe { libc::umask(0o077) };
    let listener = UnixListener::bind(path);
    unsafe { libc::umask(old_mask) };
    listener
}

/// The peer's effective uid, or None if it cannot be determined.
#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc == 0 && len as usize == std::mem::size_of::<libc::ucred>() {
        Some(cred.uid)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if rc == 0 { Some(uid) } else { None }
}

/// Verifies the peer is the same user. Returns false for any error.
pub fn peer_is_same_user(stream: &UnixStream) -> bool {
    match peer_uid(stream) {
        Some(peer) => {
            #[allow(clippy::unnecessary_cast)]
            let our_uid = unsafe { libc::getuid() } as u32;
            peer == our_uid
        }
        None => false,
    }
}

/// Serves until process exit. One thread per connection, so a slow or
/// long-lived subscribed client can never block other clients.
pub fn serve(listener: UnixListener, daemon: Arc<Mutex<Daemon>>) -> ! {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let daemon = Arc::clone(&daemon);
                std::thread::spawn(move || {
                    if let Err(wire_err) = handle_connection(stream, &daemon) {
                        tracing::debug!(%wire_err, "connection rejected");
                    }
                });
            }
            Err(err) => tracing::warn!(%err, "accept failed"),
        }
    }
    unreachable!("incoming() never returns None");
}

fn response_ok(
    seq: u64,
    status: crate::ipc::StatusReport,
    result: Option<crate::ipc::ResultBody>,
) -> ResponseFrame {
    ResponseFrame {
        version: crate::ipc::PROTOCOL_VERSION,
        seq,
        ok: true,
        status: Some(status),
        result,
        error: None,
    }
}

fn response_err(seq: u64, error: crate::ipc::ErrorReport) -> ResponseFrame {
    ResponseFrame {
        version: crate::ipc::PROTOCOL_VERSION,
        seq,
        ok: false,
        status: None,
        result: None,
        error: Some(error),
    }
}

fn handle_connection(stream: UnixStream, daemon: &Arc<Mutex<Daemon>>) -> Result<(), WireError> {
    if !peer_is_same_user(&stream) {
        return Err(WireError::Malformed); // peer check failure: close silently
    }
    let reader = stream;
    let writer = Arc::new(Mutex::new(
        reader.try_clone().map_err(|_| WireError::Malformed)?,
    ));
    let _ = reader.set_read_timeout(Some(READ_TIMEOUT));

    let mut subscribed = false;
    loop {
        let frame = match read_frame(&reader)? {
            Some(frame) => frame,
            // Clean close (health probes connect and disconnect without
            // sending anything).
            None => return Ok(()),
        };

        match frame.request {
            Request::Subscribe { push, rate_hz } => {
                if subscribed {
                    let raw = write_response(&response_err(
                        frame.seq,
                        crate::ipc::ErrorReport {
                            code: crate::ipc::ErrorCode::MalformedRequest,
                            message: "connection is already subscribed".into(),
                        },
                    ))?;
                    writer
                        .lock()
                        .map_err(|_| WireError::Malformed)?
                        .write_all(&raw)
                        .map_err(|_| WireError::Malformed)?;
                    continue;
                }
                if let Err(wire_err) = validate_subscribe(&push, rate_hz) {
                    let raw = write_response(&response_err(
                        frame.seq,
                        crate::ipc::ErrorReport {
                            code: crate::ipc::ErrorCode::MalformedRequest,
                            message: wire_err.to_string(),
                        },
                    ))?;
                    writer
                        .lock()
                        .map_err(|_| WireError::Malformed)?
                        .write_all(&raw)
                        .map_err(|_| WireError::Malformed)?;
                    continue;
                }
                let cap = daemon
                    .lock()
                    .map_err(|_| WireError::Malformed)?
                    .config()
                    .meter_push_rate_hz;
                let rate_hz = rate_hz.min(cap).max(1);
                subscribed = true;
                tracing::debug!(?push, rate_hz, "client subscribed");
                // The connection is now long-lived: without a subscription a
                // silent client is reaped after READ_TIMEOUT, but subscribers
                // send nothing by design. Dead subscribers are detected when
                // the pusher's write fails.
                let _ = reader.set_read_timeout(None);
                spawn_pusher(Arc::clone(&writer), Arc::clone(daemon), push, rate_hz);
                let raw = write_response(&response_ok(frame.seq, daemon_status(daemon), None))?;
                writer
                    .lock()
                    .map_err(|_| WireError::Malformed)?
                    .write_all(&raw)
                    .map_err(|_| WireError::Malformed)?;
            }
            // The process owns the socket and the PipeWire client, so the
            // exit is a server concern. Reply first so the CLI reports
            // success, then stop the engine, delete the sinks and leave.
            // `Daemon::shutdown` does the teardown explicitly because
            // `process::exit` skips destructors.
            Request::Shutdown => {
                tracing::info!("shutdown requested");
                let raw = write_response(&response_ok(frame.seq, daemon_status(daemon), None))?;
                writer
                    .lock()
                    .map_err(|_| WireError::Malformed)?
                    .write_all(&raw)
                    .map_err(|_| WireError::Malformed)?;
                daemon.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
                let _ = std::fs::remove_file(socket_path());
                tracing::info!("l3od exiting");
                std::process::exit(0);
            }
            request => {
                tracing::debug!(?request, "ipc request");
                let (status, result) = {
                    let mut daemon = daemon.lock().unwrap_or_else(|e| e.into_inner());
                    match daemon.handle(request) {
                        Ok(pair) => pair,
                        Err(error) => {
                            tracing::warn!(
                                code = ?error.code,
                                message = %error.message,
                                "request rejected"
                            );
                            let raw = write_response(&response_err(frame.seq, error))?;
                            writer
                                .lock()
                                .map_err(|_| WireError::Malformed)?
                                .write_all(&raw)
                                .map_err(|_| WireError::Malformed)?;
                            continue;
                        }
                    }
                };
                let raw = write_response(&response_ok(frame.seq, status, result))?;
                writer
                    .lock()
                    .map_err(|_| WireError::Malformed)?
                    .write_all(&raw)
                    .map_err(|_| WireError::Malformed)?;
            }
        }
    }
}

fn daemon_status(daemon: &Arc<Mutex<Daemon>>) -> crate::ipc::StatusReport {
    daemon.lock().unwrap_or_else(|e| e.into_inner()).status()
}

/// Push loop for one subscribed connection. Builds frames without holding
/// the daemon lock while writing; exits on the first failed write (the
/// client went away).
fn spawn_pusher(
    writer: Arc<Mutex<UnixStream>>,
    daemon: Arc<Mutex<Daemon>>,
    kinds: Vec<crate::ipc::PushKind>,
    rate_hz: u32,
) {
    std::thread::spawn(move || {
        let interval = Duration::from_micros(1_000_000 / rate_hz.max(1) as u64);
        let mut push_seq: u64 = 0;
        let mut last_status: Option<(crate::ipc::EngineState, bool, bool)> = None;
        loop {
            let mut bodies: Vec<crate::ipc::PushBody> = Vec::new();
            for kind in &kinds {
                match kind {
                    crate::ipc::PushKind::Meters => {
                        let (sources, stats) = {
                            let d = daemon.lock().unwrap_or_else(|e| e.into_inner());
                            d.meters()
                        };
                        bodies.push(crate::ipc::PushBody::Meters { sources, stats });
                    }
                    crate::ipc::PushKind::Status => {
                        let status = daemon_status(&daemon);
                        let key = (status.engine, status.panicked, status.hear_stream);
                        if last_status.as_ref() != Some(&key) {
                            last_status = Some(key);
                            bodies.push(crate::ipc::PushBody::Status {
                                engine: status.engine,
                                panicked: status.panicked,
                                hear_stream: status.hear_stream,
                            });
                        }
                    }
                }
            }

            let mut dead = false;
            for body in bodies {
                push_seq += 1;
                let raw = match write_push(&crate::ipc::PushFrame {
                    version: crate::ipc::PROTOCOL_VERSION,
                    push_seq,
                    push: body,
                }) {
                    Ok(raw) => raw,
                    Err(_) => {
                        dead = true;
                        break;
                    }
                };
                match writer.lock() {
                    Ok(mut w) => {
                        if w.write_all(&raw).is_err() {
                            dead = true;
                            break;
                        }
                    }
                    Err(_) => {
                        dead = true;
                        break;
                    }
                }
            }
            if dead {
                return;
            }
            std::thread::sleep(interval);
        }
    });
}

/// Reads one newline-terminated frame, capped at [`MAX_FRAME_BYTES`].
/// Returns Ok(None) for a connection that sent nothing.
fn read_frame(mut stream: &UnixStream) -> Result<Option<RequestFrame>, WireError> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return if buf.is_empty() {
                    Ok(None)
                } else {
                    Err(WireError::Malformed)
                };
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
                if buf.len() > MAX_FRAME_BYTES {
                    return Err(WireError::FrameTooLarge);
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(WireError::Malformed);
            }
            Err(_) => return Err(WireError::Malformed),
        }
    }
    parse_request(&buf).map(Some)
}

/// Client side: one request, one response, one connection. Used by short-
/// lived clients (the CLI); GUI clients that want pushes use
/// [`crate::client::Client`] instead.
pub fn request(socket: &Path, frame: &RequestFrame) -> Result<ResponseFrame, ClientError> {
    let mut stream = UnixStream::connect(socket).map_err(ClientError::Connect)?;
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
    let raw = write_response_or(frame)?;
    stream.write_all(&raw).map_err(ClientError::Connect)?;
    let mut reader = std::io::BufReader::with_capacity(MAX_FRAME_BYTES + 1, &stream);
    let mut line = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        use std::io::Read;
        match reader.read(&mut byte) {
            Ok(0) => return Err(ClientError::Closed),
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
                if line.len() > MAX_FRAME_BYTES {
                    return Err(ClientError::Oversize);
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(ClientError::Timeout);
            }
            Err(err) => return Err(ClientError::Io(err)),
        }
    }
    serde_json::from_slice(&line).map_err(|_| ClientError::Malformed)
}

fn write_response_or(frame: &RequestFrame) -> Result<Vec<u8>, ClientError> {
    let mut raw = serde_json::to_vec(frame).map_err(|_| ClientError::Malformed)?;
    raw.push(b'\n');
    Ok(raw)
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("cannot reach the daemon: {0}")]
    Connect(std::io::Error),

    #[error("daemon closed the connection")]
    Closed,

    #[error("daemon response exceeded the size limit")]
    Oversize,

    #[error("timed out talking to the daemon")]
    Timeout,

    #[error("malformed daemon response")]
    Malformed,

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{PROTOCOL_VERSION, PushBody, Request};
    use std::sync::{Arc, Mutex};

    fn spawn_server() -> (PathBuf, Arc<Mutex<Daemon>>) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "l3o-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let path = dir.join("control.sock");
        let listener = bind(&path).unwrap();
        let daemon = Arc::new(Mutex::new(Daemon::new(128)));
        let daemon2 = Arc::clone(&daemon);
        std::thread::spawn(move || serve(listener, daemon2));
        // Give the listener thread a moment to start accepting.
        for _ in 0..50 {
            if UnixStream::connect(&path).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        (path, daemon)
    }

    fn frame(request: Request) -> RequestFrame {
        RequestFrame {
            version: PROTOCOL_VERSION,
            seq: 1,
            request,
        }
    }

    #[test]
    fn round_trips_status() {
        let (path, _) = spawn_server();
        let response = request(&path, &frame(Request::Status)).unwrap();
        assert!(response.ok);
        let status = response.status.unwrap();
        assert_eq!(status.engine, crate::ipc::EngineState::Stopped);
        assert!(!status.panicked);
    }

    #[test]
    fn malformed_and_oversize_inputs_never_panic() {
        let (path, daemon) = spawn_server();

        // Garbage bytes: the server rejects the frame and closes without a
        // response; Linux may deliver that as ECONNRESET, which is fine.
        let mut s = UnixStream::connect(&path).unwrap();
        s.write_all(b"\x00\xff not json\n").unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);

        // Oversize line: MAX + 100 bytes then newline.
        let mut s = UnixStream::connect(&path).unwrap();
        let big = format!(
            "{{\"version\":2,\"seq\":1,\"op\":\"ping\",\"pad\":\"{}\"}}\n",
            "x".repeat(MAX_FRAME_BYTES)
        );
        s.write_all(big.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);

        // Truncated (no newline) then close: server must exit cleanly.
        let mut s = UnixStream::connect(&path).unwrap();
        s.write_all(b"{\"version\":2").unwrap();
        drop(s);

        // Slowloris: partial frame, no newline, wait past the timeout.
        let mut s = UnixStream::connect(&path).unwrap();
        s.write_all(b"{").unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);

        // State untouched throughout.
        let status = request(&path, &frame(Request::Status)).unwrap();
        assert_eq!(
            status.status.unwrap().engine,
            crate::ipc::EngineState::Stopped
        );
        assert!(daemon.lock().unwrap().status().engine == crate::ipc::EngineState::Stopped);
    }

    #[test]
    fn concurrent_clients_are_not_blocked_by_a_slow_one() {
        let (path, _) = spawn_server();
        // A slow writer occupies one connection...
        let mut slow = UnixStream::connect(&path).unwrap();
        slow.write_all(b"{").unwrap();
        // ...while a healthy client still gets served.
        let response = request(&path, &frame(Request::Ping)).unwrap();
        assert!(response.ok);
    }

    #[test]
    fn engine_start_failure_is_reported_not_raised() {
        let (path, _) = spawn_server();
        let response = request(&path, &frame(Request::EngineStart)).unwrap();
        match (response.ok, response.error) {
            (true, None) => {
                let stop = request(&path, &frame(Request::EngineStop)).unwrap();
                assert!(stop.ok);
            }
            (false, Some(err)) => {
                assert!(matches!(
                    err.code,
                    crate::ipc::ErrorCode::EngineStartFailed
                        | crate::ipc::ErrorCode::EngineAlreadyRunning
                ));
            }
            other => panic!("incoherent start response: {other:?}"),
        }
    }

    #[test]
    fn client_disconnect_leaves_daemon_state_untouched() {
        // Closing the GUI must never interrupt audio: a client going away
        // mid-session changes nothing the daemon owns. (The engine cannot
        // start on hardware-less CI; state identity is what matters here.)
        let (path, _) = spawn_server();
        let mut client = crate::client::Client::connect_at(&path).unwrap();
        let before = client.request(Request::Status).unwrap();
        assert!(before.ok);
        drop(client); // the GUI window closed

        let after = request(&path, &frame(Request::Status)).unwrap();
        assert!(after.ok);
        let (b, a) = (before.status.unwrap(), after.status.unwrap());
        assert_eq!(b.engine, a.engine);
        assert_eq!(b.panicked, a.panicked);
        assert_eq!(b.buses, a.buses);
        assert_eq!(b.master, a.master);
    }

    #[test]
    fn peer_check_accepts_same_user_connections() {
        let (path, _) = spawn_server();
        let stream = UnixStream::connect(path).unwrap();
        assert!(peer_is_same_user(&stream));
    }

    #[test]
    fn subscribed_connection_receives_meter_pushes_and_answers_requests() {
        let (path, _) = spawn_server();
        let mut client = crate::client::Client::connect_at(&path).unwrap();
        let response = client
            .request(Request::Subscribe {
                push: vec![crate::ipc::PushKind::Meters, crate::ipc::PushKind::Status],
                rate_hz: 30,
            })
            .unwrap();
        assert!(response.ok);

        // Control requests still work on the subscribed connection.
        let response = client.request(Request::Status).unwrap();
        assert_eq!(
            response.status.unwrap().engine,
            crate::ipc::EngineState::Stopped
        );

        // Pushes arrive at roughly the subscribed rate, seq increasing.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
        let mut pushes = 0;
        let mut last_seq = 0;
        while std::time::Instant::now() < deadline {
            let push = client.next_push().unwrap();
            pushes += 1;
            assert!(push.push_seq > last_seq, "push_seq must increase");
            last_seq = push.push_seq;
            if pushes >= 4 {
                break;
            }
        }
        assert!(pushes >= 2, "expected meter pushes, got {pushes}");
    }

    #[test]
    fn status_push_reports_engine_state_changes() {
        let (path, _) = spawn_server();
        let mut client = crate::client::Client::connect_at(&path).unwrap();
        client
            .request(Request::Subscribe {
                push: vec![crate::ipc::PushKind::Status],
                rate_hz: 30,
            })
            .unwrap();
        // The very first tick reports the current state (Stopped).
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut saw_stopped = false;
        while std::time::Instant::now() < deadline && !saw_stopped {
            if let PushBody::Status {
                engine: crate::ipc::EngineState::Stopped,
                ..
            } = client.next_push().unwrap().push
            {
                saw_stopped = true;
            }
        }
        assert!(saw_stopped, "initial status push never arrived");
    }

    #[test]
    fn invalid_subscription_is_rejected() {
        let (path, _) = spawn_server();
        let mut client = crate::client::Client::connect_at(&path).unwrap();
        let response = client
            .request(Request::Subscribe {
                push: vec![],
                rate_hz: 30,
            })
            .unwrap();
        assert!(!response.ok);
        let response = client
            .request(Request::Subscribe {
                push: vec![crate::ipc::PushKind::Meters],
                rate_hz: 100,
            })
            .unwrap();
        assert!(!response.ok);
    }

    #[test]
    fn second_subscribe_on_one_connection_is_rejected() {
        let (path, _) = spawn_server();
        let mut client = crate::client::Client::connect_at(&path).unwrap();
        client
            .request(Request::Subscribe {
                push: vec![crate::ipc::PushKind::Meters],
                rate_hz: 10,
            })
            .unwrap();
        let response = client
            .request(Request::Subscribe {
                push: vec![crate::ipc::PushKind::Status],
                rate_hz: 10,
            })
            .unwrap();
        assert!(!response.ok);
        assert_eq!(
            response.error.unwrap().code,
            crate::ipc::ErrorCode::MalformedRequest
        );
    }
}
