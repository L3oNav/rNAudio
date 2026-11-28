//! Background IPC plumbing: a request worker (one-shot connections, so the
//! UI thread never blocks on the daemon) and a push reader with reconnect
//! backoff. Both deliver [`Event`]s to the UI thread over an async channel
//! that the iced subscription consumes as a stream.

use std::sync::mpsc;
use std::time::Duration;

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
