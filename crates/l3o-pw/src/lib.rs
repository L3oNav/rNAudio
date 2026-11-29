//! L3O's owned PipeWire routing: virtual sinks, the audience playback, the
//! virtual microphone, and the ownership/cleanup rules around them.
//!
//! # Model
//!
//! One client thread owns a PipeWire main loop. Callers use `PwSession`, which
//! sends commands over a channel and waits for a bounded reply; no PipeWire
//! type ever leaves that thread.
//!
//! - Sinks: `adapter` nodes wrapping `support.null-audio-sink`, one per bus.
//!   The adapter is what adds monitor ports and the volume `Props`; a bare
//!   `spa-node-factory` node has neither (it reads as 0 % and captures
//!   nothing).
//! - Ownership: every node carries `l3o.instance` and `l3o.bus` tags; cleanup
//!   only destroys nodes matching the caller's instance.
//! - Registry cache: PipeWire announces the graph once, when the registry is
//!   bound, so one listener lives for the whole session and every command
//!   reads its map. Absent keys never clear cached tags: a node re-announces
//!   its `info` after activation without the custom keys.
//! - Streams: `L3O Stream Out` plays the audience mix into the Stream sink
//!   through explicit `link-factory` links (never `AUTOCONNECT`, which routes
//!   it to the default speakers), and `L3O Microphone` is an `Audio/Source`
//!   apps link to.
//! - Audio path: the render thread writes fixed `f32` blocks into two `rtrb`
//!   rings (`MediaRegistry`); the stream callbacks drain them and fill only
//!   `Buffer::requested()` frames, not the whole buffer capacity.
//!
//! Missing PipeWire is `PwError::Unavailable`, never a panic.


use thiserror::Error;

pub mod nodes;
mod registry;
pub mod session;

pub use nodes::{BusTarget, NodeInfo, SinkInfo, SinkState};
pub use registry::MediaRegistry;
pub use session::{PortDirection, PortInfo, PwSession};

/// Errors from the PipeWire layer. `Unavailable` is the expected state on
/// machines without a running PipeWire daemon.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PwError {
    #[error("pipewire is not available (no daemon socket)")]
    Unavailable,

    #[error("pipewire operation failed: {0}")]
    Operation(String),

    #[error("timed out waiting for pipewire")]
    Timeout,

    #[error("node disappeared before it could be verified")]
    NodeLost,
}

/// Default display names for the six bus sinks and the stream sink.
pub fn sink_name(target: BusTarget) -> &'static str {
    match target {
        BusTarget::Bus(0) => "L3O Game",
        BusTarget::Bus(1) => "L3O Chat",
        BusTarget::Bus(2) => "L3O Media",
        BusTarget::Bus(3) => "L3O Aux",
        BusTarget::Bus(4) => "L3O Mic",
        BusTarget::Bus(5) => "L3O System",
        BusTarget::Bus(_) => "L3O Bus",
        BusTarget::Stream => "L3O Stream",
    }
}

/// Property tags used for ownership and identity.
pub mod tags {
    pub const INSTANCE: &str = "l3o.instance";
    pub const BUS: &str = "l3o.bus";

    /// Short stable bus identifiers stored in the `l3o.bus` property.
    pub fn bus_tag(target: crate::nodes::BusTarget) -> &'static str {
        match target {
            crate::nodes::BusTarget::Bus(0) => "game",
            crate::nodes::BusTarget::Bus(1) => "chat",
            crate::nodes::BusTarget::Bus(2) => "media",
            crate::nodes::BusTarget::Bus(3) => "aux",
            crate::nodes::BusTarget::Bus(4) => "mic",
            crate::nodes::BusTarget::Bus(5) => "system",
            crate::nodes::BusTarget::Bus(_) => "unknown",
            crate::nodes::BusTarget::Stream => "stream",
        }
    }

    pub fn from_bus_tag(tag: &str) -> Option<crate::nodes::BusTarget> {
        match tag {
            "game" => Some(crate::nodes::BusTarget::Bus(0)),
            "chat" => Some(crate::nodes::BusTarget::Bus(1)),
            "media" => Some(crate::nodes::BusTarget::Bus(2)),
            "aux" => Some(crate::nodes::BusTarget::Bus(3)),
            "mic" => Some(crate::nodes::BusTarget::Bus(4)),
            "system" => Some(crate::nodes::BusTarget::Bus(5)),
            "stream" => Some(crate::nodes::BusTarget::Stream),
            _ => None,
        }
    }
}

/// All bus targets: the six buses plus the stream sink.
pub const ALL_TARGETS: [nodes::BusTarget; 7] = [
    nodes::BusTarget::Bus(0),
    nodes::BusTarget::Bus(1),
    nodes::BusTarget::Bus(2),
    nodes::BusTarget::Bus(3),
    nodes::BusTarget::Bus(4),
    nodes::BusTarget::Bus(5),
    nodes::BusTarget::Stream,
];
