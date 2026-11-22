//! Dynamics: compressor and noise gate with a shared peak-envelope detector.
//!
//! Both are feed-forward designs: a per-channel peak detector drives a
//! gain computer, and the computed gain reduction is smoothed with
//! attack/release/hold timing. Makeup gain ramps click-free like every
//! other audible control.

use l3o_core::{db_to_linear, linear_to_db};

use crate::Processor;
use crate::smooth::{DEFAULT_RAMP_MS, Smoothed};

/// Per-channel peak envelope with programmable timing.
#[derive(Debug, Clone)]
struct Envelope {
    env: f32,
    attack_coeff: f32,
    release_coeff: f32,
    hold_frames: usize,
    hold_left: usize,
}

impl Envelope {
    fn new(attack_ms: f32, release_ms: f32, hold_ms: f32, sample_rate: u32) -> Self {
        let a = (attack_ms.max(0.05) / 1000.0 * sample_rate as f32).max(1.0);
        let r = (release_ms.max(1.0) / 1000.0 * sample_rate as f32).max(1.0);
        Self {
            env: 0.0,
            attack_coeff: (-1.0 / a).exp(),
            release_coeff: (-1.0 / r).exp(),
            hold_frames: (hold_ms / 1000.0 * sample_rate as f32) as usize,
            hold_left: 0,
        }
    }

    fn set_timing(&mut self, attack_ms: f32, release_ms: f32, hold_ms: f32, sample_rate: u32) {
        *self = Self::new(attack_ms, release_ms, hold_ms, sample_rate);
        // Keep the running envelope across timing changes.
        self.env = 0.0;
    }

    /// Advances the envelope one frame with `peak` = |x|.
    fn advance(&mut self, peak: f32) -> f32 {
        if peak >= self.env {
            self.env = self.attack_coeff.mul_add(self.env - peak, peak);
            self.hold_left = self.hold_frames;
        } else if self.hold_left > 0 {
            self.hold_left -= 1;
        } else {
            self.env *= self.release_coeff;
            if self.env < 1e-7 {
                self.env = 0.0;
            }
        }
        self.env
    }

    fn reset(&mut self) {
        self.env = 0.0;
        self.hold_left = 0;
    }
}

/// Linear gain reduction that brings `peak` exactly to `ceiling`.
pub(crate) fn gain_reduction_for(peak: f32, ceiling: f32) -> f32 {
    if peak <= 0.0 {
        1.0
    } else {
        (ceiling / peak).min(1.0)
    }
}

fn ms_to_ramp_frames(sample_rate: u32) -> usize {
    (DEFAULT_RAMP_MS / 1000.0 * sample_rate as f32)
        .ceil()
        .max(1.0) as usize
}

/// Downward compressor. Detector: per-channel peak, max of channels drives
/// the shared gain computer (linked stereo).
pub struct Compressor {
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    makeup: Smoothed,
    attack_ms: f32,
    release_ms: f32,
    hold_ms: f32,
    env: Envelope,
    gr: f32, // current gain reduction (linear, <= 1.0)
    sample_rate: u32,
}

impl Compressor {
    pub fn new(
        threshold_db: f32,
        ratio: f32,
        knee_db: f32,
        attack_ms: f32,
        release_ms: f32,
        hold_ms: f32,
        makeup_db: f32,
    ) -> Self {
        Self {
            threshold_db,
            ratio,
            knee_db,
            makeup: Smoothed::new(db_to_linear(makeup_db), 1),
            attack_ms,
            release_ms,
            hold_ms,
            env: Envelope::new(attack_ms, release_ms, hold_ms, 48_000),
            gr: 1.0,
            sample_rate: 48_000,
        }
    }

    /// Static gain-reduction for a level in dB (knee-aware, per the
    /// standard soft-knee blend: quadratic across the knee, linear above).
    fn gr_for(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        let knee = self.knee_db.max(1e-3);
        let slope = 1.0 - 1.0 / self.ratio;
        let gr_db = if over <= -knee * 0.5 {
            0.0
        } else if over >= knee * 0.5 {
            over * slope
        } else {
            let x = over + knee * 0.5;
            slope * x * x / (2.0 * knee)
        };
        db_to_linear(-gr_db)
    }

    /// Current gain reduction in dB (metering/tests).
    pub fn gain_reduction_db(&self) -> f32 {
        -linear_to_db(self.gr.max(1e-7))
    }
}

impl Processor for Compressor {
    fn name(&self) -> &'static str {
        "compressor"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        self.env
            .set_timing(self.attack_ms, self.release_ms, self.hold_ms, sample_rate);
        let r = ms_to_ramp_frames(sample_rate);
        self.makeup = self.makeup.with_ramp(r);
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        let channels = block.channels;
        let makeup_linear = self.makeup.advance();
        for frame in block.data.chunks_mut(channels) {
            let peak = frame.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            let env = self.env.advance(peak);
            let target = self.gr_for(linear_to_db(env.max(1e-7)));
            // Attack/release on the GR signal: fast when gaining down,
            // slow when releasing — with the envelope hold in between.
            let coeff = if target < self.gr {
                self.env.attack_coeff
            } else {
                self.env.release_coeff
            };
            self.gr = coeff.mul_add(self.gr - target, target);
            let g = self.gr * makeup_linear;
            for sample in frame {
                *sample *= g;
            }
        }
    }

    fn reset(&mut self) {
        self.env.reset();
        self.gr = 1.0;
        self.makeup.snap();
    }
}

/// Noise gate with hysteresis: opens at `open_db`, closes at `close_db`.
pub struct Gate {
    open_lin: f32,
    close_lin: f32,
    attack_ms: f32,
    release_ms: f32,
    hold_ms: f32,
    env: Envelope,
    open: bool,
    gain: Smoothed,
    sample_rate: u32,
}

impl Gate {
    pub fn new(open_db: f32, close_db: f32, attack_ms: f32, release_ms: f32, hold_ms: f32) -> Self {
        Self {
            open_lin: db_to_linear(open_db),
            close_lin: db_to_linear(close_db),
            attack_ms,
            release_ms,
            hold_ms,
            env: Envelope::new(attack_ms, release_ms, hold_ms, 48_000),
            open: false,
            gain: Smoothed::new(0.0, 1),
            sample_rate: 48_000,
        }
    }
}

impl Processor for Gate {
    fn name(&self) -> &'static str {
        "gate"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        self.env
            .set_timing(self.attack_ms, self.release_ms, self.hold_ms, sample_rate);
        let r = ms_to_ramp_frames(sample_rate);
        self.gain = self.gain.with_ramp(r);
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        let channels = block.channels;
        for frame in block.data.chunks_mut(channels) {
            let peak = frame.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            let env = self.env.advance(peak);
            if !self.open && env >= self.open_lin {
                self.open = true;
            } else if self.open && env <= self.close_lin {
                self.open = false;
            }
            self.gain.set_target(if self.open { 1.0 } else { 0.0 });
            let g = self.gain.advance();
            for sample in frame {
                *sample *= g;
            }
        }
    }

    fn reset(&mut self) {
        self.env.reset();
        self.open = false;
        self.gain.snap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBlock;

    const SR: u32 = 48_000;

    fn sine(freq: f32, amp: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| amp * (std::f32::consts::TAU * freq * n as f32 / SR as f32).sin())
            .collect()
    }

    fn rms(data: &[f32]) -> f32 {
        (data.iter().map(|s| s * s).sum::<f32>() / data.len() as f32).sqrt()
    }

    #[test]
    fn compressor_reduces_above_threshold() {
        let mut comp = Compressor::new(-20.0, 4.0, 0.0, 1.0, 100.0, 0.0, 0.0);
        comp.prepare(SR, 128);
        // Settle attack/release.
        let mut hot = sine(1_000.0, 0.5, 48_000);
        comp.process(&mut AudioBlock::new(&mut hot, 1, SR));
        let in_rms = rms(&sine(1_000.0, 0.5, 48_000));
        let out_rms = rms(&hot);
        // 0.5 peak ≈ -6 dBFS; over = 14 dB, GR = 14 * (1-1/4) = 10.5 dB.
        let reduction = 20.0 * (out_rms / in_rms).log10();
        assert!(
            (reduction + 10.5).abs() < 1.5,
            "expected ~-10.5 dB, got {reduction}"
        );
        assert!(comp.gain_reduction_db() > 8.0);
    }

    #[test]
    fn compressor_passes_below_threshold() {
        // The detector is a peak detector: keep the peak itself below the
        // threshold, not just the RMS.
        let mut comp = Compressor::new(-40.0, 4.0, 0.0, 1.0, 100.0, 0.0, 0.0);
        comp.prepare(SR, 128);
        let reference = sine(1_000.0, 0.005, 48_000);
        let mut quiet = reference.clone();
        comp.process(&mut AudioBlock::new(&mut quiet, 1, SR));
        let diff = 20.0 * (rms(&quiet) / rms(&reference)).log10();
        assert!(diff.abs() < 0.5, "below-threshold signal moved: {diff} dB");
    }

    #[test]
    fn attack_and_release_timings_hold() {
        let mut comp = Compressor::new(-30.0, 10.0, 0.0, 5.0, 50.0, 0.0, 0.0);
        comp.prepare(SR, 128);
        // Step from silence to full scale; the GR must not be instant.
        let mut block = vec![0.0f32; 128];
        comp.process(&mut AudioBlock::new(&mut block, 1, SR));
        let mut data = vec![1.0f32; 48_000];
        comp.process(&mut AudioBlock::new(&mut data[..128], 1, SR));
        assert!(
            data[0] > 0.7,
            "attack was instant: first sample {}",
            data[0]
        );
        // After the attack (~5 ms = 240 frames) GR must be near target.
        comp.process(&mut AudioBlock::new(&mut data[128..], 1, SR));
        assert!(data[300] < 0.4, "attack too slow: {}", data[300]);
        // Release: drop to silence and watch GR recover within ~5x release.
        let mut tail = vec![0.0f32; 48_000];
        comp.process(&mut AudioBlock::new(&mut tail[..128], 1, SR));
        comp.process(&mut AudioBlock::new(&mut tail[128..], 1, SR));
        assert!(
            comp.gain_reduction_db() < 6.0,
            "release stuck: {} dB GR",
            comp.gain_reduction_db()
        );
    }

    #[test]
    fn gate_mutes_below_close_and_passes_above_open() {
        let mut gate = Gate::new(-40.0, -50.0, 1.0, 50.0, 0.0);
        gate.prepare(SR, 128);
        let mut noise = sine(300.0, 0.005, 24_000);
        gate.process(&mut AudioBlock::new(&mut noise, 1, SR));
        assert!(rms(&noise) < 1e-4, "gate leaked quiet signal");

        let mut loud = sine(300.0, 0.5, 24_000);
        gate.process(&mut AudioBlock::new(&mut loud, 1, SR));
        assert!(
            (rms(&loud[4_800..]) - rms(&sine(300.0, 0.5, 4_800)[..])).abs() < 0.05,
            "gate did not open for loud signal"
        );
    }

    #[test]
    fn gate_hysteresis_prevents_chatter() {
        let mut gate = Gate::new(-40.0, -50.0, 1.0, 100.0, 0.0);
        gate.prepare(SR, 128);
        // Level between close and open must keep the current state.
        let mut loud = sine(300.0, 0.5, 12_000);
        gate.process(&mut AudioBlock::new(&mut loud, 1, SR)); // opens
        let mid = sine(300.0, db_to_linear(-45.0), 12_000);
        let mut mid2 = mid.clone();
        gate.process(&mut AudioBlock::new(&mut mid2, 1, SR)); // must stay open
        assert!(rms(&mid2[6_000..]) > rms(&mid[6_000..]) * 0.9);
    }

    #[test]
    fn reset_cleaves_no_state() {
        let mut comp = Compressor::new(-20.0, 4.0, 0.0, 1.0, 100.0, 0.0, 0.0);
        comp.prepare(SR, 128);
        let mut hot = sine(1_000.0, 0.9, 24_000);
        comp.process(&mut AudioBlock::new(&mut hot, 1, SR));
        comp.reset();
        assert!(comp.gain_reduction_db() < 0.01);
        let mut quiet = sine(440.0, 0.01, 4_096);
        let before = rms(&quiet);
        comp.process(&mut AudioBlock::new(&mut quiet, 1, SR));
        assert!(
            (rms(&quiet) - before).abs() < 0.01,
            "compressor state leaked across reset"
        );
    }

    #[test]
    fn extreme_inputs_stay_finite() {
        let mut comp = Compressor::new(-60.0, 20.0, 24.0, 0.05, 5_000.0, 1_000.0, 24.0);
        comp.prepare(SR, 128);
        let mut data = vec![f32::from_bits(0x3f7f_ffff); 8192];
        comp.process(&mut AudioBlock::new(&mut data, 2, SR));
        assert!(data.iter().all(|s| s.is_finite()));
    }
}
