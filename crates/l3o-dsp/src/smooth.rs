//! A scalar parameter that ramps linearly toward its target, shared by the
//! gain node, stereo tools, and dynamics makeup/smoothing. Extracted from
//! `Gain`'s ramp so every control moves identically and click-free.

/// Default ramp duration for audible parameter changes, in ms. Inside the
/// engine-required 5–20 ms window.
pub const DEFAULT_RAMP_MS: f32 = 10.0;

/// Linear-ramp smoothed value: a move takes exactly `ramp_frames` frames
/// from wherever the value was when the target was set, at constant speed,
/// never overshooting. This is the click-free ramp contract the Phase 1
/// engine tests prove (5–20 ms window).
#[derive(Debug, Clone, Copy)]
pub struct Smoothed {
    current: f32,
    target: f32,
    step: f32,
    step_mag: f32,
}

impl Smoothed {
    pub fn new(value: f32, ramp_frames: usize) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            step_mag: 0.0,
        }
        .with_ramp(ramp_frames)
    }

    /// Frames any move takes from the moment `set_target` is called.
    pub fn with_ramp(mut self, ramp_frames: usize) -> Self {
        self.step_mag = 1.0 / (ramp_frames.max(1) as f32);
        self.step = 0.0;
        self
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
        self.step = (target - self.current) * self.step_mag;
    }

    /// Advances one frame and returns the current value. The terminal move
    /// is exactly the remaining distance, so the jump never exceeds `step`.
    pub fn advance(&mut self) -> f32 {
        let diff = self.target - self.current;
        self.current += diff.clamp(-self.step.abs(), self.step.abs());
        self.current
    }

    /// Current value without advancing.
    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// True once every frame returns `target()`.
    pub fn settled(&self) -> bool {
        self.current == self.target
    }

    /// Jumps straight to the target (reset/preset semantics).
    pub fn snap(&mut self) {
        self.current = self.target;
        self.step = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_linearly_and_lands_exactly() {
        let mut s = Smoothed::new(0.0, 100).with_ramp(100);
        s.set_target(1.0);
        let mut max_delta = 0.0f32;
        let mut prev = s.current();
        let mut landed_at = None;
        for i in 0..200 {
            let v = s.advance();
            max_delta = max_delta.max((v - prev).abs());
            prev = v;
            if v == 1.0 && landed_at.is_none() {
                landed_at = Some(i + 1);
            }
        }
        // f32 step accumulation lands within one frame of the nominal ramp.
        let landed_at = landed_at.unwrap();
        assert!((100..=102).contains(&landed_at), "landed at {landed_at}");
        assert!(max_delta <= 1.0 / 100.0 + 1e-7);
        assert!(s.settled());
    }

    #[test]
    fn snap_jumps_immediately() {
        let mut s = Smoothed::new(0.0, 480);
        s.set_target(0.5);
        s.snap();
        assert_eq!(s.current(), 0.5);
    }

    #[test]
    fn down_moves_negative() {
        let mut s = Smoothed::new(1.0, 10);
        s.set_target(0.0);
        for _ in 0..10 {
            s.advance();
        }
        assert_eq!(s.current(), 0.0);
    }
}
