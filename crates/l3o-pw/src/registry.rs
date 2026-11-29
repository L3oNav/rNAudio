//! The seam between the render callback and the PipeWire thread.
//!
//! The graph writes the Stream mix and the processed mic through two
//! allocation-free `rtrb` rings; the PipeWire stream callbacks drain them.
//! Re-registering replaces the previous end, so an engine restart never needs
//! to rebuild the PipeWire side.

use std::sync::{Arc, Mutex, MutexGuard};

/// Shared ends of the two tap rings (stereo interleaved `f32`).
#[derive(Debug, Clone, Default)]
pub struct MediaRegistry {
    inner: Arc<Mutex<Rings>>,
}

#[derive(Debug, Default)]
struct Rings {
    stream: Option<rtrb::Consumer<f32>>,
    mic: Option<rtrb::Consumer<f32>>,
}

fn lock(inner: &Mutex<Rings>) -> Option<MutexGuard<'_, Rings>> {
    // A poisoned lock means a panicking audio thread; silence, never panic.
    inner.lock().ok()
}

impl MediaRegistry {
    /// Registers the consumer the `L3O Stream` playback pops from.
    pub fn register_stream(&self, consumer: rtrb::Consumer<f32>) {
        if let Some(mut rings) = lock(&self.inner) {
            rings.stream = Some(consumer);
        }
    }

    /// Registers the consumer the `L3O Microphone` source pops from.
    pub fn register_mic(&self, consumer: rtrb::Consumer<f32>) {
        if let Some(mut rings) = lock(&self.inner) {
            rings.mic = Some(consumer);
        }
    }

    /// Drops both ends (engine shutdown).
    pub fn clear(&self) {
        if let Some(mut rings) = lock(&self.inner) {
            rings.stream = None;
            rings.mic = None;
        }
    }

    /// Drops the mic end only (virtual microphone disabled).
    pub fn clear_mic(&self) {
        if let Some(mut rings) = lock(&self.inner) {
            rings.mic = None;
        }
    }

    /// PipeWire thread side: fills `out` with the audience mix. Returns how
    /// many samples were written; the rest is silence.
    pub fn pop_stream(&self, out: &mut [f32]) -> usize {
        let Some(mut rings) = lock(&self.inner) else {
            return 0;
        };
        pop(rings.stream.as_mut(), out)
    }

    /// PipeWire thread side: fills `out` with the processed mic.
    pub fn pop_mic(&self, out: &mut [f32]) -> usize {
        let Some(mut rings) = lock(&self.inner) else {
            return 0;
        };
        pop(rings.mic.as_mut(), out)
    }
}

fn pop(ring: Option<&mut rtrb::Consumer<f32>>, out: &mut [f32]) -> usize {
    let Some(ring) = ring else { return 0 };
    let mut written = 0;
    while written < out.len() {
        match ring.pop() {
            Ok(sample) => {
                out[written] = sample;
                written += 1;
            }
            // Empty or the producer was dropped: underrun.
            Err(_) => break,
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_ring_roundtrip_and_clear() {
        let registry = MediaRegistry::default();
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(8);
        registry.register_stream(consumer);
        for sample in [0.1, 0.2, 0.3] {
            producer.push(sample).unwrap();
        }
        let mut out = [0.0; 8];
        assert_eq!(registry.pop_stream(&mut out), 3);
        assert_eq!(&out[..3], &[0.1, 0.2, 0.3]);
        assert_eq!(registry.pop_stream(&mut out), 0, "empty ring is silence");

        registry.clear();
        producer.push(0.5).unwrap();
        assert_eq!(
            registry.pop_stream(&mut out),
            0,
            "cleared ring stays silent"
        );
    }

    #[test]
    fn mic_ring_is_independent_from_stream() {
        let registry = MediaRegistry::default();
        let (mut sp, sc) = rtrb::RingBuffer::<f32>::new(4);
        let (mut mp, mc) = rtrb::RingBuffer::<f32>::new(4);
        registry.register_stream(sc);
        registry.register_mic(mc);
        sp.push(1.0).unwrap();
        mp.push(2.0).unwrap();
        let mut out = [0.0; 4];
        assert_eq!(registry.pop_mic(&mut out), 1);
        assert_eq!(out[0], 2.0);
        assert_eq!(registry.pop_stream(&mut out), 1);
        assert_eq!(out[0], 1.0);
    }
}
