//! L3O's owned PipeWire routing: bus sinks, monitor capture, stream moves,
//! and the `L3O Stream` output — Phase 3 of the development plan.
//!
//! Design rules (from `docs/routing.md`):
//! - We only ever destroy nodes that carry our `l3o.instance` tag.
//! - Foreign nodes, user routes, and other clients' state are never touched.
//! - PipeWire absence and stale state are explicit return values, never
//!   panics.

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
