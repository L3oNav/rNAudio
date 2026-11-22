//! Bus targets and per-node state for the owned sink lifecycle.

use crate::tags;

/// A routing target: one of the six stable bus ids or the stream sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BusTarget {
    /// Stable bus id 0..=5.
    Bus(u8),
    /// The separate `L3O Stream` sink OBS captures.
    Stream,
}

impl BusTarget {
    pub fn bus_tag(self) -> &'static str {
        tags::bus_tag(self)
    }

    pub fn name(self) -> &'static str {
        crate::sink_name(self)
    }
}

/// What happened to one sink during an ensure pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkState {
    /// We created a new node.
    Created,
    /// An owned node for this instance and target already existed.
    Reused,
}

/// A PipeWire node we know about (owned or foreign).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    pub id: u32,
    pub name: String,
    pub media_class: Option<String>,
    /// `l3o.bus` tag if this is an L3O sink.
    pub bus: Option<BusTarget>,
    /// `l3o.instance` tag if L3O-owned.
    pub instance: Option<String>,
}

impl NodeInfo {
    pub fn is_owned(&self) -> bool {
        self.instance.is_some()
    }
}

/// Result of ensuring one sink exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInfo {
    pub target: BusTarget,
    pub node_id: u32,
    pub name: String,
    pub state: SinkState,
}
