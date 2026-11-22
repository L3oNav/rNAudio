//! The media registry: the seam between the engine's block queues and the
//! PipeWire thread.
//!
//! Producers for bus monitor captures and the consumer for the `L3O Stream`
//! playback live here so that **the PipeWire session can die and reconnect
//! without rebuilding the render graph**: the render side registers its ends
//! once; the PipeWire side looks them up on every push/pop. See
//! `docs/routing.md` (PipeWire restart policy).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::nodes::BusTarget;

/// One block of interleaved `f32` audio plus its layout. Deliberately a
/// mirror of `l3o_io::graph::CaptureChunk` so `l3o-pw` does not depend on
/// the I/O crate (the I/O crate depends on this one).
#[derive(Debug, Clone)]
pub struct CaptureChunk {
    pub samples: Vec<f32>,
    pub channels: usize,
    pub rate: u32,
}

/// Shared, thread-safe lookup between the daemon/io side (which registers
/// queue ends at graph-build time) and the PipeWire thread (which pushes and
/// pops audio). Every operation is non-blocking on the audio paths: the
/// mutex is held for a short map lookup only, never while doing I/O, and a
/// poisoned lock is treated as "nothing there" rather than a panic.
#[derive(Debug, Clone, Default)]
pub struct MediaRegistry {
    inner: Arc<Mutex<RegistryInner>>,
    /// Chunks dropped because a capture ring was full (producer side).
    pub capture_drops: Arc<AtomicU64>,
}

#[derive(Debug, Default)]
struct RegistryInner {
    captures: HashMap<BusTarget, rtrb::Producer<CaptureChunk>>,
    stream_out: Option<rtrb::Consumer<CaptureChunk>>,
}

fn lock(inner: &Mutex<RegistryInner>) -> Option<MutexGuard<'_, RegistryInner>> {
    inner.lock().ok()
}

impl MediaRegistry {
    /// Registers the producer a capture stream for `bus` pushes into.
    /// Re-registering replaces the previous end (engine restarts).
    pub fn register_capture(&self, bus: BusTarget, producer: rtrb::Producer<CaptureChunk>) {
        if let Some(mut guard) = lock(&self.inner) {
            guard.captures.insert(bus, producer);
        }
    }

    /// Registers the consumer the `L3O Stream` playback pops from.
    pub fn register_stream_out(&self, consumer: rtrb::Consumer<CaptureChunk>) {
        if let Some(mut guard) = lock(&self.inner) {
            guard.stream_out = Some(consumer);
        }
    }

    /// Removes every registered end (engine shutdown).
    pub fn clear(&self) {
        if let Some(mut guard) = lock(&self.inner) {
            guard.captures.clear();
            guard.stream_out = None;
        }
    }

    /// PipeWire thread side: pushes one captured block toward the engine.
    /// Returns false when no producer is registered or the queue is full;
    /// full queues count as a drop and are visible in telemetry.
    pub fn push_capture(&self, bus: BusTarget, chunk: CaptureChunk) -> bool {
        let Some(mut guard) = lock(&self.inner) else {
            return false;
        };
        let Some(producer) = guard.captures.get_mut(&bus) else {
            return false;
        };
        match producer.push(chunk) {
            Ok(()) => true,
            Err(chunk) => {
                drop(chunk);
                self.capture_drops.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// PipeWire thread side: pops the next block the engine rendered for the
    /// Stream mix. `None` means underrun (the playback fills silence).
    pub fn pop_stream_out(&self) -> Option<CaptureChunk> {
        let mut guard = lock(&self.inner)?;
        guard.stream_out.as_mut()?.pop().ok()
    }

    /// Diagnostics for status reports.
    pub fn capture_buses(&self) -> Vec<BusTarget> {
        let Some(guard) = lock(&self.inner) else {
            return Vec::new();
        };
        let mut buses: Vec<_> = guard.captures.keys().copied().collect();
        buses.sort_by_key(|b| format!("{b:?}"));
        buses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(v: f32) -> CaptureChunk {
        CaptureChunk {
            samples: vec![v; 8],
            channels: 2,
            rate: 48_000,
        }
    }

    #[test]
    fn push_and_pop_round_trip() {
        let registry = MediaRegistry::default();
        let (p, c) = rtrb::RingBuffer::<CaptureChunk>::new(4);
        registry.register_capture(BusTarget::Bus(0), p);
        assert!(registry.push_capture(BusTarget::Bus(0), chunk(0.5)));
        let got = c.pop().unwrap();
        assert_eq!(got.samples[0], 0.5);
    }

    #[test]
    fn full_queue_counts_drops_not_blocks() {
        let registry = MediaRegistry::default();
        let (p, _c) = rtrb::RingBuffer::<CaptureChunk>::new(1);
        registry.register_capture(BusTarget::Bus(1), p);
        assert!(registry.push_capture(BusTarget::Bus(1), chunk(0.1)));
        assert!(!registry.push_capture(BusTarget::Bus(1), chunk(0.2)));
        assert_eq!(registry.capture_drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unknown_bus_is_a_silent_noop() {
        let registry = MediaRegistry::default();
        // No producer registered: push fails cleanly, no panic.
        assert!(!registry.push_capture(BusTarget::Bus(2), chunk(0.1)));
        assert_eq!(registry.capture_drops.load(Ordering::Relaxed), 0);
        assert!(registry.pop_stream_out().is_none());
    }

    #[test]
    fn stream_out_registration_and_clear() {
        let registry = MediaRegistry::default();
        let (p, c) = rtrb::RingBuffer::<CaptureChunk>::new(4);
        registry.register_stream_out(c);
        p.push(chunk(0.9)).unwrap();
        let got = registry.pop_stream_out().unwrap();
        assert_eq!(got.samples[0], 0.9);
        registry.clear();
        assert!(registry.pop_stream_out().is_none());
        assert!(registry.capture_buses().is_empty());
    }
}
