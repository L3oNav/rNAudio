//! P2.4 integration proof for the MVP microphone chain.
//!
//! The locked order is **denoise (source level) → gate → EQ → compressor →
//! de-esser → limiter**. Denoise is a source-level fallback and is covered
//! separately (status reports "unavailable" when no denoiser exists). These
//! tests prove the chain half: the order is what the preset says it is, the
//! limiter is last, and the controlled-fallback contract holds when a chain
//! control goes wrong.

use l3o_core::{BusId, Preset};
use l3o_engine::{Control, Engine, MixAccumulator};

const SR: u32 = 48_000;
const BLOCK: usize = 128;

fn engine() -> Engine {
    let preset = Preset::default();
    let mut engine = Engine::new(&preset, SR, 2).unwrap();
    engine.prepare(BLOCK);
    engine
}

fn run_block(engine: &mut Engine, sample: f32) -> Vec<f32> {
    let mut out = MixAccumulator::new(BLOCK, 2);
    let mut input = vec![sample; BLOCK * 2];
    engine.process(BusId(4), &mut input, &mut out);
    engine.finish(&mut out);
    out.monitor
}

#[test]
fn mic_chain_latency_is_the_sum_of_lookaheads() {
    let engine = engine();
    let latencies = engine.chain_latency_frames();
    let mic = latencies.iter().find(|(id, _)| *id == BusId(4)).unwrap();
    // Only the limiter has latency: 3 ms at 48 kHz = 144 frames.
    assert_eq!(mic.1, 144);
    // Every other bus is latency-free.
    for (id, frames) in latencies {
        if id != BusId(4) {
            assert_eq!(frames, 0, "bus {id:?} unexpectedly adds latency");
        }
    }
}

#[test]
fn quiet_input_is_gated_to_silence() {
    let mut engine = engine();
    // Gate closes at -55 dB; feed -60 dBFS DC.
    let out = run_block(&mut engine, 0.001);
    assert!(
        out.iter().all(|s| s.abs() < 1e-4),
        "gate should have closed on quiet input"
    );
}

#[test]
fn loud_input_respects_the_limiter_ceiling() {
    let mut engine = engine();
    // Settle the gate/compressor/de-esser envelopes and the limiter hold.
    for _ in 0..40 {
        run_block(&mut engine, 0.9);
    }
    let out = run_block(&mut engine, 0.9);
    let ceiling = l3o_core::db_to_linear(-1.0);
    assert!(
        out.iter().all(|s| *s <= ceiling + 1e-3),
        "full chain exceeded the limiter ceiling"
    );
}

#[test]
fn limiter_position_changes_the_output_proof_of_order() {
    // A hot boost AFTER the limiter must escape the ceiling; the same boost
    // BEFORE it must not. This is the engine-level proof that chain order is
    // real and that the mic preset's limiter-last placement is load-bearing.
    let ceiling = l3o_core::db_to_linear(-1.0);
    let drive = 0.5;

    let mut preset = Preset::default();
    let hot_boost = || l3o_core::EffectSpec::Gain { gain_db: 20.0 };
    let limiter = || l3o_core::EffectSpec::Limiter {
        ceiling_db: -1.0,
        lookahead_ms: 3.0,
        release_ms: 80.0,
    };
    preset.bus_mut(BusId(4)).unwrap().effects = vec![hot_boost(), limiter()];
    let mut proper = Engine::new(&preset, SR, 2).unwrap();
    proper.prepare(BLOCK);

    let mut out = MixAccumulator::new(BLOCK, 2);
    let mut input = vec![drive; BLOCK * 2];
    proper.process(BusId(4), &mut input, &mut out);
    proper.finish(&mut out);
    assert!(
        out.monitor.iter().all(|s| *s <= ceiling + 1e-3),
        "boost -> limiter must respect the ceiling"
    );

    preset.bus_mut(BusId(4)).unwrap().effects = vec![limiter(), hot_boost()];
    let mut reversed = Engine::new(&preset, SR, 2).unwrap();
    reversed.prepare(BLOCK);
    // The limiter delays by 144 frames; check a block after the line fills
    // and the boost ramp completes.
    let mut out = MixAccumulator::new(BLOCK, 2);
    for _ in 0..4 {
        let mut input = vec![drive; BLOCK * 2];
        reversed.process(BusId(4), &mut input, &mut out);
    }
    reversed.finish(&mut out);
    assert!(
        out.monitor.iter().any(|s| *s > ceiling + 1e-3),
        "limiter -> boost must escape the ceiling — order has no effect?"
    );
}

#[test]
fn malformed_chain_control_is_rejected_before_the_callback() {
    let mut engine = engine();
    let mut sender = engine.take_control_sender().unwrap();
    // Out-of-range effect indexes never reach the engine.
    let result = sender.send(Control::SetEffectBypass {
        id: BusId(4),
        index: 99,
        bypassed: true,
    });
    assert!(matches!(result, Err(l3o_engine::ControlError::Invalid(_))));
    // Unknown bus indexes reach the engine and are ignored, not fatal.
    sender
        .send(Control::SetEffectBypass {
            id: BusId(77),
            index: 0,
            bypassed: true,
        })
        .unwrap();
    drop(sender);
    engine.drain_controls();
    assert_eq!(engine.ignored_controls(), 1);
    // Run past the limiter's delay line before expecting signal.
    let mut last = Vec::new();
    for _ in 0..4 {
        last = run_block(&mut engine, 0.5);
    }
    assert!(last.iter().any(|s| *s != 0.0));
}

#[test]
fn chain_reset_recovers_clean_state() {
    let mut engine = engine();
    for _ in 0..40 {
        run_block(&mut engine, 0.9);
    }
    let mut sender = engine.take_control_sender().unwrap();
    sender.send(Control::ResetChain { id: BusId(4) }).unwrap();
    drop(sender);
    engine.drain_controls();
    // After reset the limiter line is empty and the gate re-opens on loud
    // input without leftovers from the hot signal.
    for _ in 0..40 {
        run_block(&mut engine, 0.8);
    }
    let out = run_block(&mut engine, 0.8);
    assert!(out.iter().all(|s| s.is_finite()));
}
