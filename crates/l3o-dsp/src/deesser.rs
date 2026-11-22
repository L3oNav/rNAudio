//! De-esser: a high-passed band of the signal is envelope-followed and
//! compressed downward, and only that band's excess is removed. Sibilance
//! attenuates; the body of the signal passes.

use l3o_core::{db_to_linear, linear_to_db};

use crate::Processor;
use crate::biquad::{Biquad, BiquadCoeffs, BiquadKind};
use crate::dynamics::gain_reduction_for;

/// Split-band downward compressor for sibilance control. The crossover is a
/// Linkwitz–Riley 4th-order pair: two cascaded Butterworth filters each way,
/// so `low + high` reconstructs the input exactly and GR on the high band
/// never colors the lows.
pub struct DeEsser {
    freq_hz: f32,
    threshold: f32,
    ratio: f32,
    release_ms: f32,
    low_filters: Option<[Biquad; 2]>,
    high_filters: Option<[Biquad; 2]>,
    /// Full-signal and high-band scratches, allocated in prepare.
    low: Vec<f32>,
    band: Vec<f32>,
    env: f32,
    release_coeff: f32,
    gr: f32,
    sample_rate: u32,
}

impl DeEsser {
    pub fn new(freq_hz: f32, threshold_db: f32, ratio: f32, release_ms: f32) -> Self {
        Self {
            freq_hz,
            threshold: db_to_linear(threshold_db),
            ratio,
            release_ms,
            low_filters: None,
            high_filters: None,
            low: Vec::new(),
            band: Vec::new(),
            env: 0.0,
            release_coeff: 0.0,
            gr: 1.0,
            sample_rate: 48_000,
        }
    }
}

impl DeEsser {
    /// Debug accessor for tests/examples.
    pub fn debug_state(&self) -> (f32, f32, f32) {
        (self.env, self.gr, self.threshold)
    }

    /// Serves one chunk no larger than the prepared scratch buffer.
    fn process_chunk(&mut self, data: &mut [f32], channels: usize) {
        let (Some(low_filters), Some(high_filters)) =
            (&mut self.low_filters, &mut self.high_filters)
        else {
            return;
        };
        let frames = data.len() / channels;
        let len = frames * channels;

        // Low path: two cascaded LP biquads.
        self.low[..len].copy_from_slice(data);
        for f in low_filters.iter_mut() {
            f.process(&mut self.low[..len], channels);
        }
        // High path: input minus LR-matched HP pair.
        self.band[..len].copy_from_slice(data);
        for f in high_filters.iter_mut() {
            f.process(&mut self.band[..len], channels);
        }

        let threshold = self.threshold;
        let ratio = self.ratio;
        for ((out_frame, band_frame), low_frame) in data
            .chunks_mut(channels)
            .zip(self.band.chunks(channels))
            .zip(self.low.chunks(channels))
        {
            let peak = band_frame.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
            // Fast attack envelope on the band.
            self.env = if peak > self.env {
                0.5 * (self.env - peak) + peak // ~2-sample attack
            } else {
                self.env * self.release_coeff
            };
            let target = if self.env > threshold {
                let over = linear_to_db(self.env) - linear_to_db(threshold);
                let gr_db = over * (1.0 - 1.0 / ratio);
                gain_reduction_for(
                    self.env,
                    db_to_linear(linear_to_db(threshold) + over - gr_db),
                )
            } else {
                1.0
            };
            if target < self.gr {
                self.gr = target;
            } else {
                // Exponential return toward unity, never past it.
                self.gr = 1.0 - (1.0 - self.gr) * self.release_coeff;
            }
            let gr = self.gr;
            for ((sample, band_sample), low_sample) in out_frame
                .iter_mut()
                .zip(band_frame.iter())
                .zip(low_frame.iter())
            {
                *sample = *low_sample + *band_sample * gr;
            }
        }
    }
}

impl Processor for DeEsser {
    fn name(&self) -> &'static str {
        "deesser"
    }

    fn prepare(&mut self, sample_rate: u32, max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let lr = |kind: BiquadKind| {
            [
                Biquad::new(
                    BiquadCoeffs::design(kind, sample_rate),
                    l3o_core::MAX_CHANNELS,
                ),
                Biquad::new(
                    BiquadCoeffs::design(kind, sample_rate),
                    l3o_core::MAX_CHANNELS,
                ),
            ]
        };
        self.low_filters = Some(lr(BiquadKind::LowPass {
            freq_hz: self.freq_hz,
            q: 0.707,
        }));
        self.high_filters = Some(lr(BiquadKind::HighPass {
            freq_hz: self.freq_hz,
            q: 0.707,
        }));
        self.low = vec![0.0; max_block_frames * l3o_core::MAX_CHANNELS];
        self.band = vec![0.0; max_block_frames * l3o_core::MAX_CHANNELS];
        let rel = (self.release_ms.max(1.0) / 1000.0 * sample_rate as f32).max(1.0);
        self.release_coeff = (-1.0 / rel).exp();
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        // Chunk the block to the prepared scratch size so arbitrarily large
        // buffers (test vectors) cannot overrun it.
        for chunk in block.data.chunks_mut(self.band.len()) {
            self.process_chunk(chunk, block.channels);
        }
    }

    fn reset(&mut self) {
        for f in self
            .low_filters
            .iter_mut()
            .chain(self.high_filters.iter_mut())
            .flatten()
        {
            f.reset();
        }
        self.env = 0.0;
        self.gr = 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBlock;

    const SR: u32 = 48_000;

    /// Sine burst entirely in the sibilance band (8 kHz).
    fn sibilance(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| 0.4 * (std::f32::consts::TAU * 8_000.0 * n as f32 / SR as f32).sin())
            .collect()
    }

    /// Low sine (500 Hz), untouched by the de-esser band.
    fn body(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| 0.4 * (std::f32::consts::TAU * 500.0 * n as f32 / SR as f32).sin())
            .collect()
    }

    fn rms(data: &[f32]) -> f32 {
        (data.iter().map(|s| s * s).sum::<f32>() / data.len() as f32).sqrt()
    }

    #[test]
    fn sibilance_is_attenuated_body_is_not() {
        let mut de = DeEsser::new(5_000.0, -20.0, 4.0, 60.0);
        de.prepare(SR, 128);
        let mut hiss = sibilance(48_000);
        let ref_hiss = rms(&sibilance(48_000));
        for chunk in hiss.chunks_mut(128) {
            de.process(&mut AudioBlock::new(chunk, 1, SR));
        }
        let reduced = 20.0 * (rms(&hiss[24_000..]) / ref_hiss).log10();
        assert!(reduced < -3.0, "sibilance only reduced {reduced} dB");

        let mut low = body(48_000);
        let ref_low = rms(&body(48_000));
        de.reset();
        for chunk in low.chunks_mut(128) {
            de.process(&mut AudioBlock::new(chunk, 1, SR));
        }
        let moved = 20.0 * (rms(&low[24_000..]) / ref_low).log10();
        assert!(moved.abs() < 1.0, "body moved {moved} dB");
    }
}
