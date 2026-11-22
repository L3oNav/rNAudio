//! Ordered, preallocated effect chains.
//!
//! A [`Chain`] is built from serializable [`EffectSpec`]s (construction may
//! allocate). After that, control operations — bypass, per-effect bypass,
//! reorder — only permute or toggle existing slots and never allocate, which
//! is what makes them safe from the control thread.
//!
//! Aggregate latency is the plain sum of member latencies (the approved
//! behavior); no per-bus alignment correction is applied.

use l3o_core::{EffectError, EffectSpec};

use crate::Processor;
use crate::{Balance, Compressor, DeEsser, Gain, Gate, LookaheadLimiter, Pan, ParametricEq, Width};

/// Chain operation rejected (bad index, mismatched variant, malformed order).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ChainError {
    #[error("effect index {0} out of range")]
    IndexOutOfRange(usize),

    #[error("reorder must be a permutation of 0..{len}, got {got:?}")]
    NotAPermutation { len: usize, got: Vec<usize> },
}

fn build(spec: &EffectSpec) -> Box<dyn Processor> {
    match spec {
        EffectSpec::Gain { gain_db } => {
            let mut g = Gain::new(48_000, 10.0);
            g.set_gain_db(*gain_db);
            Box::new(g)
        }
        EffectSpec::Pan { pan } => Box::new(Pan::new(*pan)),
        EffectSpec::Balance { balance } => Box::new(Balance::new(*balance)),
        EffectSpec::Width { width } => Box::new(Width::new(*width)),
        EffectSpec::Eq {
            bands,
            high_pass,
            low_pass,
        } => Box::new(ParametricEq::new(bands.clone(), *high_pass, *low_pass)),
        EffectSpec::Compressor {
            threshold_db,
            ratio,
            knee_db,
            attack_ms,
            release_ms,
            hold_ms,
            makeup_db,
        } => Box::new(Compressor::new(
            *threshold_db,
            *ratio,
            *knee_db,
            *attack_ms,
            *release_ms,
            *hold_ms,
            *makeup_db,
        )),
        EffectSpec::Gate {
            open_db,
            close_db,
            attack_ms,
            release_ms,
            hold_ms,
        } => Box::new(Gate::new(
            *open_db,
            *close_db,
            *attack_ms,
            *release_ms,
            *hold_ms,
        )),
        EffectSpec::Limiter {
            ceiling_db,
            lookahead_ms,
            release_ms,
        } => Box::new(LookaheadLimiter::new(
            *ceiling_db,
            *lookahead_ms,
            *release_ms,
        )),
        EffectSpec::DeEsser {
            freq_hz,
            threshold_db,
            ratio,
            release_ms,
        } => Box::new(DeEsser::new(*freq_hz, *threshold_db, *ratio, *release_ms)),
    }
}

/// A built effect plus its bypass flag. Slot order never changes after
/// construction; `order` permutes which slots run and in what sequence.
struct Slot {
    effect: Box<dyn Processor>,
    bypassed: bool,
}

/// An ordered effect chain with allocation-free control operations.
pub struct Chain {
    slots: Vec<Slot>,
    order: Vec<usize>,
    bypassed: bool,
}

impl Chain {
    /// Builds a chain from specs. Validation happened in `l3o_core`, so this
    /// only constructs.
    pub fn new(specs: &[EffectSpec]) -> Result<Self, EffectError> {
        l3o_core::validate_chain(specs)?;
        Ok(Self {
            slots: specs
                .iter()
                .map(|spec| Slot {
                    effect: build(spec),
                    bypassed: false,
                })
                .collect(),
            order: (0..specs.len()).collect(),
            bypassed: false,
        })
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Whole-chain bypass: bit-exact pass-through when bypassed.
    pub fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
    }

    pub fn bypassed(&self) -> bool {
        self.bypassed
    }

    /// Per-effect bypass.
    pub fn set_effect_bypassed(&mut self, index: usize, bypassed: bool) -> Result<(), ChainError> {
        let Some(slot) = self.slots.get_mut(index) else {
            return Err(ChainError::IndexOutOfRange(index));
        };
        slot.bypassed = bypassed;
        Ok(())
    }

    /// Control-thread reordering: permutes the run order. No allocation on
    /// the chain side; the caller passes a slice.
    pub fn reorder(&mut self, order: &[usize]) -> Result<(), ChainError> {
        let is_permutation =
            order.len() == self.slots.len() && (0..self.slots.len()).all(|i| order.contains(&i));
        if !is_permutation {
            return Err(ChainError::NotAPermutation {
                len: self.slots.len(),
                got: order.to_vec(),
            });
        }
        self.order.clear();
        self.order.extend_from_slice(order);
        Ok(())
    }

    /// Current run order (slot indexes in processing sequence).
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The spec variant at a slot (for validation before updates).
    pub fn spec_at(&self, index: usize) -> Option<&'static str> {
        self.slots.get(index).map(|s| s.effect.name())
    }

    /// Resets every effect's state.
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.effect.reset();
        }
    }

    /// Aggregate latency: the approved simple sum of member latencies.
    pub fn latency_frames(&self) -> usize {
        self.slots
            .iter()
            .map(|slot| slot.effect.latency_frames())
            .sum()
    }
}

impl Processor for Chain {
    fn name(&self) -> &'static str {
        "chain"
    }

    fn prepare(&mut self, sample_rate: u32, max_block_frames: usize) {
        for slot in &mut self.slots {
            slot.effect.prepare(sample_rate, max_block_frames);
        }
    }

    fn process(&mut self, block: &mut crate::AudioBlock<'_>) {
        if self.bypassed {
            return;
        }
        for &index in &self.order {
            let slot = &mut self.slots[index];
            if !slot.bypassed {
                slot.effect.process(block);
            }
        }
    }

    fn reset(&mut self) {
        Chain::reset(self);
    }

    fn latency_frames(&self) -> usize {
        Chain::latency_frames(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use l3o_core::EqBand;

    const SR: u32 = 48_000;

    fn gain_chain() -> Vec<EffectSpec> {
        vec![
            EffectSpec::Gain { gain_db: -6.0 },
            EffectSpec::Gain { gain_db: -6.0 },
        ]
    }

    fn process(chain: &mut Chain, sample: f32, frames: usize) -> Vec<f32> {
        let mut data = vec![sample; frames];
        chain.process(&mut crate::AudioBlock::new(&mut data, 1, SR));
        data
    }

    #[test]
    fn processes_in_spec_order() {
        let mut chain = Chain::new(&gain_chain()).unwrap();
        chain.prepare(SR, 128);
        // Two -6 dB stages: 0.5 * 0.5 * 0.5 = 0.125 regardless of ramp only
        // after settling; use reset to snap.
        chain.reset();
        let out = process(&mut chain, 0.5, 64);
        let stage = l3o_core::db_to_linear(-6.0);
        let expected = 0.5 * stage * stage;
        assert!(
            out.iter().all(|s| (*s - expected).abs() < 1e-4),
            "order/composition wrong: {:?}",
            &out[..4]
        );
    }

    #[test]
    fn rejects_invalid_reorder_and_indexes() {
        let mut chain = Chain::new(&gain_chain()).unwrap();
        assert!(matches!(
            chain.reorder(&[0, 0]),
            Err(ChainError::NotAPermutation { .. })
        ));
        assert!(matches!(
            chain.reorder(&[0]),
            Err(ChainError::NotAPermutation { .. })
        ));
        assert!(matches!(
            chain.set_effect_bypassed(9, true),
            Err(ChainError::IndexOutOfRange(9))
        ));
    }

    #[test]
    fn whole_chain_bypass_is_bit_exact() {
        let mut chain = Chain::new(&gain_chain()).unwrap();
        chain.prepare(SR, 128);
        let mut data = vec![0.123f32; 256];
        let reference = data.clone();
        chain.set_bypassed(true);
        chain.process(&mut crate::AudioBlock::new(&mut data, 1, SR));
        assert_eq!(data, reference);
    }

    #[test]
    fn per_effect_bypass_skips_one_stage() {
        let mut chain = Chain::new(&gain_chain()).unwrap();
        chain.prepare(SR, 128);
        chain.reset();
        chain.set_effect_bypassed(0, true).unwrap();
        let out = process(&mut chain, 0.5, 64);
        let expected = 0.5 * l3o_core::db_to_linear(-6.0);
        assert!(out.iter().all(|s| (*s - expected).abs() < 1e-4));
    }

    #[test]
    fn latency_is_the_simple_sum() {
        let chain = Chain::new(&[
            EffectSpec::Limiter {
                ceiling_db: -1.0,
                lookahead_ms: 3.0,
                release_ms: 80.0,
            },
            EffectSpec::Limiter {
                ceiling_db: -1.0,
                lookahead_ms: 1.0,
                release_ms: 80.0,
            },
            EffectSpec::Gain { gain_db: 0.0 },
        ])
        .unwrap();
        assert_eq!(chain.latency_frames(), 192); // (3+1) ms at 48 kHz
    }

    #[test]
    fn chain_with_eq_and_dynamics_stays_finite() {
        let specs = l3o_core::mic_chain();
        let mut chain = Chain::new(&specs).unwrap();
        chain.prepare(SR, 128);
        let mut loud: Vec<f32> = (0..48_000)
            .map(|n| 0.9 * (std::f32::consts::TAU * 440.0 * n as f32 / SR as f32).sin())
            .collect();
        chain.process(&mut crate::AudioBlock::new(&mut loud, 2, SR));
        assert!(loud.iter().all(|s| s.is_finite()));
        // The limiter ceiling is -1 dB: the tail must respect it.
        let ceiling = l3o_core::db_to_linear(-1.0);
        assert!(
            loud[4096..].iter().all(|s| *s <= ceiling + 1e-3),
            "mic chain exceeded its limiter ceiling"
        );
    }

    #[test]
    fn reset_leaves_no_leakage() {
        let mut chain = Chain::new(&l3o_core::mic_chain()).unwrap();
        chain.prepare(SR, 128);
        let mut hot: Vec<f32> = (0..24_000)
            .map(|n| 0.9 * (std::f32::consts::TAU * 1_000.0 * n as f32 / SR as f32).sin())
            .collect();
        chain.process(&mut crate::AudioBlock::new(&mut hot, 1, SR));
        chain.reset();
        let mut quiet = vec![0.01f32; 4_096];
        chain.process(&mut crate::AudioBlock::new(&mut quiet, 1, SR));
        assert!(
            quiet.iter().all(|s| s.is_finite() && *s < 0.5),
            "state leaked across chain reset"
        );
    }

    #[test]
    fn eq_spec_round_trip_through_chain_construction() {
        let specs = vec![EffectSpec::Eq {
            bands: vec![EqBand {
                freq_hz: 2_000.0,
                q: 2.0,
                gain_db: -3.0,
            }],
            high_pass: None,
            low_pass: None,
        }];
        let mut chain = Chain::new(&specs).unwrap();
        chain.prepare(SR, 128);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain.spec_at(0), Some("eq"));
    }
}
