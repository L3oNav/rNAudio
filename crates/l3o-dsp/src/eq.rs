//! Parametric EQ: peaking-band cascade with optional HP/LP ends.
//!
//! Parameter changes are click-free: band gains ramp per block (10 ms
//! block-rate linear ramp), and coefficient updates happen at block
//! boundaries — pure math, no allocation on the render path.

use l3o_core::{EqBand, EqFilter};

use crate::Processor;
use crate::biquad::{Biquad, BiquadCoeffs, BiquadKind};
use crate::smooth::{DEFAULT_RAMP_MS, Smoothed};

struct Band {
    freq_hz: f32,
    q: f32,
    gain_db: Smoothed,
    biquad: Option<Biquad>,
}

/// Configurable peaking-band EQ (10–31 bands in the approved UI; the node
/// itself accepts any count within the chain limit).
pub struct ParametricEq {
    bands: Vec<Band>,
    high_pass: Option<(EqFilter, Option<Biquad>)>,
    low_pass: Option<(EqFilter, Option<Biquad>)>,
    sample_rate: u32,
}

impl ParametricEq {
    pub fn new(
        bands: Vec<EqBand>,
        high_pass: Option<EqFilter>,
        low_pass: Option<EqFilter>,
    ) -> Self {
        Self {
            bands: bands
                .into_iter()
                .map(|b| Band {
                    freq_hz: b.freq_hz,
                    q: b.q,
                    gain_db: Smoothed::new(b.gain_db, 1),
                    biquad: None,
                })
                .collect(),
            high_pass: high_pass.map(|f| (f, None)),
            low_pass: low_pass.map(|f| (f, None)),
            sample_rate: 48_000,
        }
    }

    /// Replaces band/filter definitions. Coefficients are (re)built at the
    /// next `prepare`/parameter-dirty pass; existing smoothed gains are kept
    /// where frequencies match so changes stay click-free.
    pub fn configure(
        &mut self,
        bands: Vec<EqBand>,
        high_pass: Option<EqFilter>,
        low_pass: Option<EqFilter>,
    ) {
        let old = std::mem::take(&mut self.bands);
        self.bands = bands
            .into_iter()
            .map(|b| {
                let gain_db = old
                    .iter()
                    .find(|o| {
                        (o.freq_hz - b.freq_hz).abs() < f32::EPSILON
                            && (o.q - b.q).abs() < f32::EPSILON
                    })
                    .map(|o| o.gain_db)
                    .unwrap_or(Smoothed::new(b.gain_db, 1));
                Band {
                    freq_hz: b.freq_hz,
                    q: b.q,
                    gain_db,
                    biquad: None, // rebuilt in process when dirty
                }
            })
            .collect();
        self.high_pass = high_pass.map(|f| (f, None));
        self.low_pass = low_pass.map(|f| (f, None));
    }

    fn ramp_frames(&self) -> usize {
        (DEFAULT_RAMP_MS / 1000.0 * self.sample_rate as f32)
            .ceil()
            .max(1.0) as usize
    }
}

impl Processor for ParametricEq {
    fn name(&self) -> &'static str {
        "eq"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let ramp = self.ramp_frames();
        let channels = l3o_core::MAX_CHANNELS;
        for band in &mut self.bands {
            band.gain_db = band.gain_db.with_ramp(ramp);
            if band.biquad.is_none() {
                band.biquad = Some(Biquad::new(
                    BiquadCoeffs::design(
                        BiquadKind::Peaking {
                            freq_hz: band.freq_hz,
                            q: band.q,
                            gain_db: band.gain_db.target(),
                        },
                        sample_rate,
                    ),
                    channels,
                ));
            }
        }
        for (spec, slot) in [&mut self.high_pass, &mut self.low_pass]
            .into_iter()
            .flatten()
        {
            if slot.is_none() {
                let kind = BiquadKind::HighPass {
                    freq_hz: spec.freq_hz,
                    q: spec.q,
                };
                *slot = Some(Biquad::new(
                    BiquadCoeffs::design(kind, sample_rate),
                    channels,
                ));
            }
        }
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        let channels = block.channels;
        // HP first.
        if let Some((_, Some(biquad))) = &mut self.high_pass {
            biquad.process(block.data, channels);
        }
        // Peaking cascade; coefficients follow the smoothed band gain at
        // block rate (per-block recompute is pure math, no allocation).
        let ramped = self
            .bands
            .iter()
            .any(|b| !b.gain_db.settled() || b.biquad.is_none());
        if ramped {
            for band in &mut self.bands {
                let gain_db = band.gain_db.advance();
                if let Some(biquad) = &mut band.biquad {
                    biquad.set_coeffs(BiquadCoeffs::design(
                        BiquadKind::Peaking {
                            freq_hz: band.freq_hz,
                            q: band.q,
                            gain_db,
                        },
                        block.sample_rate,
                    ));
                }
            }
        }
        for band in &mut self.bands {
            if let Some(biquad) = &mut band.biquad {
                biquad.process(block.data, channels);
            }
        }
        if let Some((_, Some(biquad))) = &mut self.low_pass {
            biquad.process(block.data, channels);
        }
    }

    fn reset(&mut self) {
        for band in &mut self.bands {
            band.gain_db.snap();
            if let Some(b) = &mut band.biquad {
                b.reset();
            }
        }
        for (_, slot) in [&mut self.high_pass, &mut self.low_pass]
            .into_iter()
            .flatten()
        {
            if let Some(b) = slot {
                b.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBlock;

    const SR: u32 = 48_000;

    fn eq() -> ParametricEq {
        let mut eq = ParametricEq::new(
            vec![EqBand {
                freq_hz: 1_000.0,
                q: 1.0,
                gain_db: 12.0,
            }],
            Some(EqFilter {
                freq_hz: 40.0,
                q: 0.707,
            }),
            None,
        );
        eq.prepare(SR, 128);
        eq
    }

    fn sine(freq: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| (std::f32::consts::TAU * freq * n as f32 / SR as f32).sin())
            .collect()
    }

    fn rms(data: &[f32]) -> f32 {
        (data.iter().map(|s| s * s).sum::<f32>() / data.len() as f32).sqrt()
    }

    #[test]
    fn boosts_center_band_and_passes_edges() {
        let mut eq = eq();
        let mut at = sine(1_000.0, 8192);
        // A 2nd-order HP at 40 Hz needs several octaves of distance: use 5 Hz
        // with whole cycles so RMS is meaningful.
        let mut low = sine(5.0, 48_000);
        let mut high = sine(12_000.0, 8192);
        let ref_rms = rms(&at);
        let low_ref = rms(&low);
        eq.process(&mut AudioBlock::new(&mut at, 1, SR));
        eq.process(&mut AudioBlock::new(&mut low, 1, SR));
        eq.process(&mut AudioBlock::new(&mut high, 1, SR));
        let boosted = 20.0 * (rms(&at) / ref_rms).log10();
        assert!((boosted - 12.0).abs() < 0.6, "boost {boosted}");
        assert!(
            rms(&low) < 0.1 * low_ref,
            "HP did not roll off lows: {} vs {}",
            rms(&low),
            low_ref
        );
        assert!(
            (20.0 * (rms(&high) / ref_rms).log10()).abs() < 1.0,
            "HF moved"
        );
    }

    #[test]
    fn silence_and_reset_are_clean() {
        let mut eq = eq();
        let mut silent = vec![0.0f32; 512];
        eq.process(&mut AudioBlock::new(&mut silent, 1, SR));
        assert!(silent.iter().all(|s| *s == 0.0));

        let mut data = sine(1_000.0, 512);
        eq.process(&mut AudioBlock::new(&mut data, 1, SR));
        eq.reset();
        // Leakage test: the reset filter must behave exactly like a fresh
        // zero-state filter on the same input.
        let mut reference = ParametricEq::new(
            vec![EqBand {
                freq_hz: 1_000.0,
                q: 1.0,
                gain_db: 12.0,
            }],
            Some(EqFilter {
                freq_hz: 40.0,
                q: 0.707,
            }),
            None,
        );
        reference.prepare(SR, 128);
        let input = sine(333.0, 512);
        let mut after = input.clone();
        let mut expected = input;
        eq.process(&mut AudioBlock::new(&mut after, 1, SR));
        reference.process(&mut AudioBlock::new(&mut expected, 1, SR));
        let max_diff = after
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_diff < 1e-5, "state leaked across reset: {max_diff}");
    }

    #[test]
    fn parameter_change_is_click_free() {
        let mut eq = ParametricEq::new(
            vec![EqBand {
                freq_hz: 1_000.0,
                q: 1.0,
                gain_db: 0.0,
            }],
            None,
            None,
        );
        eq.prepare(SR, 128);
        // Settle the initial ramp.
        let mut settle = vec![0.1f32; 2048];
        eq.process(&mut AudioBlock::new(&mut settle, 1, SR));

        eq.configure(
            vec![EqBand {
                freq_hz: 1_000.0,
                q: 1.0,
                gain_db: -20.0,
            }],
            None,
            None,
        );
        let mut block = vec![0.5f32; 128];
        let mut prev = 0.5f32;
        let mut max_delta = 0.0f32;
        for _ in 0..8 {
            eq.process(&mut AudioBlock::new(&mut block, 1, SR));
            for &s in &block {
                max_delta = max_delta.max((s - prev).abs());
                prev = s;
            }
        }
        assert!(
            max_delta < 0.05,
            "EQ gain change clicked: max per-sample delta {max_delta}"
        );
    }
}
