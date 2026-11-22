//! Stereo tools: constant-power pan, balance, and mid/side width.

use crate::Processor;
use crate::smooth::{DEFAULT_RAMP_MS, Smoothed};

/// Constant-power pan, `-1.0` hard left ..= `1.0` hard right. Ramps at 10 ms.
pub struct Pan {
    pan: Smoothed,
    sample_rate: u32,
}

impl Pan {
    pub fn new(pan: f32) -> Self {
        Self {
            pan: Smoothed::new(pan.clamp(-1.0, 1.0), 1),
            sample_rate: 48_000,
        }
    }

    pub fn set_pan(&mut self, pan: f32) {
        self.pan.set_target(pan.clamp(-1.0, 1.0));
    }

    fn ramp(&mut self) -> usize {
        (DEFAULT_RAMP_MS / 1000.0 * self.sample_rate as f32)
            .ceil()
            .max(1.0) as usize
    }
}

impl Processor for Pan {
    fn name(&self) -> &'static str {
        "pan"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let r = self.ramp();
        self.pan = self.pan.with_ramp(r);
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        if block.channels < 2 {
            return;
        }
        let quarter = std::f32::consts::FRAC_PI_2;
        for frame in block.data.chunks_mut(2) {
            let pan = self.pan.advance().clamp(-1.0, 1.0);
            let angle = (pan + 1.0) * 0.5 * quarter;
            let (l, r) = (angle.cos(), angle.sin());
            frame[0] *= l;
            frame[1] *= r;
        }
    }

    fn reset(&mut self) {
        self.pan.snap();
    }
}

/// Left/right balance, `-1.0` ..= `1.0`. Constant-intensity-ish: pure gains.
pub struct Balance {
    balance: Smoothed,
    sample_rate: u32,
}

impl Balance {
    pub fn new(balance: f32) -> Self {
        Self {
            balance: Smoothed::new(balance.clamp(-1.0, 1.0), 1),
            sample_rate: 48_000,
        }
    }

    pub fn set_balance(&mut self, balance: f32) {
        self.balance.set_target(balance.clamp(-1.0, 1.0));
    }

    fn ramp(&mut self) -> usize {
        (DEFAULT_RAMP_MS / 1000.0 * self.sample_rate as f32)
            .ceil()
            .max(1.0) as usize
    }
}

impl Processor for Balance {
    fn name(&self) -> &'static str {
        "balance"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let r = self.ramp();
        self.balance = self.balance.with_ramp(r);
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        if block.channels < 2 {
            return;
        }
        for frame in block.data.chunks_mut(2) {
            let b = self.balance.advance();
            let (gl, gr) = if b < 0.0 {
                (1.0, 1.0 + b)
            } else {
                (1.0 - b, 1.0)
            };
            frame[0] *= gl;
            frame[1] *= gr;
        }
    }

    fn reset(&mut self) {
        self.balance.snap();
    }
}

/// Mid/side width multiplier, `0.0` mono ..= `2.0`.
pub struct Width {
    width: Smoothed,
    sample_rate: u32,
}

impl Width {
    pub fn new(width: f32) -> Self {
        Self {
            width: Smoothed::new(width.clamp(0.0, 2.0), 1),
            sample_rate: 48_000,
        }
    }

    pub fn set_width(&mut self, width: f32) {
        self.width.set_target(width.clamp(0.0, 2.0));
    }

    fn ramp(&mut self) -> usize {
        (DEFAULT_RAMP_MS / 1000.0 * self.sample_rate as f32)
            .ceil()
            .max(1.0) as usize
    }
}

impl Processor for Width {
    fn name(&self) -> &'static str {
        "width"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let r = self.ramp();
        self.width = self.width.with_ramp(r);
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        if block.channels < 2 {
            return;
        }
        for frame in block.data.chunks_mut(2) {
            let w = self.width.advance();
            let mid = (frame[0] + frame[1]) * 0.5;
            let side = (frame[0] - frame[1]) * 0.5 * w;
            frame[0] = mid + side;
            frame[1] = mid - side;
        }
    }

    fn reset(&mut self) {
        self.width.snap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBlock;

    const SR: u32 = 48_000;

    fn stereo_dc(l: f32, r: f32, frames: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            v.push(l);
            v.push(r);
        }
        v
    }

    fn settle(node: &mut dyn Processor, frames: usize) {
        let mut block = stereo_dc(1.0, 1.0, frames);
        node.process(&mut AudioBlock::new(&mut block, 2, SR));
    }

    #[test]
    fn hard_pan_moves_energy_to_one_side() {
        let mut pan = Pan::new(0.0);
        pan.prepare(SR, 128);
        settle(&mut pan, 2048); // ramp to center
        pan.set_pan(1.0);
        let mut block = stereo_dc(1.0, 1.0, 4096);
        pan.process(&mut AudioBlock::new(&mut block, 2, SR));
        let tail = &block[2048..];
        let left = tail.iter().step_by(2).sum::<f32>() / (tail.len() / 2) as f32;
        let right = tail.iter().skip(1).step_by(2).sum::<f32>() / (tail.len() / 2) as f32;
        assert!(left < 1e-3, "hard right still has left: {left}");
        assert!(right > 0.99, "hard right lost the signal: {right}");
    }

    #[test]
    fn pan_is_constant_power() {
        let mut pan = Pan::new(0.0);
        pan.prepare(SR, 128);
        let mut block = stereo_dc(1.0, 1.0, 4096);
        pan.process(&mut AudioBlock::new(&mut block, 2, SR));
        let l = block[0];
        let r = block[1];
        assert!((l - r).abs() < 1e-6, "center pan must be equal");
        assert!((l * l + r * r - 1.0).abs() < 0.02, "power drift: {l} {r}");
    }

    #[test]
    fn width_zero_collapses_to_mono() {
        let mut width = Width::new(1.0);
        width.prepare(SR, 128);
        settle(&mut width, 2048);
        width.set_width(0.0);
        let mut block = stereo_dc(1.0, -1.0, 4096);
        width.process(&mut AudioBlock::new(&mut block, 2, SR));
        assert!(
            block[2048..].iter().all(|s| s.abs() < 1e-6),
            "width 0 on L/R anti-phase must be silent after the ramp"
        );
    }

    #[test]
    fn width_two_doubles_the_side() {
        let mut width = Width::new(2.0);
        width.prepare(SR, 128);
        settle(&mut width, 2048);
        // width 2 doubles the side: anti-phase L=1/R=-1 grows to ±2.
        let mut block = stereo_dc(1.0, -1.0, 4096);
        width.process(&mut AudioBlock::new(&mut block, 2, SR));
        assert!((block[0] - 2.0).abs() < 1e-3 && (block[1] + 2.0).abs() < 1e-3);
    }

    #[test]
    fn balance_scales_one_side() {
        let mut balance = Balance::new(-0.5);
        balance.prepare(SR, 128);
        settle(&mut balance, 2048);
        let mut block = stereo_dc(1.0, 1.0, 4096);
        balance.process(&mut AudioBlock::new(&mut block, 2, SR));
        assert!((block[0] - 1.0).abs() < 1e-3, "left must be untouched");
        assert!((block[1] - 0.5).abs() < 1e-3, "right must be at 0.5");
    }

    #[test]
    fn parameter_changes_are_click_free() {
        let mut pan = Pan::new(0.0);
        pan.prepare(SR, 128);
        settle(&mut pan, 2048);
        pan.set_pan(-1.0);
        // Per-channel slope check: each channel must ramp smoothly across
        // block boundaries (interleaved L/R comparisons would flag the
        // channel difference itself as a click).
        let mut prev = [0.0f32; 2];
        let mut first = true;
        let mut max_delta = 0.0f32;
        for _ in 0..8 {
            let mut block = stereo_dc(1.0, 1.0, 128);
            pan.process(&mut AudioBlock::new(&mut block, 2, SR));
            for frame in block.chunks(2) {
                if !first {
                    max_delta = max_delta.max((frame[0] - prev[0]).abs());
                    max_delta = max_delta.max((frame[1] - prev[1]).abs());
                }
                prev = [frame[0], frame[1]];
                first = false;
            }
        }
        assert!(max_delta < 0.05, "pan change clicked: {max_delta}");
    }
}
