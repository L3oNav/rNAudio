//! Per-bus physical outputs.
//!
//! A bus assigned to a device other than the Monitor output leaves the Monitor
//! mix and is played on its own cpal stream. There is still exactly one render
//! clock: the Monitor device callback runs the engine and pushes the stems of
//! every direct device into that device's bounded ring buffer. Each direct
//! device drains its ring at its own rate and converts in its own callback.
//!
//! The rings are the clock-domain boundary. On a PipeWire/ALSA stack every
//! device hangs off the same graph clock, so drift is scheduling jitter only;
//! on bare `hw:` devices the two clocks really are independent, and the rings
//! absorb drift up to their capacity — beyond that the counters move and the
//! consumer plays silence instead of blocking the render thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cpal::{FromSample, SizedSample};

use l3o_core::{BusId, CANONICAL_SAMPLE_RATE, MAX_CHANNELS};

use crate::convert::{ConvertError, LinearResampler};

/// Ring capacity per direct device, in frames of that device's rate: about
/// 250 ms at 48 kHz. Large enough for scheduling jitter, small enough that a
/// stalled device does not add audible latency.
const RING_FRAMES: usize = 12_000;

/// Staging capacity for the per-device resampler, in engine frames.
const RESAMPLER_FRAMES: usize = 8_192;

/// One bus routed to its own physical device (from the preset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusOutput {
    pub bus: BusId,
    /// Exact cpal device name.
    pub device: String,
}

/// Turns bus assignments into direct-output slots.
///
/// Returns one slot per distinct device and the bus → slot map. Buses that
/// name the Monitor device stay in the Monitor mix (equivalent audio, without
/// opening the same device twice); empty names are ignored.
pub fn plan<'a>(
    assignments: impl IntoIterator<Item = &'a BusOutput>,
    monitor_device: Option<&str>,
) -> (Vec<String>, Vec<(BusId, usize)>) {
    let mut devices: Vec<String> = Vec::new();
    let mut routing: Vec<(BusId, usize)> = Vec::new();

    for assignment in assignments {
        if assignment.device.trim().is_empty() {
            continue;
        }
        if monitor_device.is_some_and(|monitor| monitor == assignment.device) {
            continue;
        }
        let slot = match devices
            .iter()
            .position(|device| device == &assignment.device)
        {
            Some(slot) => slot,
            None => {
                devices.push(assignment.device.clone());
                devices.len() - 1
            }
        };
        routing.push((assignment.bus, slot));
    }

    (devices, routing)
}

/// Health of one direct output, for `Status` and the GUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectOutputStats {
    pub device: String,
    /// Callbacks that found the ring empty and played silence.
    pub underruns: u64,
    /// Stems dropped because the ring was full (consumer too slow).
    pub overruns: u64,
}

/// Creates the two halves of one direct output: the feed goes into the render
/// callback, the sink into that device's callback.
pub fn direct_output(
    slot: usize,
    device: &str,
    device_rate: u32,
    device_channels: usize,
    block_frames: usize,
) -> Result<(DirectFeed, DirectSink, DirectCounters), ConvertError> {
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(RING_FRAMES * device_channels);
    let counters = DirectCounters::new(device);

    let feed = DirectFeed::new(
        slot,
        device_rate,
        device_channels,
        block_frames,
        producer,
        counters.clone(),
    )?;
    let sink = DirectSink {
        ring: consumer,
        channels: device_channels,
        counters: counters.clone(),
    };

    Ok((feed, sink, counters))
}

/// Shared counters for one direct output (both halves hold a clone).
#[derive(Debug, Clone, Default)]
pub struct DirectCounters {
    underruns: Arc<AtomicU64>,
    overruns: Arc<AtomicU64>,
    device: Arc<str>,
}

impl DirectCounters {
    fn new(device: &str) -> Self {
        Self {
            device: Arc::from(device),
            ..Self::default()
        }
    }

    pub fn snapshot(&self) -> DirectOutputStats {
        DirectOutputStats {
            device: self.device.to_string(),
            underruns: self.underruns.load(Ordering::Relaxed),
            overruns: self.overruns.load(Ordering::Relaxed),
        }
    }
}

/// Render-side half: stages one engine block for one device.
pub struct DirectFeed {
    /// Slot index inside `MixAccumulator::direct`.
    pub slot: usize,
    channels: usize,
    block_frames: usize,
    /// Engine stereo → device channels at the engine rate.
    adapted: Vec<f32>,
    resampler: Option<LinearResampler>,
    ring: rtrb::Producer<f32>,
    counters: DirectCounters,
    /// Scratch for one resampled block (device frames × channels).
    resampled: Vec<f32>,
}

impl DirectFeed {
    fn new(
        slot: usize,
        device_rate: u32,
        channels: usize,
        block_frames: usize,
        ring: rtrb::Producer<f32>,
        counters: DirectCounters,
    ) -> Result<Self, ConvertError> {
        let resampler = if device_rate == CANONICAL_SAMPLE_RATE {
            None
        } else {
            Some(LinearResampler::new(
                CANONICAL_SAMPLE_RATE,
                device_rate,
                channels,
                RESAMPLER_FRAMES,
            )?)
        };
        let resampled_frames = (block_frames as u64 * device_rate as u64)
            .div_ceil(CANONICAL_SAMPLE_RATE as u64) as usize
            + MAX_CHANNELS;
        Ok(Self {
            slot,
            channels,
            block_frames,
            adapted: vec![0.0; block_frames * channels],
            resampler,
            ring,
            counters,
            resampled: vec![0.0; resampled_frames * channels],
        })
    }

    /// Pushes one stereo engine block (`block_frames * 2` samples).
    ///
    /// Never allocates and never blocks: if the ring is full the tail is
    /// dropped and counted.
    pub fn push(&mut self, stems: &[f32]) {
        let frames = (stems.len() / MAX_CHANNELS).min(self.block_frames);
        if frames == 0 {
            return;
        }
        adapt(
            &stems[..frames * MAX_CHANNELS],
            self.channels,
            &mut self.adapted[..frames * self.channels],
        );

        match &mut self.resampler {
            None => self.push_ring(frames * self.channels),
            Some(resampler) => {
                if resampler
                    .push(&self.adapted[..frames * self.channels])
                    .is_err()
                {
                    // Staging full means the consumer stopped; nothing to add
                    // this block, the underrun counter will show it.
                    self.counters.overruns.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                let available = resampler.available();
                let room = self.resampled.len() / self.channels;
                let take = available.min(room);
                let src = resampler.output();
                let len = take * self.channels;
                self.resampled[..len].copy_from_slice(&src[..len]);
                resampler.consume(take);
                self.copy_into_ring(len);
            }
        }
    }

    fn push_ring(&mut self, len: usize) {
        let len = len.min(self.adapted.len());
        for sample in &self.adapted[..len] {
            if self.ring.push(*sample).is_err() {
                self.counters.overruns.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }

    fn copy_into_ring(&mut self, len: usize) {
        let mut dropped = false;
        for sample in &self.resampled[..len] {
            if self.ring.push(*sample).is_err() {
                dropped = true;
                break;
            }
        }
        if dropped {
            self.counters.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Device-side half: drains a ring into a cpal callback buffer.
pub struct DirectSink {
    ring: rtrb::Consumer<f32>,
    channels: usize,
    counters: DirectCounters,
}

impl DirectSink {
    /// Fills `dst` completely; a short ring yields silence and moves the
    /// underrun counter instead of blocking or panicking.
    pub fn fill<T>(&mut self, dst: &mut [T])
    where
        T: SizedSample + FromSample<f32>,
    {
        let len = dst.len() - dst.len() % self.channels.max(1);
        let mut filled = 0;
        while filled < len {
            match self.ring.pop() {
                Ok(sample) => {
                    dst[filled] = T::from_sample(sample);
                    filled += 1;
                }
                Err(_) => break,
            }
        }
        if filled < len {
            self.counters.underruns.fetch_add(1, Ordering::Relaxed);
            for sample in &mut dst[filled..len] {
                *sample = T::from_sample(0.0f32);
            }
        }
    }
}

/// Copies engine stereo into a device channel layout (1 = mono downmix,
/// 2 = unchanged, more = alternating L/R).
fn adapt(stems: &[f32], channels: usize, dst: &mut [f32]) {
    let frames = dst.len().checked_div(channels).unwrap_or(0);
    for frame in 0..frames {
        let left = stems[frame * MAX_CHANNELS];
        let right = stems[frame * MAX_CHANNELS + 1];
        if channels == 1 {
            dst[frame] = (left + right) * 0.5;
            continue;
        }
        for channel in 0..channels {
            dst[frame * channels + channel] = if channel % 2 == 0 { left } else { right };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus(id: u32, device: &str) -> BusOutput {
        BusOutput {
            bus: BusId(id),
            device: device.into(),
        }
    }

    #[test]
    fn plan_groups_devices_and_skips_the_monitor() {
        let assignments = [
            bus(0, "Razer"),
            bus(1, "Razer"),
            bus(2, "HDMI"),
            bus(3, "Monitor Device"),
            bus(4, ""),
        ];
        let (devices, routing) = plan(&assignments, Some("Monitor Device"));

        assert_eq!(devices, vec!["Razer".to_string(), "HDMI".to_string()]);
        assert_eq!(routing, vec![(BusId(0), 0), (BusId(1), 0), (BusId(2), 1)]);
    }

    #[test]
    fn plan_without_monitor_keeps_every_device() {
        let assignments = [bus(0, "Razer")];
        let (devices, routing) = plan(&assignments, None);
        assert_eq!(devices, vec!["Razer".to_string()]);
        assert_eq!(routing, vec![(BusId(0), 0)]);
    }

    #[test]
    fn equal_rate_feed_fills_the_sink_sample_exactly() {
        let (mut feed, mut sink, counters) = direct_output(0, "Razer", 48_000, 2, 4).unwrap();

        let stems = vec![0.25f32; 4 * 2];
        feed.push(&stems);

        let mut out = vec![0.0f32; 4 * 2];
        sink.fill(&mut out);

        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
        let stats = counters.snapshot();
        assert_eq!(stats.underruns, 0);
        assert_eq!(stats.overruns, 0);
        assert_eq!(stats.device, "Razer");
    }

    #[test]
    fn empty_ring_plays_silence_and_counts() {
        let (_feed, mut sink, counters) = direct_output(0, "Razer", 48_000, 2, 4).unwrap();
        let mut out = vec![1.0f32; 8];
        sink.fill(&mut out);

        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(counters.snapshot().underruns, 1);
    }

    #[test]
    fn mono_device_gets_a_downmix() {
        let (mut feed, mut sink, _counters) = direct_output(0, "Mono", 48_000, 1, 2).unwrap();
        feed.push(&[1.0, 0.0, 0.5, 0.5]);
        let mut out = vec![0.0f32; 2];
        sink.fill(&mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn other_rate_is_resampled_and_bounded() {
        let (mut feed, mut sink, counters) = direct_output(0, "Half", 24_000, 2, 256).unwrap();
        let stems = vec![0.1f32; 256 * 2];
        for _ in 0..4 {
            feed.push(&stems);
        }

        let mut out = vec![0.0f32; 2 * 256];
        sink.fill(&mut out);

        // 4 blocks of 256 frames at 48 kHz is ~1024 frames at 24 kHz, which is
        // more than one 256-frame callback: the sink must be satisfied.
        assert!(out.iter().all(|s| (*s - 0.1).abs() < 1e-3));
        assert_eq!(counters.snapshot().underruns, 0);
    }

    #[test]
    fn ring_overflow_is_counted_not_blocking() {
        let (mut feed, _sink, counters) = direct_output(0, "Razer", 48_000, 2, 32).unwrap();
        let stems = vec![0.5f32; 32 * 2];
        // RING_FRAMES / 32 blocks fill the ring; push well past it.
        for _ in 0..(RING_FRAMES / 32 + 8) {
            feed.push(&stems);
        }
        assert!(counters.snapshot().overruns > 0);
    }
}
