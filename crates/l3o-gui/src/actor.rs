//! Background IPC plumbing: a request worker (one-shot connections, so the
//! UI thread never blocks on the daemon) and a push reader with reconnect
//! backoff. Both deliver [`Event`]s to the UI thread over an async channel
//! that the iced subscription consumes as a stream.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures::channel::mpsc as event_mpsc;

use l3o_daemon::client::Client;
use l3o_daemon::ipc::{Request, ResultBody, ServerFrame, StatusReport};
use l3o_daemon::server::{self, ClientError};

use crate::model::Event;

/// Endpoints the UI thread holds.
pub struct Actor {
    /// Send a control request; the response arrives as an [`Event`].
    pub requests: mpsc::Sender<Request>,
    /// Daemon-initiated events (status, meters, connection loss).
    pub events: event_mpsc::UnboundedReceiver<Event>,
}

/// How long the push thread waits before the first reconnect attempt.
const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// How long the push thread waits between reconnect attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(5);
const METER_RATE_HZ: u32 = 30;

/// Set by `main` from `--verbose`/`-v` so a daemon we spawn logs at the same
/// level as the GUI.
static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn set_verbose(verbose: bool) {
    VERBOSE.store(verbose, Ordering::Relaxed);
}

fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

/// How long [`ensure_daemon`] waits for a freshly spawned daemon to answer.
const DAEMON_START_TIMEOUT: Duration = Duration::from_millis(3000);
const DAEMON_START_POLL: Duration = Duration::from_millis(50);

/// What [`ensure_daemon`] found or managed to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonStart {
    /// A daemon was already answering on the control socket.
    AlreadyRunning,
    /// This process launched one and it answers now.
    Started,
    /// It could not be started; the payload is meant for the user.
    Failed(String),
}

/// Makes sure an `l3od` answers on the control socket, launching one when it
/// does not. The daemon is spawned detached on purpose: it owns the audio
/// engine, so it must outlive this window (closing the GUI keeps audio
/// running, and the next launch reuses the same daemon).
pub fn ensure_daemon() -> DaemonStart {
    if Client::connect().is_ok() {
        tracing::debug!("a daemon already answers on the control socket");
        return DaemonStart::AlreadyRunning;
    }

    let bin = daemon_binary();
    tracing::info!(daemon = %bin.display(), "no daemon answering; starting one");

    let mut command = Command::new(&bin);
    command.stdin(Stdio::null());
    // The daemon is the interesting half of a debug session: give it the same
    // verbosity unless the user already picked a filter explicitly.
    if verbose() && std::env::var_os("RUST_LOG").is_none() {
        command.env(
            "RUST_LOG",
            // `l3od` is the binary target (its own startup logs);
            // `l3o_daemon` is the library.
            "l3od=debug,l3o_daemon=debug,l3o_io=debug,l3o_engine=debug,l3o_core=debug,warn",
        );
    }
    match command.spawn() {
        Ok(mut child) => {
            tracing::info!(daemon = %bin.display(), pid = child.id(), "started l3od");
            // Reap it so a daemon that dies later does not stay a zombie for
            // the rest of the GUI's life.
            std::thread::spawn(move || {
                let status = child.wait();
                tracing::debug!(?status, "the daemon we started exited");
            });
        }
        Err(err) => {
            tracing::error!(daemon = %bin.display(), %err, "cannot start the daemon");
            return DaemonStart::Failed(format!("cannot start {}: {err}", bin.display()));
        }
    }

    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    while Instant::now() < deadline {
        if Client::connect().is_ok() {
            tracing::info!("daemon is up");
            return DaemonStart::Started;
        }
        std::thread::sleep(DAEMON_START_POLL);
    }

    tracing::error!(daemon = %bin.display(), "the daemon never answered");
    DaemonStart::Failed(format!(
        "{} did not answer on {}",
        bin.display(),
        server::socket_path().display()
    ))
}

/// Where the daemon binary lives: `$L3O_DAEMON`, then the sibling of this
/// executable (cargo run and installed layouts keep both binaries in the same
/// directory), then `l3od` from `PATH`.
fn daemon_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("L3O_DAEMON") {
        return PathBuf::from(path);
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(format!("l3od{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("l3od")
}

pub fn spawn() -> Actor {
    let (request_tx, request_rx) = mpsc::channel::<Request>();
    let (event_tx, event_rx) = event_mpsc::unbounded::<Event>();

    std::thread::spawn({
        let events = event_tx.clone();
        move || request_worker(request_rx, events)
    });
    std::thread::spawn({
        let events = event_tx.clone();
        move || push_worker(events)
    });

    Actor {
        requests: request_tx,
        events: event_rx,
    }
}

fn request_worker(rx: mpsc::Receiver<Request>, events: event_mpsc::UnboundedSender<Event>) {
    while let Ok(request) = rx.recv() {
        tracing::trace!(?request, "worker: sending request");
        let socket = server::socket_path();
        let frame = l3o_daemon::ipc::RequestFrame {
            version: l3o_daemon::ipc::PROTOCOL_VERSION,
            seq: 1,
            request,
        };
        match server::request(&socket, &frame) {
            Ok(response) => {
                if response.ok {
                    if let Some(status) = response.status {
                        let _ = events.unbounded_send(Event::Status(status));
                    }
                    match response.result {
                        Some(ResultBody::PresetList { names }) => {
                            tracing::debug!(count = names.len(), "preset list received");
                            let _ = events.unbounded_send(Event::PresetNames(names));
                        }
                        Some(ResultBody::Config { config }) => {
                            tracing::debug!(
                                theme = ?config.theme,
                                language = %config.language,
                                "config received"
                            );
                            let _ = events.unbounded_send(Event::ConfigLoaded(config));
                        }
                        Some(ResultBody::OutputDevices { devices }) => {
                            tracing::debug!(count = devices.len(), "output devices received");
                            let _ = events.unbounded_send(Event::OutputDevices(devices));
                        }
                        None => {}
                    }
                } else if let Some(error) = response.error {
                    tracing::warn!(code = ?error.code, message = %error.message, "daemon rejected the request");
                    let _ = events.unbounded_send(Event::RequestFailed(error));
                }
            }
            Err(ClientError::Connect(_)) => {
                // The daemon is gone; the push worker reports ConnectionLost.
                tracing::debug!("cannot reach the daemon for a request");
            }
            Err(err) => {
                tracing::warn!(%err, "ipc request failed");
                let _ = events.unbounded_send(Event::RequestFailed(l3o_daemon::ipc::ErrorReport {
                    code: l3o_daemon::ipc::ErrorCode::Internal,
                    message: "ipc error".into(),
                }));
            }
        }
    }
}

fn push_worker(events: event_mpsc::UnboundedSender<Event>) {
    let mut backoff = INITIAL_BACKOFF;
    loop {
        match connect_and_stream(&events) {
            Ok(()) => {
                tracing::info!("the daemon closed the connection; reconnecting");
                backoff = INITIAL_BACKOFF;
            }
            Err(err) => {
                // Expected while l3od is not running, so this is debug: the
                // UI already says "not running" after a few attempts.
                tracing::debug!(%err, retry_in = ?backoff, "no live daemon connection");
                let _ = events.unbounded_send(Event::ConnectionLost);
            }
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// One subscribed connection lifecycle: sync state, subscribe, forward
/// frames until the daemon goes away.
fn connect_and_stream(events: &event_mpsc::UnboundedSender<Event>) -> Result<(), ClientError> {
    let mut client = Client::connect()?;

    let status = fetch_status(&mut client)?;
    tracing::info!(
        engine = ?status.engine,
        buses = status.buses.len(),
        panicked = status.panicked,
        "connected to l3od"
    );
    let _ = events.unbounded_send(Event::Connected(status));

    let response = client.request(Request::Subscribe {
        push: vec![
            l3o_daemon::ipc::PushKind::Meters,
            l3o_daemon::ipc::PushKind::Status,
        ],
        rate_hz: METER_RATE_HZ,
    })?;
    if !response.ok {
        tracing::warn!(error = ?response.error, "the daemon refused the subscription");
        return Err(ClientError::Malformed);
    }
    tracing::debug!(
        rate_hz = METER_RATE_HZ,
        "subscribed to meter and status pushes"
    );

    loop {
        match client.next_frame() {
            Ok(ServerFrame::Push(push)) => {
                let _ = events.unbounded_send(Event::Push(push.push));
            }
            Ok(ServerFrame::Response(response)) => {
                if response.ok {
                    if let Some(status) = response.status {
                        let _ = events.unbounded_send(Event::Status(status));
                    }
                } else if let Some(error) = response.error {
                    tracing::warn!(code = ?error.code, message = %error.message, "daemon rejected a request");
                    let _ = events.unbounded_send(Event::RequestFailed(error));
                }
            }
            Err(err) => {
                tracing::debug!(%err, "push connection ended");
                return Err(err);
            }
        }
    }
}

fn fetch_status(client: &mut Client) -> Result<StatusReport, ClientError> {
    let response = client.request(Request::Status)?;
    response.status.ok_or(ClientError::Malformed)
}
