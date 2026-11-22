//! Serializable effect specifications: the plain data that presets persist
//! and the engine turns into processors. All validation lives here so
//! malformed specs are rejected before they reach the audio callback.

use serde::{Deserialize, Serialize};

/// Maximum effects in one bus chain. Reorder/control ops are allocation-free
/// only because chains never grow past this at runtime.
pub const MAX_CHAIN_EFFECTS: usize = 8;

/// One effect instance in a bus chain, fully described by its parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum EffectSpec {
    /// Gain stage (utility; the bus gain node is separate and always first).
    Gain { gain_db: f32 },
    /// Constant-power stereo pan, `-1.0` (hard left) ..= `1.0` (hard right).
    Pan { pan: f32 },
    /// Left/right balance, `-1.0` ..= `1.0`.
    Balance { balance: f32 },
    /// Mid/side width multiplier, `0.0` (mono) ..= `2.0` (extra wide).
    Width { width: f32 },
    /// Parametric EQ: peaking bands plus optional HP/LP shelves.
    Eq {
        bands: Vec<EqBand>,
        high_pass: Option<EqFilter>,
        low_pass: Option<EqFilter>,
    },
    /// Downward compressor.
    Compressor {
        threshold_db: f32,
        ratio: f32,
        knee_db: f32,
        attack_ms: f32,
        release_ms: f32,
        hold_ms: f32,
        makeup_db: f32,
    },
    /// Noise gate with hysteresis.
    Gate {
        open_db: f32,
        close_db: f32,
        attack_ms: f32,
        release_ms: f32,
        hold_ms: f32,
    },
    /// Lookahead brickwall-ish limiter: fixed delay plus a ceiling.
    Limiter {
        ceiling_db: f32,
        lookahead_ms: f32,
        release_ms: f32,
    },
    /// De-esser: band-limited downward compressor.
    DeEsser {
        freq_hz: f32,
        threshold_db: f32,
        ratio: f32,
        release_ms: f32,
    },
}

/// One peaking EQ band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub freq_hz: f32,
    pub q: f32,
    pub gain_db: f32,
}

/// HP or LP filter used at the ends of an [`EffectSpec::Eq`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqFilter {
    pub freq_hz: f32,
    pub q: f32,
}

/// Validation error for an [`EffectSpec`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EffectError {
    #[error("chain has {0} effects; maximum is {MAX_CHAIN_EFFECTS}")]
    ChainTooLong(usize),

    #[error("invalid {0}: {1}")]
    InvalidParameter(&'static str, f32),
}

impl EffectSpec {
    /// Validates every parameter. Frequencies are in Hz, times in ms,
    /// ratios/dimensions unitless.
    pub fn validate(&self) -> Result<(), EffectError> {
        let check = |name: &'static str, v: f32, min: f32, max: f32| {
            if v.is_finite() && v >= min && v <= max {
                Ok(())
            } else {
                Err(EffectError::InvalidParameter(name, v))
            }
        };
        match self {
            EffectSpec::Gain { gain_db } => check("gain_db", *gain_db, -60.0, 24.0),
            EffectSpec::Pan { pan } => check("pan", *pan, -1.0, 1.0),
            EffectSpec::Balance { balance } => check("balance", *balance, -1.0, 1.0),
            EffectSpec::Width { width } => check("width", *width, 0.0, 2.0),
            EffectSpec::Eq {
                bands,
                high_pass,
                low_pass,
            } => {
                for band in bands {
                    check("eq freq", band.freq_hz, 10.0, 30_000.0)?;
                    check("eq q", band.q, 0.1, 20.0)?;
                    check("eq gain", band.gain_db, -24.0, 24.0)?;
                }
                if let Some(hp) = high_pass {
                    check("hp freq", hp.freq_hz, 5.0, 1_000.0)?;
                    check("hp q", hp.q, 0.1, 20.0)?;
                }
                if let Some(lp) = low_pass {
                    check("lp freq", lp.freq_hz, 1_000.0, 30_000.0)?;
                    check("lp q", lp.q, 0.1, 20.0)?;
                }
                Ok(())
            }
            EffectSpec::Compressor {
                threshold_db,
                ratio,
                knee_db,
                attack_ms,
                release_ms,
                hold_ms,
                makeup_db,
            } => {
                check("threshold", *threshold_db, -80.0, 24.0)?;
                check("ratio", *ratio, 1.0, 20.0)?;
                check("knee", *knee_db, 0.0, 24.0)?;
                check("attack", *attack_ms, 0.05, 500.0)?;
                check("release", *release_ms, 1.0, 5_000.0)?;
                check("hold", *hold_ms, 0.0, 1_000.0)?;
                check("makeup", *makeup_db, -12.0, 24.0)
            }
            EffectSpec::Gate {
                open_db,
                close_db,
                attack_ms,
                release_ms,
                hold_ms,
            } => {
                check("gate open", *open_db, -100.0, 24.0)?;
                check("gate close", *close_db, -100.0, 24.0)?;
                if close_db > open_db {
                    return Err(EffectError::InvalidParameter("gate hysteresis", *close_db));
                }
                check("gate attack", *attack_ms, 0.05, 500.0)?;
                check("gate release", *release_ms, 1.0, 5_000.0)?;
                check("gate hold", *hold_ms, 0.0, 1_000.0)
            }
            EffectSpec::Limiter {
                ceiling_db,
                lookahead_ms,
                release_ms,
            } => {
                check("ceiling", *ceiling_db, -24.0, 0.0)?;
                check("lookahead", *lookahead_ms, 0.1, 20.0)?;
                check("limiter release", *release_ms, 1.0, 5_000.0)
            }
            EffectSpec::DeEsser {
                freq_hz,
                threshold_db,
                ratio,
                release_ms,
            } => {
                check("de-esser freq", *freq_hz, 1_000.0, 16_000.0)?;
                check("de-esser threshold", *threshold_db, -80.0, 24.0)?;
                check("de-esser ratio", *ratio, 1.0, 20.0)?;
                check("de-esser release", *release_ms, 1.0, 1_000.0)
            }
        }
    }
}

/// Validates a full chain: length and every spec.
pub fn validate_chain(specs: &[EffectSpec]) -> Result<(), EffectError> {
    if specs.len() > MAX_CHAIN_EFFECTS {
        return Err(EffectError::ChainTooLong(specs.len()));
    }
    for spec in specs {
        spec.validate()?;
    }
    Ok(())
}

/// The MVP microphone chain, in the order locked by P2.4's integration
/// tests. Denoise runs before this chain at the capture layer and is not an
/// effect spec (it is a source-level fallback, not a chain slot).
pub fn mic_chain() -> Vec<EffectSpec> {
    vec![
        EffectSpec::Gate {
            open_db: -45.0,
            close_db: -55.0,
            attack_ms: 1.0,
            release_ms: 120.0,
            hold_ms: 80.0,
        },
        EffectSpec::Eq {
            bands: vec![
                EqBand {
                    freq_hz: 120.0,
                    q: 0.9,
                    gain_db: -2.0,
                },
                EqBand {
                    freq_hz: 4_000.0,
                    q: 0.8,
                    gain_db: 2.0,
                },
            ],
            high_pass: Some(EqFilter {
                freq_hz: 80.0,
                q: 0.707,
            }),
            low_pass: None,
        },
        EffectSpec::Compressor {
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 3.0,
            release_ms: 120.0,
            hold_ms: 0.0,
            makeup_db: 3.0,
        },
        EffectSpec::DeEsser {
            freq_hz: 6_000.0,
            threshold_db: -30.0,
            ratio: 4.0,
            release_ms: 60.0,
        },
        EffectSpec::Limiter {
            ceiling_db: -1.0,
            lookahead_ms: 3.0,
            release_ms: 80.0,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mic_chain_is_valid() {
        let chain = mic_chain();
        validate_chain(&chain).unwrap();
        assert_eq!(chain.len(), 5);
    }

    #[test]
    fn rejects_non_finite_and_out_of_range_parameters() {
        assert!(EffectSpec::Pan { pan: f32::NAN }.validate().is_err());
        assert!(EffectSpec::Pan { pan: 2.0 }.validate().is_err());
        assert!(EffectSpec::Width { width: 3.0 }.validate().is_err());
        assert!(
            EffectSpec::Limiter {
                ceiling_db: 3.0,
                lookahead_ms: 3.0,
                release_ms: 80.0,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn gate_hysteresis_must_be_ordered() {
        let bad = EffectSpec::Gate {
            open_db: -50.0,
            close_db: -40.0,
            attack_ms: 1.0,
            release_ms: 100.0,
            hold_ms: 0.0,
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn rejects_overlong_chains() {
        let specs = vec![EffectSpec::Gain { gain_db: 0.0 }; MAX_CHAIN_EFFECTS + 1];
        assert!(matches!(
            validate_chain(&specs),
            Err(EffectError::ChainTooLong(_))
        ));
    }

    #[test]
    fn effect_specs_round_trip_through_json() {
        let chain = mic_chain();
        let json = serde_json::to_string(&chain).unwrap();
        let back: Vec<EffectSpec> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, chain);
    }
}
