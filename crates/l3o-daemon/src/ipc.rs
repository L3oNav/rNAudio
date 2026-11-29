//! Versioned local IPC protocol between `l3od` and its clients (v2).
//!
//! One JSON object per line over a user-session Unix socket. Control
//! requests get exactly one [`ResponseFrame`]; a connection that sends
//! `Subscribe` additionally receives server-initiated [`PushFrame`]s at a
//! capped rate (meters, status changes). Every frame is bounded by
//! [`MAX_FRAME_BYTES`]; malformed input is rejected before it reaches
//! daemon state. There is no compatibility promise across versions (P1.4
//! limit); v1 clients receive a clean version error.

use serde::{Deserialize, Serialize};

use crate::config::ConfigPatch;

/// Bumped on every breaking protocol change.
pub const PROTOCOL_VERSION: u32 = 2;

/// Maximum request/response/push size. Frames beyond this are rejected and
/// the connection closes; no unbounded read exists.
pub const MAX_FRAME_BYTES: usize = 16 * 1024;

/// How long a client may stay silent mid-frame before the server gives up.
pub const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// One control operation. `serde(tag)` keeps the wire format explicit and
/// rejects unknown operations at parse time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    EngineStart,
    EngineStop,
    SetBusGain {
        id: u32,
        gain_db: f32,
        muted: bool,
    },
    SetBusSend {
        id: u32,
        mix: l3o_core::MixId,
        send: l3o_core::Send,
    },
    SetMaster {
        master: l3o_core::Master,
    },
    SetChainBypass {
        id: u32,
        bypassed: bool,
    },
    SetEffectBypass {
        id: u32,
        index: u16,
        bypassed: bool,
    },
    ReorderChain {
        id: u32,
        order: Vec<u16>,
    },
    ResetChain {
        id: u32,
    },
    /// Loads a stored preset into the running engine (or the next start).
    LoadPreset {
        name: String,
    },
    /// Stores the given preset under `name` (overwrite allowed).
    SavePreset {
        name: String,
        preset: l3o_core::Preset,
    },
    /// Deletes a stored preset.
    RemovePreset {
        name: String,
    },
    ListPresets,
    GetConfig,
    /// Physical output devices the daemon can play to, for the settings menu.
    ListOutputDevices,
    /// Route one bus to its own physical output device (`None` = the Monitor
    /// mix). Takes effect immediately: the daemon restarts the engine when it
    /// is running, because output devices are opened at engine start.
    SetBusOutput {
        id: u32,
        device: Option<String>,
    },
    SetConfig {
        patch: ConfigPatch,
    },
    /// Stops the engine, removes the per-bus sinks and terminates the daemon.
    ///
    /// Handled by the server (it owns the process), not by [`crate::daemon::Daemon::handle`].
    Shutdown,
    /// Switches this connection into push mode. The connection stays open
    /// and receives [`PushFrame`]s; further control requests on it are
    /// still answered normally.
    Subscribe {
        push: Vec<PushKind>,
        rate_hz: u32,
    },
    /// Global panic: mute both mixes within one control transfer plus the
    /// master gain ramp. Sticky until `PanicClear`; mutating requests are
    /// rejected while panicked so stale UI state cannot unmute.
    Panic,
    PanicClear,
    /// "Hear the stream": monitor output carries the post-master Stream mix.
    HearStream {
        enabled: bool,
    },
}

/// What a subscription delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    /// Per-bus peak/RMS and render health, at the subscribed rate.
    Meters,
    /// Engine-state changes (running/stopped/failed, panicked).
    Status,
}

/// Payload of a successful response that is not a plain status report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResultBody {
    PresetList {
        names: Vec<String>,
    },
    Config {
        config: crate::config::Config,
    },
    OutputDevices {
        devices: Vec<l3o_io::OutputDeviceInfo>,
    },
}

/// Engine state as reported to clients. Carries no device names or paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Stopped,
    Running,
    Failed,
}

/// Response body for `Status`. `panicked` and `hear_stream` are always
/// present so a freshly connected client can render its controls correctly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusReport {
    pub engine: EngineState,
    pub protocol_version: u32,
    pub panicked: bool,
    pub hear_stream: bool,
    /// The mixer's full bus state (names, gains, mutes, sends, chains).
    /// Present on every status so clients never need a separate fetch.
    #[serde(default)]
    pub buses: Vec<l3o_core::Bus>,
    /// Last master the daemon applied (preset default until changed).
    #[serde(default)]
    pub master: l3o_core::Master,
    /// Present while the engine runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<l3o_io::RenderStatsSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<l3o_io::SourceSnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_latency_ms: Option<f32>,
}

impl StatusReport {
    pub fn bare(engine: EngineState) -> Self {
        Self {
            engine,
            protocol_version: PROTOCOL_VERSION,
            panicked: false,
            hear_stream: false,
            buses: Vec::new(),
            master: l3o_core::Master::default(),
            stats: None,
            sources: None,
            engine_latency_ms: None,
        }
    }
}

/// What the daemon failed to do, in client-safe terms (no internals).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorReport {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    MalformedRequest,
    UnsupportedVersion,
    EngineNotRunning,
    EngineAlreadyRunning,
    EngineStartFailed,
    InvalidParameter,
    /// Rejected because global panic is active; clear it first.
    Panicked,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub version: u32,
    pub seq: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// One line of server output: either the response to a request, or a
/// server-initiated push on a subscribed connection. Clients demux by
/// parsing as [`ServerFrame`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub version: u32,
    pub seq: u64,
    pub ok: bool,
    pub status: Option<StatusReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorReport>,
}

/// Server-initiated frame on a subscribed connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PushFrame {
    pub version: u32,
    /// Server-side counter, unrelated to request `seq`.
    pub push_seq: u64,
    pub push: PushBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PushBody {
    Meters {
        sources: Vec<l3o_io::SourceSnapshot>,
        stats: l3o_io::RenderStatsSnapshot,
    },
    Status {
        engine: EngineState,
        panicked: bool,
        hear_stream: bool,
    },
}

/// Client-side demux of a server line. `PushFrame` is tried first: it is
/// distinguished by the required `push` key.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ServerFrame {
    Push(PushFrame),
    Response(Box<ResponseFrame>),
}

/// Validates a subscription request: non-empty, no duplicate kinds, rate
/// within 1..=60 Hz.
pub fn validate_subscribe(push: &[PushKind], rate_hz: u32) -> Result<(), WireError> {
    if push.is_empty() {
        return Err(WireError::Malformed);
    }
    let mut kinds = push.to_vec();
    kinds.sort_by_key(|k| format!("{k:?}"));
    kinds.dedup();
    if kinds.len() != push.len() {
        return Err(WireError::Malformed);
    }
    if rate_hz == 0 || rate_hz > 60 {
        return Err(WireError::Malformed);
    }
    Ok(())
}

/// Errors the server can hit before a request exists. Converted into an
/// error frame where possible, else the connection just closes.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum WireError {
    #[error("frame exceeds {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge,

    #[error("frame is not valid protocol version {PROTOCOL_VERSION} JSON")]
    Malformed,
}

/// Parses one request frame, enforcing size and version before anything else.
pub fn parse_request(raw: &[u8]) -> Result<RequestFrame, WireError> {
    if raw.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    let frame: RequestFrame = serde_json::from_slice(raw).map_err(|_| WireError::Malformed)?;
    if frame.version != PROTOCOL_VERSION {
        return Err(WireError::Malformed);
    }
    Ok(frame)
}

/// Validates gain values that serde cannot check (finite, in range).
pub fn validate_gain_db(db: f32) -> bool {
    db.is_finite() && (l3o_core::MIN_GAIN_DB..=l3o_core::MAX_GAIN_DB).contains(&db)
}

/// Serializes a response, refusing to produce an oversized frame.
pub fn write_response(frame: &ResponseFrame) -> Result<Vec<u8>, WireError> {
    let mut raw = serde_json::to_vec(frame).map_err(|_| WireError::Malformed)?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    raw.push(b'\n');
    Ok(raw)
}

/// Serializes a push frame, refusing to produce an oversized frame.
pub fn write_push(frame: &PushFrame) -> Result<Vec<u8>, WireError> {
    let mut raw = serde_json::to_vec(frame).map_err(|_| WireError::Malformed)?;
    if raw.len() > MAX_FRAME_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    raw.push(b'\n');
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use l3o_core::{Master, MixId, Send};

    fn frame(request: Request) -> RequestFrame {
        RequestFrame {
            version: PROTOCOL_VERSION,
            seq: 7,
            request,
        }
    }

    #[test]
    fn round_trips_versioned_frames() {
        let frame = frame(Request::SetBusGain {
            id: 2,
            gain_db: -6.0,
            muted: true,
        });
        let raw = serde_json::to_vec(&frame).unwrap();
        let parsed = parse_request(&raw).unwrap();
        assert_eq!(parsed, frame);
        assert_eq!(parsed.seq, 7);
    }

    #[test]
    fn all_v2_operations_round_trip() {
        let ops = [
            Request::Ping,
            Request::Status,
            Request::EngineStart,
            Request::EngineStop,
            Request::SetBusSend {
                id: 0,
                mix: MixId::Stream,
                send: Send::disabled(),
            },
            Request::SetMaster {
                master: Master::default(),
            },
            Request::SetChainBypass {
                id: 1,
                bypassed: true,
            },
            Request::SetEffectBypass {
                id: 1,
                index: 2,
                bypassed: false,
            },
            Request::ReorderChain {
                id: 1,
                order: vec![1, 0, 2],
            },
            Request::ResetChain { id: 1 },
            Request::LoadPreset {
                name: "Default".into(),
            },
            Request::SavePreset {
                name: "Default".into(),
                preset: l3o_core::Preset::default(),
            },
            Request::RemovePreset {
                name: "Default".into(),
            },
            Request::ListPresets,
            Request::GetConfig,
            Request::ListOutputDevices,
            Request::SetBusOutput {
                id: 0,
                device: Some("Analog Output - Razer".into()),
            },
            Request::SetConfig {
                patch: crate::config::ConfigPatch::default(),
            },
            Request::Subscribe {
                push: vec![PushKind::Meters],
                rate_hz: 30,
            },
            Request::Panic,
            Request::PanicClear,
            Request::HearStream { enabled: true },
        ];
        for op in ops {
            let parsed = parse_request(&serde_json::to_vec(&frame(op.clone())).unwrap()).unwrap();
            assert_eq!(parsed.request, op);
        }
    }

    #[test]
    fn rejects_wrong_version_garbage_and_oversize() {
        let wrong_version = br#"{"version":99,"seq":1,"op":"ping"}"#;
        assert!(matches!(
            parse_request(wrong_version),
            Err(WireError::Malformed)
        ));
        // v1 frames are rejected under v2.
        let v1 = br#"{"version":1,"seq":1,"op":"ping"}"#;
        assert!(matches!(parse_request(v1), Err(WireError::Malformed)));
        assert!(matches!(
            parse_request(b"not json at all"),
            Err(WireError::Malformed)
        ));
        assert!(matches!(
            parse_request(&vec![b'{'; MAX_FRAME_BYTES + 1]),
            Err(WireError::FrameTooLarge)
        ));
        let unknown_op = br#"{"version":2,"seq":1,"op":"delete_everything"}"#;
        assert!(matches!(
            parse_request(unknown_op),
            Err(WireError::Malformed)
        ));
    }

    #[test]
    fn subscribe_validation() {
        assert!(validate_subscribe(&[], 30).is_err());
        assert!(validate_subscribe(&[PushKind::Meters], 0).is_err());
        assert!(validate_subscribe(&[PushKind::Meters], 61).is_err());
        assert!(validate_subscribe(&[PushKind::Meters, PushKind::Meters], 30).is_err());
        assert!(validate_subscribe(&[PushKind::Meters, PushKind::Status], 60).is_ok());
        assert!(validate_subscribe(&[PushKind::Status], 1).is_ok());
    }

    #[test]
    fn server_frame_demux_pushes_and_responses() {
        let push = PushFrame {
            version: PROTOCOL_VERSION,
            push_seq: 3,
            push: PushBody::Status {
                engine: EngineState::Running,
                panicked: false,
                hear_stream: true,
            },
        };
        let line = write_push(&push).unwrap();
        let parsed: ServerFrame = serde_json::from_slice(line.trim_ascii()).unwrap();
        assert_eq!(parsed, ServerFrame::Push(push));

        let response = ResponseFrame {
            version: PROTOCOL_VERSION,
            seq: 9,
            ok: true,
            status: Some(StatusReport::bare(EngineState::Stopped)),
            result: None,
            error: None,
        };
        let line = write_response(&response).unwrap();
        let parsed: ServerFrame = serde_json::from_slice(line.trim_ascii()).unwrap();
        assert_eq!(parsed, ServerFrame::Response(Box::new(response)));
    }

    #[test]
    fn result_bodies_round_trip_and_stay_bounded() {
        let result = ResultBody::PresetList {
            names: vec!["a".into(); 64],
        };
        let response = ResponseFrame {
            version: PROTOCOL_VERSION,
            seq: 1,
            ok: true,
            status: Some(StatusReport::bare(EngineState::Stopped)),
            result: Some(result.clone()),
            error: None,
        };
        let line = write_response(&response).unwrap();
        let parsed: ResponseFrame = serde_json::from_slice(line.trim_ascii()).unwrap();
        assert_eq!(parsed.result, Some(result));

        // Device lists travel in the same envelope (settings menu).
        let devices = ResultBody::OutputDevices {
            devices: vec![l3o_io::OutputDeviceInfo {
                name: "Analog Output - Razer".into(),
                is_default: true,
                channels: 2,
                sample_rate: 48_000,
                sample_format: "F32".into(),
                min_buffer_frames: Some(64),
                max_buffer_frames: Some(4096),
            }],
        };
        let response = ResponseFrame {
            version: PROTOCOL_VERSION,
            seq: 2,
            ok: true,
            status: Some(StatusReport::bare(EngineState::Stopped)),
            result: Some(devices.clone()),
            error: None,
        };
        let line = write_response(&response).unwrap();
        let parsed: ResponseFrame = serde_json::from_slice(line.trim_ascii()).unwrap();
        assert_eq!(parsed.result, Some(devices));
    }

    #[test]
    fn non_finite_gains_fail_validation() {
        assert!(!validate_gain_db(f32::NAN));
        assert!(!validate_gain_db(f32::INFINITY));
        assert!(!validate_gain_db(120.0));
        assert!(validate_gain_db(-144.0));
        assert!(validate_gain_db(24.0));
        assert!(validate_gain_db(0.0));
    }

    #[test]
    fn responses_are_bounded() {
        let big = ResponseFrame {
            version: PROTOCOL_VERSION,
            seq: 1,
            ok: false,
            status: None,
            result: None,
            error: Some(ErrorReport {
                code: ErrorCode::Internal,
                message: "x".repeat(MAX_FRAME_BYTES),
            }),
        };
        assert!(matches!(
            write_response(&big),
            Err(WireError::FrameTooLarge)
        ));
    }
}
