//! Lookahead limiter: a fixed pre-delay lets the gain computer see the
//! signal before it passes the ceiling. Latency is exactly the lookahead,
//! reported via [`Processor::latency_frames`].

use l3o_core::db_to_linear;

use crate::Processor;
use crate::dynamics::gain_reduction_for;

/// Fixed-size delay ring for the lookahead path, allocated in `prepare`.
struct DelayLine {
    buf: Vec<f32>, // interleaved at MAX_CHANNELS stride
    read: usize,
    write: usize,
    frames: usize,
}

impl DelayLine {
    fn new(frames: usize) -> Self {
        Self {
            buf: vec![0.0; frames * l3o_core::MAX_CHANNELS],
            read: 0,
            write: 0,
            frames,
        }
    }

    /// Pushes one frame (`channels` samples) and returns the oldest frame,
    /// which falls out. The snapshot is taken before the write, so the line
    /// delays by exactly `frames` pushes even when read and write coincide.
    /// Frames are stored at MAX_CHANNELS stride so the line serves mono or
    /// stereo blocks without reallocation.
    fn push(&mut self, frame: &[f32]) -> [f32; l3o_core::MAX_CHANNELS] {
        let out = self.read * l3o_core::MAX_CHANNELS;
        let oldest = [self.buf[out], self.buf[out + 1]];
        self.read = (self.read + 1) % self.frames;
        let start = self.write * l3o_core::MAX_CHANNELS;
        self.buf[start..start + frame.len()].copy_from_slice(frame);
        self.write = (self.write + 1) % self.frames;
        oldest
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.read = 0;
        self.write = 0;
    }
}

/// Lookahead limiter. Reports its lookahead as latency so chains can sum it.
///
/// The gain-reduction signal gets its own lookahead (a hold of
/// `lookahead_frames`): the GR computed when a peak enters the delay line is
/// still fully applied when that peak exits, so post-lookahead signals can
/// never exceed the ceiling.
pub struct LookaheadLimiter {
    ceiling: f32,
    ceiling_db: f32,
    lookahead_ms: f32,
    release_ms: f32,
    delay: Option<DelayLine>,
    applied_gr: f32,
    hold_frames: usize,
    hold_left: usize,
    release_coeff: f32,
    sample_rate: u32,
}

impl LookaheadLimiter {
    pub fn new(ceiling_db: f32, lookahead_ms: f32, release_ms: f32) -> Self {
        Self {
            ceiling: db_to_linear(ceiling_db),
            ceiling_db,
            lookahead_ms,
            release_ms,
            delay: None,
            applied_gr: 1.0,
            hold_frames: 0,
            hold_left: 0,
            release_coeff: 0.0,
            sample_rate: 48_000,
        }
    }

    pub fn ceiling_db(&self) -> f32 {
        self.ceiling_db
    }

    pub fn lookahead_ms(&self) -> f32 {
        self.lookahead_ms
    }
}

impl Processor for LookaheadLimiter {
    fn name(&self) -> &'static str {
        "limiter"
    }

    fn prepare(&mut self, sample_rate: u32, _max_block_frames: usize) {
        self.sample_rate = sample_rate;
        let frames = (self.lookahead_ms / 1000.0 * sample_rate as f32)
            .round()
            .max(1.0) as usize;
        self.delay = Some(DelayLine::new(frames));
        self.hold_frames = frames;
        let rel = (self.release_ms.max(1.0) / 1000.0 * sample_rate as f32).max(1.0);
        self.release_coeff = (-1.0 / rel).exp();
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        let channels = block.channels;
        let ceiling = self.ceiling;
        let Some(delay) = &mut self.delay else {
            return;
        };
        for frame in block.data.chunks_mut(channels) {
            // Copy the input frame out: the delay line borrows itself only.
            let mut input = [0.0f32; l3o_core::MAX_CHANNELS];
            input[..channels].copy_from_slice(frame);
            let peak = input[..channels]
                .iter()
                .map(|s| s.abs())
                .fold(0.0f32, f32::max);
            let target = if peak > ceiling {
                gain_reduction_for(peak, ceiling)
            } else {
                1.0
            };
            // Instant attack (the lookahead hides it); the GR then holds for
            // exactly the lookahead so delayed peaks meet the same GR, and
            // finally releases exponentially back toward unity.
            if target <= self.applied_gr {
                self.applied_gr = target;
                self.hold_left = self.hold_frames;
            } else if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.applied_gr = 1.0 - (1.0 - self.applied_gr) * self.release_coeff;
            }
            let delayed = delay.push(&input[..channels]);
            for (c, sample) in frame.iter_mut().enumerate() {
                *sample = delayed[c] * self.applied_gr;
            }
        }
    }

    fn reset(&mut self) {
        if let Some(delay) = &mut self.delay {
            delay.reset();
        }
        self.applied_gr = 1.0;
        self.hold_left = 0;
    }

    fn latency_frames(&self) -> usize {
        (self.lookahead_ms / 1000.0 * self.sample_rate as f32)
            .round()
            .max(1.0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBlock;

    const SR: u32 = 48_000;

    #[test]
    fn reports_exact_lookahead_latency() {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, 128);
        assert_eq!(lim.latency_frames(), 144); // 3 ms at 48 kHz
    }

    #[test]
    fn post_lookahead_signal_never_exceeds_ceiling() {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, 128);
        // Sustained full-scale square: after the lookahead elapses every
        // sample must sit under the ceiling.
        let mut data = vec![0.99f32; 48_000 * 2];
        lim.process(&mut AudioBlock::new(&mut data, 2, SR));
        let ceiling = db_to_linear(-1.0);
        let tail = &data[144 * 2..];
        let overs = tail.iter().filter(|s| **s > ceiling + 1e-4).count();
        assert_eq!(overs, 0, "{} samples over ceiling", overs);
    }

    #[test]
    fn transient_is_caught_by_lookahead() {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, 128);
        // Impulse late in the stream, preceded by silence.
        let mut data = vec![0.0f32; 48_000];
        for (i, s) in data.iter_mut().enumerate() {
            if (10_000..10_020).contains(&i) {
                *s = 0.9;
            }
        }
        lim.process(&mut AudioBlock::new(&mut data, 1, SR));
        let ceiling = db_to_linear(-1.0);
        assert!(
            data.iter().all(|s| *s <= ceiling + 1e-4),
            "transient escaped the limiter"
        );
    }

    #[test]
    fn below_ceiling_passes_untouched() {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, 128);
        let mut data: Vec<f32> = (0..48_000)
            .map(|n| 0.5 * (std::f32::consts::TAU * 1_000.0 * n as f32 / SR as f32).sin())
            .collect();
        let original = data.clone();
        lim.process(&mut AudioBlock::new(&mut data, 1, SR));
        // No GR was due: the output must be the input delayed by exactly the
        // lookahead (144 samples = 3 full periods of this sine).
        let latency = lim.latency_frames();
        let shifted: Vec<f32> = (0..data.len())
            .map(|n| {
                if n >= latency {
                    original[n - latency]
                } else {
                    0.0
                }
            })
            .collect();
        let tail_diff = data[latency..]
            .iter()
            .zip(&shifted[latency..])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(tail_diff < 1e-6, "clean signal touched: {tail_diff}");
    }

    #[test]
    fn reset_clears_the_delay_line() {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, 128);
        let mut hot = vec![0.99f32; 48_000];
        lim.process(&mut AudioBlock::new(&mut hot, 1, SR));
        lim.reset();
        let mut quiet = vec![0.1f32; 48_000];
        lim.process(&mut AudioBlock::new(&mut quiet, 1, SR));
        // After reset the GR must be released and the line silent: the first
        // `lookahead` samples are the zeroed line, not leftover hot signal.
        assert!(
            quiet[..144].iter().all(|s| s.abs() < 1e-6),
            "delay line leaked across reset"
        );
        assert!(
            quiet[10_000..].iter().all(|s| *s > 0.09),
            "GR did not release after reset"
        );
    }
}
