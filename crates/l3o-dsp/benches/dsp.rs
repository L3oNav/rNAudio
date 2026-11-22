//! Criterion benchmarks for the expensive DSP paths.
//!
//! The callback budget reference: 128 frames at 48 kHz = 2.667 ms per block.
//! Approved engine target: p99.9 callback time below 50% of the deadline
//! (~1.33 ms total for the whole mixer). These benches cover the DSP share
//! of that budget on the machine they run on; numbers on the reference
//! hardware are the regression baseline recorded at the Phase 2 gate.

use criterion::{Criterion, criterion_group, criterion_main};
use l3o_core::EffectSpec;
use l3o_dsp::{AudioBlock, Chain, Compressor, LookaheadLimiter, ParametricEq, Processor};
use l3o_dsp::{DeEsser, Gate};

const SR: u32 = 48_000;
const BLOCK: usize = 128;

fn block() -> Vec<f32> {
    // Realistic-ish program material: mixed sines, full-ish scale.
    (0..BLOCK * 2)
        .map(|n| {
            let t = n as f32 / SR as f32;
            (0.3 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 1_700.0 * t).sin()
                + 0.1 * (2.0 * std::f32::consts::PI * 6_300.0 * t).sin())
                * 0.8
        })
        .collect()
}

fn eq() -> ParametricEq {
    let bands = (0..10)
        .map(|i| l3o_core::EqBand {
            freq_hz: 100.0 * 2.0f32.powi(i),
            q: 1.0,
            gain_db: if i % 2 == 0 { 3.0 } else { -3.0 },
        })
        .collect();
    let mut eq = ParametricEq::new(
        bands,
        Some(l3o_core::EqFilter {
            freq_hz: 30.0,
            q: 0.707,
        }),
        None,
    );
    eq.prepare(SR, BLOCK);
    eq
}

fn bench_dsp(c: &mut Criterion) {
    let mut group = c.benchmark_group("dsp");
    group.throughput(criterion::Throughput::Elements(BLOCK as u64));

    group.bench_function("eq_10band_block128", |b| {
        let mut eq = eq();
        b.iter(|| {
            let mut data = block();
            eq.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("compressor_block128", |b| {
        let mut comp = Compressor::new(-18.0, 3.0, 6.0, 3.0, 120.0, 0.0, 3.0);
        comp.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            comp.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("limiter_block128", |b| {
        let mut lim = LookaheadLimiter::new(-1.0, 3.0, 80.0);
        lim.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            lim.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("gate_block128", |b| {
        let mut gate = Gate::new(-45.0, -55.0, 1.0, 120.0, 80.0);
        gate.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            gate.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("deesser_block128", |b| {
        let mut de = DeEsser::new(6_000.0, -30.0, 4.0, 60.0);
        de.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            de.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("mic_chain_block128", |b| {
        let mut chain = Chain::new(&l3o_core::mic_chain()).unwrap();
        chain.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            chain.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.bench_function("bus_chain_block128", |b| {
        let specs = vec![
            EffectSpec::Eq {
                bands: vec![l3o_core::EqBand {
                    freq_hz: 2_000.0,
                    q: 1.0,
                    gain_db: -2.0,
                }],
                high_pass: None,
                low_pass: None,
            },
            EffectSpec::Compressor {
                threshold_db: -18.0,
                ratio: 2.0,
                knee_db: 6.0,
                attack_ms: 5.0,
                release_ms: 150.0,
                hold_ms: 0.0,
                makeup_db: 0.0,
            },
        ];
        let mut chain = Chain::new(&specs).unwrap();
        chain.prepare(SR, BLOCK);
        b.iter(|| {
            let mut data = block();
            chain.process(&mut AudioBlock::new(&mut data, 2, SR));
            criterion::black_box(data);
        });
    });

    group.finish();
}

criterion_group!(benches, bench_dsp);
criterion_main!(benches);
