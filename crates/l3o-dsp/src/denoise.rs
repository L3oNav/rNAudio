//! Noise suppression behind a trait so a missing or denied denoiser is a
//! reported, controlled fallback — never a stopped bus.
//!
//! The planned native denoiser (flexaudio-denoise, RNNoise-based) is an
//! offline file processor, not a frame processor, so it cannot slot into the
//! realtime chain yet. `NoopDenoiser` is therefore the only built-in
//! implementation for now: the mic chain runs with denoise disabled and
//! reports that through [`DenoiseStatus`]. When a realtime denoiser lands it
//! implements `Denoiser` and the chain wires it in without engine changes.

/// What the denoiser layer is doing, for status reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenoiseStatus {
    /// Realtime suppression active.
    Active,
    /// No denoiser available (capability missing/permission denied); audio
    /// passes through unprocessed.
    Unavailable,
}

impl DenoiseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DenoiseStatus::Active => "active",
            DenoiseStatus::Unavailable => "unavailable",
        }
    }
}

/// Realtime noise suppressor over one interleaved block.
pub trait Denoiser: Send {
    fn process(&mut self, data: &mut [f32], channels: usize);
    fn status(&self) -> DenoiseStatus;
}

/// Pass-through fallback: zero cost, reports `Unavailable`.
#[derive(Debug, Default)]
pub struct NoopDenoiser;

impl Denoiser for NoopDenoiser {
    fn process(&mut self, _data: &mut [f32], _channels: usize) {}

    fn status(&self) -> DenoiseStatus {
        DenoiseStatus::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_passes_audio_and_reports_unavailable() {
        let mut denoiser = NoopDenoiser;
        let mut block = vec![0.25f32; 256];
        let before = block.clone();
        denoiser.process(&mut block, 2);
        assert_eq!(block, before);
        assert_eq!(denoiser.status(), DenoiseStatus::Unavailable);
    }
}
