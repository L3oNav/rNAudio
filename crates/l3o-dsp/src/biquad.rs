//! Second-order (biquad) IIR filter with per-channel state.
//!
//! Coefficient design follows the standard RBJ audio-EQ-cookbook formulas.
//! All states are allocated in [`prepare`](crate::Processor::prepare); the
//! render path is pure math.

/// The five direct-form-I coefficients: `y = b0*x + b1*x1 + b2*x2 - a1*y1 - a2*y2`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

/// Biquad topology.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BiquadKind {
    Peaking { freq_hz: f32, q: f32, gain_db: f32 },
    HighPass { freq_hz: f32, q: f32 },
    LowPass { freq_hz: f32, q: f32 },
}

impl BiquadCoeffs {
    /// Designs coefficients for `kind` at `sample_rate`, normalized so the
    /// denominator's `a0` is 1 (the cookbook's raw `a0` is `1 + alpha`, so
    /// every coefficient must be divided by it).
    pub fn design(kind: BiquadKind, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let (freq_hz, q, gain_db) = match kind {
            BiquadKind::Peaking {
                freq_hz,
                q,
                gain_db,
            } => (freq_hz, q, gain_db),
            BiquadKind::HighPass { freq_hz, q } => (freq_hz, q, 0.0),
            BiquadKind::LowPass { freq_hz, q } => (freq_hz, q, 0.0),
        };
        let shelf_a = 10f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq_hz / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::Peaking { .. } => (
                1.0 + alpha * shelf_a,
                -2.0 * cos_w0,
                1.0 - alpha * shelf_a,
                1.0 + alpha / shelf_a,
                -2.0 * cos_w0,
                1.0 - alpha / shelf_a,
            ),
            BiquadKind::HighPass { .. } => (
                (1.0 + cos_w0) / 2.0,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadKind::LowPass { .. } => (
                (1.0 - cos_w0) / 2.0,
                1.0 - cos_w0,
                (1.0 - cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }
}

/// One biquad per channel; states allocated in `resize`.
#[derive(Debug, Clone)]
pub struct Biquad {
    coeffs: BiquadCoeffs,
    // Per channel: x1, x2, y1, y2.
    states: Vec<[f32; 4]>,
}

impl Biquad {
    pub fn new(coeffs: BiquadCoeffs, channels: usize) -> Self {
        Self {
            coeffs,
            states: vec![[0.0; 4]; channels],
        }
    }

    pub fn set_coeffs(&mut self, coeffs: BiquadCoeffs) {
        self.coeffs = coeffs;
    }

    pub fn reset(&mut self) {
        for state in &mut self.states {
            state.fill(0.0);
        }
    }

    /// Processes one interleaved buffer in place.
    pub fn process(&mut self, data: &mut [f32], channels: usize) {
        let Self { coeffs, states } = self;
        for frame in data.chunks_mut(channels) {
            for (ch, sample) in frame.iter_mut().enumerate() {
                let s = &mut states[ch];
                let x0 = *sample;
                let y0 = coeffs.b0 * x0 + coeffs.b1 * s[0] + coeffs.b2 * s[1]
                    - coeffs.a1 * s[2]
                    - coeffs.a2 * s[3];
                s[1] = s[0];
                s[0] = x0;
                s[3] = s[2];
                s[2] = y0;
                *sample = y0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn impulse_response(coeffs: BiquadCoeffs, frames: usize) -> Vec<f32> {
        let mut b = Biquad::new(coeffs, 1);
        let mut data = vec![0.0f32; frames];
        data[0] = 1.0;
        b.process(&mut data, 1);
        data
    }

    #[test]
    fn lowpass_attenuates_above_cutoff() {
        let sr = 48_000u32;
        let coeffs = BiquadCoeffs::design(
            BiquadKind::LowPass {
                freq_hz: 1_000.0,
                q: 0.707,
            },
            sr,
        );
        let h = impulse_response(coeffs, 4096);
        // Sine at 10 kHz (10x cutoff) must be strongly attenuated; 100 Hz passes.
        let energy = |freq: f32| {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (n, &x) in h.iter().enumerate() {
                let w = std::f32::consts::TAU * freq * n as f32 / sr as f32;
                re += x * w.cos();
                im += x * w.sin();
            }
            (re * re + im * im).sqrt()
        };
        let pass = energy(100.0);
        let stop = energy(10_000.0);
        assert!(pass > 0.9, "passband lost: {pass}");
        assert!(stop < 0.1 * pass, "stopband leaks: {stop} vs {pass}");
    }

    #[test]
    fn peaking_boosts_at_center() {
        let sr = 48_000u32;
        let coeffs = BiquadCoeffs::design(
            BiquadKind::Peaking {
                freq_hz: 1_000.0,
                q: 1.0,
                gain_db: 12.0,
            },
            sr,
        );
        let h = impulse_response(coeffs, 8192);
        let gain_at = |freq: f32| {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (n, &x) in h.iter().enumerate() {
                let w = std::f32::consts::TAU * freq * n as f32 / sr as f32;
                re += x * w.cos();
                im += x * w.sin();
            }
            20.0 * (re * re + im * im).sqrt().log10()
        };
        let center = gain_at(1_000.0);
        let far = gain_at(10_000.0);
        assert!((center - 12.0).abs() < 0.5, "center boost {center}");
        assert!(far.abs() < 0.5, "far band moved: {far}");
    }

    #[test]
    fn extreme_parameters_stay_finite() {
        for q in [0.1, 20.0] {
            for f in [10.0, 22_050.0] {
                let coeffs = BiquadCoeffs::design(
                    BiquadKind::Peaking {
                        freq_hz: f,
                        q,
                        gain_db: 24.0,
                    },
                    48_000,
                );
                let mut b = Biquad::new(coeffs, 2);
                let mut data = vec![1.0f32; 2048];
                b.process(&mut data, 2);
                assert!(
                    data.iter().all(|s| s.is_finite()),
                    "non-finite output at f={f} q={q}"
                );
            }
        }
    }
}
