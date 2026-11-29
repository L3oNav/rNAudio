//! Real-time DSP primitives and effect nodes.
//!
//! Every [`Processor`] is designed to run inside the audio callback: no
//! allocation, no locking and no panics on the hot path.
//!
//! # Contents
//!
//! - Effects: `ParametricEq`, `Compressor`, `Gate`, `DeEsser`,
//!   `LookaheadLimiter`, and the stereo tools `Pan`, `Balance`, `Width`.
//! - `Chain`: an ordered list built from `EffectSpec`, capped at
//!   `l3o_core::MAX_CHAIN_EFFECTS`.
//! - `Smoothed`: one-pole parameter ramps, which is how every gain change
//!   stays click-free.
//! - [`analysis`]: peak/RMS, K-weighting and loudness helpers used for
//!   metering.
//! - [`denoise`]: the `Denoiser` trait; `NoopDenoiser` is the honest fallback
//!   until a frame-based suppressor lands.
//!
//! # How it is built
//!
//! State is allocated in `prepare`/`new`; `process` only mutates it.
//! `AudioBlock` is a borrowed interleaved slice plus its layout, so processors
//! never copy buffers. Coefficients are computed off the audio thread and
//! swapped in as plain `Copy` values.


pub mod analysis;
pub mod smooth;

mod biquad;
mod chain;
mod deesser;
mod dynamics;
mod eq;
mod limiter;
mod stereo;

pub mod denoise;

pub use biquad::{Biquad, BiquadCoeffs, BiquadKind};
pub use chain::{Chain, ChainError};
pub use deesser::DeEsser;
pub use denoise::{Denoiser, NoopDenoiser};
pub use dynamics::{Compressor, Gate};
pub use eq::ParametricEq;
pub use limiter::LookaheadLimiter;
pub use smooth::Smoothed;
pub use stereo::{Balance, Pan, Width};

/// An interleaved block of `f32` samples.
#[derive(Debug)]
pub struct AudioBlock<'a> {
    pub data: &'a mut [f32],
    pub channels: usize,
    pub sample_rate: u32,
}

impl<'a> AudioBlock<'a> {
    pub fn new(data: &'a mut [f32], channels: usize, sample_rate: u32) -> Self {
        debug_assert!(channels > 0);
        debug_assert_eq!(data.len() % channels, 0);
        Self {
            data,
            channels,
            sample_rate,
        }
    }

    pub fn frames(&self) -> usize {
        self.data.len() / self.channels
    }
}

/// A single node in a processing chain.
pub trait Processor: Send {
    fn name(&self) -> &'static str;
    fn prepare(&mut self, sample_rate: u32, max_block_frames: usize);
    fn process(&mut self, block: &mut AudioBlock<'_>);
    fn reset(&mut self);
    fn latency_frames(&self) -> usize {
        0
    }
}

/// A gain node with click-free parameter changes.
///
/// Changes ramp linearly from the current value to the target over the
/// configured duration (5–20 ms in engine use), so there is never a
/// per-sample discontinuity.
pub struct Gain {
    gain: Smoothed,
}

impl Gain {
    /// `smoothing_ms` is the ramp duration from old to new value.
    pub fn new(sample_rate: u32, smoothing_ms: f32) -> Self {
        let ramp_frames = (smoothing_ms.max(0.1) / 1000.0 * sample_rate as f32)
            .ceil()
            .max(1.0) as usize;
        Self {
            gain: Smoothed::new(1.0, ramp_frames).with_ramp(ramp_frames),
        }
    }

    fn ramp_frames(&self, sample_rate: u32) -> usize {
        (smooth::DEFAULT_RAMP_MS / 1000.0 * sample_rate as f32)
            .ceil()
            .max(1.0) as usize
    }

    pub fn set_gain_db(&mut self, db: f32) {
        self.set_target(l3o_core::db_to_linear(db));
    }

    pub fn set_target(&mut self, linear: f32) {
        self.gain.set_target(linear.clamp(0.0, 16.0));
    }

    pub fn current(&self) -> f32 {
        self.gain.current()
    }
}

impl Processor for Gain {
    fn name(&self) -> &'static str {
        "gain"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        let ramp = self.ramp_frames(sample_rate);
        self.gain = self.gain.with_ramp(ramp);
    }

    fn process(&mut self, block: &mut AudioBlock<'_>) {
        if self.gain.settled() {
            let current = self.gain.current();
            if current != 1.0 {
                for sample in block.data.iter_mut() {
                    *sample *= current;
                }
            }
            return;
        }
        for frame in block.data.chunks_mut(block.channels) {
            let g = self.gain.advance();
            for sample in frame {
                *sample *= g;
            }
        }
    }

    fn reset(&mut self) {
        self.gain.snap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_reaches_target() {
        let mut gain = Gain::new(48_000, 5.0);
        gain.set_target(0.5);
        let mut data = vec![1.0f32; 48_000 * 2];
        let mut block = AudioBlock::new(&mut data, 2, 48_000);
        gain.process(&mut block);
        assert!((gain.current() - 0.5).abs() < 1e-3);
        assert!((data[data.len() - 1] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn unity_gain_is_bit_exact() {
        let mut gain = Gain::new(48_000, 5.0);
        let mut data = vec![0.25f32, -0.25, 0.5, -0.5];
        let original = data.clone();
        let mut block = AudioBlock::new(&mut data, 2, 48_000);
        gain.process(&mut block);
        assert_eq!(data, original);
    }

    #[test]
    fn muted_gain_produces_silence() {
        let mut gain = Gain::new(48_000, 1.0);
        gain.set_target(0.0);
        let mut data = vec![1.0f32; 48_000 * 2];
        let mut block = AudioBlock::new(&mut data, 2, 48_000);
        gain.process(&mut block);
        // The ramp is click-free, so only the tail must be silent.
        let tail = &data[data.len() - 2_000..];
        assert!(tail.iter().all(|s| s.abs() < 1e-4));
    }

    #[test]
    fn block_frame_count() {
        let mut data = vec![0.0f32; 6];
        let block = AudioBlock::new(&mut data, 2, 48_000);
        assert_eq!(block.frames(), 3);
    }
}
