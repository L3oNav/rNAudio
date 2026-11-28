//! Background IPC plumbing: a request worker (one-shot connections, so the
//! UI thread never blocks on the daemon) and a push reader with reconnect
//! backoff. Both deliver [`Event`]s to the UI thread over an async channel
//! that the iced subscription consumes as a stream.

use std::path::PathBuf;
use std::process::{Command, Stdio};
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

/// How long the push thread waits between reconnect attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(5);
const METER_RATE_HZ: u32 = 30;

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
        return DaemonStart::AlreadyRunning;
    }

    let bin = daemon_binary();
    tracing::info!(daemon = %bin.display(), "no daemon answering; starting one");

    let mut command = Command::new(&bin);
    command.stdin(Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            // Reap it so a daemon that dies later does not stay a zombie for
            // the rest of the GUI's life.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => {
            return DaemonStart::Failed(format!("cannot start {}: {err}", bin.display()));
        }
    }

    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    while Instant::now() < deadline {
        if Client::connect().is_ok() {
            return DaemonStart::Started;
        }
        std::thread::sleep(DAEMON_START_POLL);
    }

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
                            let _ = events.unbounded_send(Event::PresetNames(names));
                        }
                        Some(ResultBody::Config { config }) => {
                            let _ = events.unbounded_send(Event::ConfigLoaded(config));
                        }
                        Some(ResultBody::OutputDevices { devices }) => {
                            let _ = events.unbounded_send(Event::OutputDevices(devices));
                        }
                        None => {}
                    }
                } else if let Some(error) = response.error {
                    let _ = events.unbounded_send(Event::RequestFailed(error));
                }
            }
            Err(ClientError::Connect(_)) => {
                // The daemon is gone; the push worker reports ConnectionLost.
            }
            Err(_) => {
                let _ = events.unbounded_send(Event::RequestFailed(l3o_daemon::ipc::ErrorReport {
                    code: l3o_daemon::ipc::ErrorCode::Internal,
                    message: "ipc error".into(),
                }));
            }
        }
    }
}

fn push_worker(events: event_mpsc::UnboundedSender<Event>) {
    let mut backoff = Duration::from_millis(250);
    loop {
        match connect_and_stream(&events) {
            Ok(()) => backoff = Duration::from_millis(250),
            Err(()) => {
                let _ = events.unbounded_send(Event::ConnectionLost);
            }
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// One subscribed connection lifecycle: sync state, subscribe, forward
/// frames until the daemon goes away.
fn connect_and_stream(events: &event_mpsc::UnboundedSender<Event>) -> Result<(), ()> {
    let mut client = Client::connect().map_err(|_| ())?;

    let status = fetch_status(&mut client)?;
    let _ = events.unbounded_send(Event::Connected(status));

    let response = client
        .request(Request::Subscribe {
            push: vec![
                l3o_daemon::ipc::PushKind::Meters,
                l3o_daemon::ipc::PushKind::Status,
            ],
            rate_hz: METER_RATE_HZ,
        })
        .map_err(|_| ())?;
    if !response.ok {
        return Err(());
    }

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
                    let _ = events.unbounded_send(Event::RequestFailed(error));
                }
            }
            Err(_) => return Err(()),
        }
    }
}

fn fetch_status(client: &mut Client) -> Result<StatusReport, ()> {
    let response = client.request(Request::Status).map_err(|_| ())?;
    response.status.ok_or(())
}
