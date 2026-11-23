//! The automated Streamer matrix (P4.4/P4.5): every independent-mix behavior
//! verified through the real control queue to observable mix content.
//!
//! What this file proves at the engine level, and where the daemon-level
//! counterpart lives:
//! - independent send volumes/mutes per mix (here; daemon mirrors in
//!   `l3o-daemon::daemon` tests),
//! - per-mix master mutes (here),
//! - "hear the stream" tap + restore (here and `engine.rs` unit tests),
//! - mic-to-stream-only without monitor echo (here),
//! - global panic silence within the ramp budget (here for the engine
//!   trajectory; the sticky "stale UI cannot unmute" gate is daemon policy
//!   and is tested in `l3o-daemon::daemon::tests::panic_is_sticky_...`).

use l3o_core::{BusId, Master, MixId, Preset, Send};
use l3o_engine::{Control, Engine, MixAccumulator};

const SR: u32 = 48_000;
const BLOCK: usize = 128;
/// 5 blocks = 640 frames > the 10 ms (480-frame) gain ramp: every smoothed
/// control is fully converged when we assert.
const CONVERGE_BLOCKS: usize = 5;

fn engine(preset: &Preset) -> (Engine, l3o_engine::ControlSender) {
    let mut engine = Engine::new(preset, SR, 2).unwrap();
    engine.prepare(BLOCK);
    let sender = engine.take_control_sender().unwrap();
    (engine, sender)
}

/// Drives `blocks` blocks of DC at `level` through `bus` and returns the
/// final (monitor, stream) first-channel values.
fn run(engine: &mut Engine, bus: BusId, level: f32, blocks: usize) -> (f32, f32) {
    let mut out = MixAccumulator::new(BLOCK, 2);
    let mut monitor = 0.0;
    let mut stream = 0.0;
    for _ in 0..blocks {
        out.clear();
        let mut input = vec![level; BLOCK * 2];
        engine.drain_controls();
        engine.process(bus, &mut input, &mut out);
        engine.finish(&mut out);
        monitor = out.monitor[0];
        stream = out.stream[0];
    }
    (monitor, stream)
}

fn db(db: f32) -> f32 {
    l3o_core::db_to_linear(db)
}

#[test]
fn independent_send_volumes_per_mix() {
    let mut preset = Preset::default();
    preset.bus_mut(BusId(0)).unwrap().sends.monitor = Send {
        enabled: true,
        gain_db: -6.0,
    };
    preset.bus_mut(BusId(0)).unwrap().sends.stream = Send {
        enabled: true,
        gain_db: -12.0,
    };
    let (mut engine, _sender) = engine(&preset);
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(
        (monitor - 0.5 * db(-6.0)).abs() < 1e-3,
        "monitor: {monitor}"
    );
    assert!((stream - 0.5 * db(-12.0)).abs() < 1e-3, "stream: {stream}");
    assert!((monitor - stream).abs() > 0.05, "sends must be independent");
}

#[test]
fn send_mutes_are_per_mix() {
    let mut preset = Preset::default();
    let (mut engine, mut sender) = engine(&preset);

    // Mute the monitor send only: monitor goes silent, stream untouched.
    preset.bus_mut(BusId(0)).unwrap().sends.monitor = Send::disabled();
    sender
        .send(Control::SetBusSend {
            id: BusId(0),
            mix: MixId::Monitor,
            send: Send::disabled(),
        })
        .unwrap();
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(monitor.abs() < 1e-6, "monitor send muted: {monitor}");
    assert!(
        (stream - 0.5).abs() < 1e-3,
        "stream send untouched: {stream}"
    );

    // And the reverse.
    sender
        .send(Control::SetBusSend {
            id: BusId(0),
            mix: MixId::Monitor,
            send: Send::UNITY,
        })
        .unwrap();
    sender
        .send(Control::SetBusSend {
            id: BusId(0),
            mix: MixId::Stream,
            send: Send::disabled(),
        })
        .unwrap();
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(
        (monitor - 0.5).abs() < 1e-3,
        "monitor send restored: {monitor}"
    );
    assert!(stream.abs() < 1e-6, "stream send muted: {stream}");
}

#[test]
fn master_mutes_are_per_mix() {
    let preset = Preset::default();
    let (mut engine, mut sender) = engine(&preset);

    sender
        .send(Control::SetMaster {
            master: Master {
                monitor_muted: true,
                ..Master::default()
            },
        })
        .unwrap();
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(monitor.abs() < 1e-6, "monitor master muted: {monitor}");
    assert!((stream - 0.5).abs() < 1e-3, "stream master live: {stream}");

    sender
        .send(Control::SetMaster {
            master: Master {
                stream_muted: true,
                ..Master::default()
            },
        })
        .unwrap();
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(
        (monitor - 0.5).abs() < 1e-3,
        "monitor master live: {monitor}"
    );
    assert!(stream.abs() < 1e-6, "stream master muted: {stream}");
}

#[test]
fn hear_the_stream_toggles_and_restores() {
    // Two distinguishable buses: Game on Monitor only, Chat on Stream only.
    let mut preset = Preset::default();
    preset.bus_mut(BusId(0)).unwrap().sends.stream = Send::disabled();
    preset.bus_mut(BusId(1)).unwrap().sends.monitor = Send::disabled();
    let (mut engine, mut sender) = engine(&preset);

    let hear = |engine: &mut Engine, bus_a: BusId, bus_b: BusId| {
        let (_, _) = run(engine, bus_a, 0.2, 1);
        let (_, _) = run(engine, bus_b, 0.8, 1);
        let mut out = MixAccumulator::new(BLOCK, 2);
        out.clear();
        let mut a = vec![0.2f32; BLOCK * 2];
        let mut b = vec![0.8f32; BLOCK * 2];
        engine.drain_controls();
        engine.process(bus_a, &mut a, &mut out);
        engine.process(bus_b, &mut b, &mut out);
        engine.finish(&mut out);
        (out.monitor[0], out.stream[0])
    };

    let (monitor, stream) = hear(&mut engine, BusId(0), BusId(1));
    assert!(
        (monitor - 0.2).abs() < 1e-3,
        "monitor hears Game: {monitor}"
    );
    assert!((stream - 0.8).abs() < 1e-3, "stream hears Chat: {stream}");

    sender
        .send(Control::SetHearStream { enabled: true })
        .unwrap();
    let (monitor, stream) = hear(&mut engine, BusId(0), BusId(1));
    assert!(
        (monitor - 0.8).abs() < 1e-3,
        "hearing the stream: {monitor}"
    );
    assert!((stream - 0.8).abs() < 1e-3, "stream unchanged: {stream}");

    sender
        .send(Control::SetHearStream { enabled: false })
        .unwrap();
    let (monitor, stream) = hear(&mut engine, BusId(0), BusId(1));
    assert!((monitor - 0.2).abs() < 1e-3, "monitor restored: {monitor}");
    assert!((stream - 0.8).abs() < 1e-3, "stream untouched: {stream}");
}

#[test]
fn mic_to_stream_only_has_no_monitor_echo() {
    // Mic bus: stream send on, monitor send off — the audience hears the
    // mic, the operator's headphones must not (no echo). The mic chain's
    // dynamics reshape a DC probe, so this routing row bypasses the chain
    // (chain behavior has its own DSP tests).
    let mut preset = Preset::default();
    let mic = BusId(4);
    preset.bus_mut(mic).unwrap().sends.monitor = Send::disabled();
    let (mut engine, mut sender) = engine(&preset);
    sender
        .send(Control::SetChainBypass {
            id: mic,
            bypassed: true,
        })
        .unwrap();

    let (monitor, stream) = run(&mut engine, mic, 0.6, CONVERGE_BLOCKS);
    assert!(monitor.abs() < 1e-6, "mic leaked into monitor: {monitor}");
    assert!(
        (stream - 0.6).abs() < 1e-3,
        "mic absent from stream: {stream}"
    );
}

#[test]
fn panic_silences_both_mixes_within_the_ramp_budget() {
    let preset = Preset::default();
    let (mut engine, mut sender) = engine(&preset);

    // Audible before panic.
    let (monitor, stream) = run(&mut engine, BusId(0), 0.5, CONVERGE_BLOCKS);
    assert!(monitor > 0.4 && stream > 0.4);

    // Exactly what the daemon sends for Request::Panic: mute both masters
    // via the smoothed master gains.
    sender
        .send(Control::SetMaster {
            master: Master {
                monitor_muted: true,
                stream_muted: true,
                ..Master::default()
            },
        })
        .unwrap();

    // The ramp is 10 ms = 480 frames; within two blocks (256 frames) the
    // gain must be falling, and by block four (512 frames) both mixes are
    // silent. The click-free trajectory itself is asserted in ramp.rs.
    let mut out = MixAccumulator::new(BLOCK, 2);
    let mut mid_ramp_falling = false;
    for block in 0..CONVERGE_BLOCKS {
        out.clear();
        let mut input = vec![0.5f32; BLOCK * 2];
        engine.drain_controls();
        engine.process(BusId(0), &mut input, &mut out);
        engine.finish(&mut out);
        if block == 1 {
            // Mid-ramp: strictly between audible and silent, and below the
            // starting level (the ramp is running, not jumped).
            let level = out.monitor[0];
            mid_ramp_falling = level < 0.5 && level > 1e-3;
        }
    }
    assert!(mid_ramp_falling, "panic must ramp, not jump");
    assert!(out.monitor[0].abs() < 1e-6, "monitor silent after panic");
    assert!(out.stream[0].abs() < 1e-6, "stream silent after panic");
}

#[test]
fn stream_matrix_runs_at_both_block_sizes() {
    // The whole matrix must hold at 128 and 256 frames (delivery rule).
    for block in [128usize, 256] {
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().sends.monitor = Send {
            enabled: true,
            gain_db: -6.0,
        };
        let mut engine = Engine::new(&preset, SR, 2).unwrap();
        engine.prepare(block);
        let (monitor, stream) = {
            let mut out = MixAccumulator::new(block, 2);
            let mut m = 0.0;
            let mut s = 0.0;
            for _ in 0..CONVERGE_BLOCKS {
                out.clear();
                let mut input = vec![0.5f32; block * 2];
                engine.drain_controls();
                engine.process(BusId(0), &mut input, &mut out);
                engine.finish(&mut out);
                m = out.monitor[0];
                s = out.stream[0];
            }
            (m, s)
        };
        assert!((monitor - 0.5 * db(-6.0)).abs() < 1e-3, "block {block}");
        assert!((stream - 0.5).abs() < 1e-3, "block {block}");
    }
}
