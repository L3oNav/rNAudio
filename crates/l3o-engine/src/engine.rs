//! The mixer graph: buses feed two independent mixes (Monitor and Stream).
//!
//! The engine is owned by the render thread only. Control changes arrive
//! over a bounded queue and are drained once per block (see
//! [`crate::control`] and `docs/rt-design.md`). Every amplitude change runs
//! through the smoothed `Gain` node, so no control produces a click.

use l3o_core::{Bus, BusId, MAX_CHANNELS, Master, MixId, Preset, PresetError, Send};
use l3o_dsp::{AudioBlock, Chain, Gain, Processor};

use crate::control::{Control, ControlReceiver, ControlSender, control_queue};

/// Why an engine could not be constructed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error("unsupported channel count {0}; supported: 1..={MAX_CHANNELS}")]
    UnsupportedChannels(usize),

    #[error("invalid preset: {0}")]
    InvalidPreset(#[from] PresetError),
}

/// Per-block accumulator for both mixes plus per-bus direct outputs.
#[derive(Debug, Clone)]
pub struct MixAccumulator {
    pub monitor: Vec<f32>,
    pub stream: Vec<f32>,
    /// One buffer per direct-output slot: buses assigned to the same physical
    /// device share a slot (see `l3o_io::fanout::plan`).
    pub direct: Vec<Vec<f32>>,
}

impl MixAccumulator {
    pub fn new(frames: usize, channels: usize) -> Self {
        let len = frames * channels;
        Self {
            monitor: vec![0.0; len],
            stream: vec![0.0; len],
            direct: Vec::new(),
        }
    }

    /// Sizes the direct-output slots. Called when the routing changes, never
    /// from the render path.
    pub fn set_direct_outputs(&mut self, slots: usize) {
        let len = self.monitor.len();
        self.direct.resize_with(slots, || vec![0.0; len]);
        for slot in &mut self.direct {
            slot.resize(len, 0.0);
            slot.fill(0.0);
        }
    }

    pub fn clear(&mut self) {
        self.monitor.fill(0.0);
        self.stream.fill(0.0);
        for slot in &mut self.direct {
            slot.fill(0.0);
        }
    }

    pub fn len(&self) -> usize {
        self.monitor.len()
    }

    pub fn is_empty(&self) -> bool {
        self.monitor.is_empty()
    }
}

struct BusRuntime {
    bus: Bus,
    gain: Gain,
    chain: Chain,
    send_monitor: Gain,
    send_stream: Gain,
}

/// The real-time mixer.
pub struct Engine {
    sample_rate: u32,
    channels: usize,
    buses: Vec<BusRuntime>,
    master_monitor: Gain,
    master_stream: Gain,
    /// "Hear the stream": monitor output carries the post-master Stream mix.
    hear_stream: bool,
    scratch: Vec<f32>,
    controls: ControlReceiver,
    sender: Option<ControlSender>,
    ignored_controls: u64,
}

impl Engine {
    pub fn new(preset: &Preset, sample_rate: u32, channels: usize) -> Result<Self, EngineError> {
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(EngineError::UnsupportedChannels(channels));
        }
        preset.validate()?;

        let buses = preset
            .buses
            .iter()
            .map(|bus| {
                let mut chain = Chain::new(&bus.effects).expect("preset validation");
                chain.set_bypassed(bus.chain_bypassed);
                BusRuntime {
                    bus: bus.clone(),
                    gain: Gain::new(sample_rate, 10.0),
                    // Chain construction allocates; it happens at engine build
                    // time, never on the render path (control ops are alloc-free).
                    chain,
                    send_monitor: Gain::new(sample_rate, 10.0),
                    send_stream: Gain::new(sample_rate, 10.0),
                }
            })
            .collect();

        let (sender, receiver) = control_queue();
        let mut engine = Self {
            sample_rate,
            channels,
            buses,
            master_monitor: Gain::new(sample_rate, 10.0),
            master_stream: Gain::new(sample_rate, 10.0),
            hear_stream: false,
            scratch: Vec::new(),
            controls: receiver,
            sender: Some(sender),
            ignored_controls: 0,
        };
        engine.apply_master(&preset.master);
        // Start at the configured gains instead of ramping from unity, so a
        // preset that begins muted is silent from the first sample.
        for runtime in &mut engine.buses {
            runtime.gain.set_target(runtime.bus.linear_gain());
            runtime
                .send_monitor
                .set_target(runtime.bus.sends.monitor.linear_gain());
            runtime
                .send_stream
                .set_target(runtime.bus.sends.stream.linear_gain());
            runtime.gain.reset();
            runtime.send_monitor.reset();
            runtime.send_stream.reset();
        }
        engine.master_monitor.reset();
        engine.master_stream.reset();
        Ok(engine)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Takes this engine's control sender. Consumes the only sender; a
    /// second call returns `None`.
    pub fn take_control_sender(&mut self) -> Option<ControlSender> {
        self.sender.take()
    }

    /// Number of control messages ignored because they targeted an unknown bus.
    pub fn ignored_controls(&self) -> u64 {
        self.ignored_controls
    }

    /// Drains pending controls. The render thread calls this exactly once
    /// per block, before processing any bus.
    pub fn drain_controls(&mut self) {
        while let Some(control) = self.controls.pop() {
            self.apply(control);
        }
    }

    fn apply(&mut self, control: Control) {
        match control {
            Control::SetBusGain { id, gain_db, muted } => {
                if let Some(runtime) = self.bus_mut(id) {
                    runtime.bus.gain_db = gain_db;
                    runtime.bus.muted = muted;
                    runtime.gain.set_target(runtime.bus.linear_gain());
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::SetBusSend { id, mix, send } => {
                if let Some(runtime) = self.bus_mut(id) {
                    *runtime.bus.sends.send_mut(mix) = send;
                    let target = send.linear_gain();
                    match mix {
                        MixId::Monitor => runtime.send_monitor.set_target(target),
                        MixId::Stream => runtime.send_stream.set_target(target),
                    }
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::SetMaster { master } => self.apply_master(&master),
            Control::SetChainBypass { id, bypassed } => {
                if let Some(runtime) = self.bus_mut(id) {
                    runtime.bus.chain_bypassed = bypassed;
                    runtime.chain.set_bypassed(bypassed);
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::SetEffectBypass {
                id,
                index,
                bypassed,
            } => {
                if let Some(runtime) = self.bus_mut(id) {
                    if runtime
                        .chain
                        .set_effect_bypassed(index as usize, bypassed)
                        .is_err()
                    {
                        self.ignored_controls += 1;
                    }
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::ReorderChain { id, order } => {
                if let Some(runtime) = self.bus_mut(id) {
                    let order: Vec<usize> = order.iter().map(|&i| i as usize).collect();
                    if runtime.chain.reorder(&order).is_err() {
                        self.ignored_controls += 1;
                    }
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::ResetChain { id } => {
                if let Some(runtime) = self.bus_mut(id) {
                    runtime.chain.reset();
                } else {
                    self.ignored_controls += 1;
                }
            }
            Control::ApplyPreset { preset } => self.apply_preset(&preset),
            Control::SetHearStream { enabled } => self.hear_stream = enabled,
        }
    }

    fn bus_mut(&mut self, id: BusId) -> Option<&mut BusRuntime> {
        self.buses.iter_mut().find(|b| b.bus.id == id)
    }

    /// Replaces the mixer state with a preset: per-bus gains and sends, the
    /// master section, and each bus's effect chain.
    ///
    /// shortcut: rebuilding a changed chain allocates on the control thread.
    /// Preset application is an explicit, infrequent user action; per-block
    /// gain/send/master controls remain allocation-free. Remove by
    /// double-buffering chains if preset loads ever happen on a hot path.
    pub fn apply_preset(&mut self, preset: &Preset) {
        let max_block_frames = self.scratch.len() / self.channels.max(1);
        for runtime in &mut self.buses {
            if let Some(bus) = preset.bus(runtime.bus.id) {
                runtime.bus = bus.clone();
                runtime.gain.set_target(bus.linear_gain());
                runtime
                    .send_monitor
                    .set_target(bus.sends.monitor.linear_gain());
                runtime
                    .send_stream
                    .set_target(bus.sends.stream.linear_gain());
                runtime.chain = Chain::new(&bus.effects).expect("preset validation");
                runtime.chain.set_bypassed(bus.chain_bypassed);
                if max_block_frames > 0 {
                    runtime.chain.prepare(self.sample_rate, max_block_frames);
                }
            }
        }
        self.apply_master(&preset.master);
    }

    /// Aggregate chain latency per bus, keyed by bus id. Chains report the
    /// simple sum of member latencies; buses without effects report 0.
    pub fn chain_latency_frames(&self) -> Vec<(BusId, usize)> {
        self.buses
            .iter()
            .map(|runtime| (runtime.bus.id, runtime.chain.latency_frames()))
            .collect()
    }

    fn apply_master(&mut self, master: &Master) {
        self.master_monitor
            .set_target(master.linear_gain(MixId::Monitor));
        self.master_stream
            .set_target(master.linear_gain(MixId::Stream));
    }

    pub fn prepare(&mut self, max_block_frames: usize) {
        for runtime in &mut self.buses {
            runtime.gain.prepare(self.sample_rate, max_block_frames);
            runtime.chain.prepare(self.sample_rate, max_block_frames);
            runtime
                .send_monitor
                .prepare(self.sample_rate, max_block_frames);
            runtime
                .send_stream
                .prepare(self.sample_rate, max_block_frames);
        }
        self.master_monitor
            .prepare(self.sample_rate, max_block_frames);
        self.master_stream
            .prepare(self.sample_rate, max_block_frames);
        self.scratch.clear();
        self.scratch.resize(max_block_frames * self.channels, 0.0);
    }

    /// Immediate (unsmoothed) send update kept for tests and tooling; the
    /// control queue is the production path.
    pub fn set_bus_send(&mut self, id: BusId, mix: MixId, send: Send) {
        self.apply(Control::SetBusSend { id, mix, send });
    }

    /// Processes one bus and adds it to both mix accumulators.
    ///
    /// `input` is modified in place (bus gain is applied before the sends).
    pub fn process(&mut self, id: BusId, input: &mut [f32], out: &mut MixAccumulator) {
        self.process_routed(id, input, out, None);
    }

    /// Like [`Engine::process`], but a bus with a direct-output slot leaves
    /// the Monitor mix: its post-fader signal goes to `out.direct[slot]` and
    /// only the Stream send still applies (a direct bus is still streamable).
    pub fn process_routed(
        &mut self,
        id: BusId,
        input: &mut [f32],
        out: &mut MixAccumulator,
        direct_slot: Option<usize>,
    ) {
        let Some(index) = self.buses.iter().position(|b| b.bus.id == id) else {
            return;
        };
        let channels = self.channels;
        let sample_rate = self.sample_rate;
        let runtime = &mut self.buses[index];

        let mut block = AudioBlock::new(input, channels, sample_rate);
        runtime.gain.process(&mut block);
        runtime.chain.process(&mut block);

        // A slot index that the accumulator does not have would silently drop
        // the bus, so only leave the monitor mix when the slot really exists.
        let direct = direct_slot.filter(|slot| *slot < out.direct.len());
        if let Some(slot) = direct {
            for (dst, src) in out.direct[slot].iter_mut().zip(input.iter()) {
                *dst += *src;
            }
        }

        // Send gains run through the smoothed nodes too; a scratch copy keeps
        // the two mixes independent without allocating on the render path.
        self.scratch.copy_from_slice(input);
        let mut stream_block = AudioBlock::new(&mut self.scratch, channels, sample_rate);
        runtime.send_stream.process(&mut stream_block);
        for (dst, src) in out.stream.iter_mut().zip(self.scratch.iter()) {
            *dst += *src;
        }

        if direct.is_some() {
            return;
        }

        self.scratch.copy_from_slice(input);
        let mut monitor_block = AudioBlock::new(&mut self.scratch, channels, sample_rate);
        runtime.send_monitor.process(&mut monitor_block);
        for (dst, src) in out.monitor.iter_mut().zip(self.scratch.iter()) {
            *dst += *src;
        }
    }

    /// Applies the master gains. Call once per block, after all buses.
    ///
    /// With "hear the stream" enabled the monitor output carries the
    /// post-master Stream mix instead of the Monitor mix, so the operator
    /// hears exactly what the audience hears. The monitor master is not
    /// processed while the tap is active; it keeps its stored target and
    /// resumes (smoothed) on the next block after disable.
    pub fn finish(&mut self, out: &mut MixAccumulator) {
        let mut stream = AudioBlock::new(&mut out.stream, self.channels, self.sample_rate);
        self.master_stream.process(&mut stream);

        if self.hear_stream {
            out.monitor.copy_from_slice(&out.stream);
        } else {
            let mut monitor = AudioBlock::new(&mut out.monitor, self.channels, self.sample_rate);
            self.master_monitor.process(&mut monitor);
        }

        // Direct outputs bypass the mixes but follow the monitor master's
        // level (read once per block, without advancing its ramp), so panic —
        // which mutes that master — silences them as well.
        let direct_gain = self.master_monitor.current();
        if direct_gain != 1.0 {
            for slot in &mut out.direct {
                for sample in slot.iter_mut() {
                    *sample *= direct_gain;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use l3o_core::{Preset, Send};

    const SR: u32 = 48_000;

    fn engine(preset: &Preset) -> Engine {
        Engine::new(preset, SR, 2).unwrap()
    }

    #[test]
    fn rejects_unsupported_channel_counts() {
        let preset = Preset::default();
        assert!(matches!(
            Engine::new(&preset, SR, 0),
            Err(EngineError::UnsupportedChannels(0))
        ));
        assert!(matches!(
            Engine::new(&preset, SR, 3),
            Err(EngineError::UnsupportedChannels(3))
        ));
    }

    #[test]
    fn rejects_invalid_preset() {
        let mut preset = Preset::default();
        preset.buses.push(l3o_core::Bus::new(0, "Dupe"));
        assert!(matches!(
            Engine::new(&preset, SR, 2),
            Err(EngineError::InvalidPreset(_))
        ));
    }

    #[test]
    fn unknown_bus_control_is_ignored_and_counted() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        let mut sender = engine.take_control_sender().unwrap();
        sender
            .send(Control::SetBusGain {
                id: BusId(99),
                gain_db: -6.0,
                muted: false,
            })
            .unwrap();
        drop(sender);
        engine.drain_controls();
        assert_eq!(engine.ignored_controls(), 1);
        assert!(engine.take_control_sender().is_none());
    }

    #[test]
    fn only_enabled_sends_receive_audio() {
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().sends.stream = Send::disabled();
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut out = MixAccumulator::new(4, 2);
        let mut input = vec![0.5f32; 8];

        engine.process(BusId(0), &mut input, &mut out);

        assert!(out.monitor.iter().any(|s| *s != 0.0));
        assert!(out.stream.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn muted_bus_is_silent() {
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().muted = true;
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut out = MixAccumulator::new(4, 2);
        let mut input = vec![0.5f32; 8];

        engine.process(BusId(0), &mut input, &mut out);
        assert!(out.monitor.iter().all(|s| s.abs() < 1e-3));
        assert!(out.stream.iter().all(|s| s.abs() < 1e-3));
    }

    #[test]
    fn master_mute_only_affects_one_mix() {
        let mut preset = Preset::default();
        preset.master.stream_muted = true;
        let mut engine = engine(&preset);
        engine.prepare(4);

        let mut out = MixAccumulator::new(4, 2);
        let mut input = vec![0.25f32; 8];
        engine.process(BusId(0), &mut input, &mut out);
        engine.finish(&mut out);

        assert!(out.monitor.iter().any(|s| *s != 0.0));
        assert!(out.stream.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn buses_accumulate() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        engine.prepare(2);
        let mut out = MixAccumulator::new(2, 2);

        let mut a = vec![0.1f32; 4];
        let mut b = vec![0.2f32; 4];
        engine.process(BusId(0), &mut a, &mut out);
        engine.process(BusId(1), &mut b, &mut out);

        assert!(out.monitor.iter().all(|s| (*s - 0.3).abs() < 1e-6));
    }

    #[test]
    fn unknown_bus_is_ignored() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        let mut out = MixAccumulator::new(2, 2);
        let mut input = vec![1.0f32; 4];
        engine.process(BusId(99), &mut input, &mut out);
        assert!(out.monitor.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn direct_bus_leaves_monitor_and_reaches_its_slot() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut out = MixAccumulator::new(4, 2);
        out.set_direct_outputs(1);

        let mut input = vec![0.25f32; 8];
        engine.process_routed(BusId(0), &mut input, &mut out, Some(0));

        assert!(
            out.direct[0].iter().all(|s| (*s - 0.25).abs() < 1e-6),
            "post-fader bus signal lands in its slot"
        );
        assert!(
            out.monitor.iter().all(|s| *s == 0.0),
            "a direct bus must not also play in the Monitor mix"
        );
        assert!(
            out.stream.iter().any(|s| *s != 0.0),
            "the Stream send still applies to a direct bus"
        );
    }

    #[test]
    fn direct_bus_follows_its_fader() {
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().gain_db = -6.0;
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut out = MixAccumulator::new(4, 2);
        out.set_direct_outputs(1);

        let mut input = vec![1.0f32; 8];
        engine.process_routed(BusId(0), &mut input, &mut out, Some(0));

        let expected = l3o_core::db_to_linear(-6.0);
        assert!(out.direct[0].iter().all(|s| (*s - expected).abs() < 1e-4));
    }

    #[test]
    fn direct_slot_is_silenced_with_the_monitor_master() {
        let mut preset = Preset::default();
        preset.master.monitor_muted = true;
        let mut engine = engine(&preset);
        engine.prepare(64);
        let mut out = MixAccumulator::new(64, 2);
        out.set_direct_outputs(1);

        // Let the 10 ms ramp settle on the muted target.
        for _ in 0..3 {
            out.clear();
            let mut input = vec![0.5f32; 128];
            engine.process_routed(BusId(0), &mut input, &mut out, Some(0));
            engine.finish(&mut out);
        }

        assert!(
            out.direct[0].iter().all(|s| s.abs() < 1e-6),
            "panic mutes a direct bus through the monitor master"
        );
    }

    #[test]
    fn missing_direct_slot_keeps_the_bus_in_the_monitor_mix() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        engine.prepare(2);
        let mut out = MixAccumulator::new(2, 2);

        let mut input = vec![0.5f32; 4];
        engine.process_routed(BusId(0), &mut input, &mut out, Some(3));

        assert!(out.monitor.iter().any(|s| *s != 0.0));
    }

    #[test]
    fn hear_stream_taps_stream_mix_into_monitor() {
        // Bus 0 feeds Monitor only, bus 1 feeds Stream only: the mixes are
        // distinguishable, so the tap is observable sample-exactly.
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().sends.stream = Send::disabled();
        preset.bus_mut(BusId(1)).unwrap().sends.monitor = Send::disabled();
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut sender = engine.take_control_sender().unwrap();

        let mut out = MixAccumulator::new(4, 2);
        let mut a = vec![0.1f32; 8];
        let mut b = vec![0.4f32; 8];
        engine.process(BusId(0), &mut a, &mut out);
        engine.process(BusId(1), &mut b, &mut out);

        sender
            .send(Control::SetHearStream { enabled: true })
            .unwrap();
        engine.drain_controls();
        engine.finish(&mut out);
        assert!(
            out.monitor.iter().all(|s| (*s - 0.4).abs() < 1e-6),
            "monitor must carry the stream mix while hearing the stream"
        );

        sender
            .send(Control::SetHearStream { enabled: false })
            .unwrap();
        engine.drain_controls();
        out.clear();
        let mut a = vec![0.1f32; 8];
        let mut b = vec![0.4f32; 8];
        engine.process(BusId(0), &mut a, &mut out);
        engine.process(BusId(1), &mut b, &mut out);
        engine.finish(&mut out);
        assert!(
            out.monitor.iter().all(|s| (*s - 0.1).abs() < 1e-6),
            "monitor master resumes after the tap turns off"
        );
    }

    #[test]
    fn hear_stream_disable_restores_changed_monitor_master_smoothly() {
        let preset = Preset::default();
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut sender = engine.take_control_sender().unwrap();
        let mut out = MixAccumulator::new(4, 2);

        sender
            .send(Control::SetHearStream { enabled: true })
            .unwrap();
        // While the tap is on, a monitor-master change is stored, not heard.
        sender
            .send(Control::SetMaster {
                master: Master {
                    monitor_gain_db: -6.0,
                    ..Master::default()
                },
            })
            .unwrap();
        engine.drain_controls();

        let mut input = vec![0.25f32; 8];
        engine.process(BusId(0), &mut input, &mut out);
        engine.finish(&mut out);
        let heard = out.monitor[0];
        assert!(
            (heard - 0.25).abs() < 1e-6,
            "tap carries unmastered monitor"
        );

        sender
            .send(Control::SetHearStream { enabled: false })
            .unwrap();
        engine.drain_controls();
        // Converge the 10 ms master ramp: 480 frames at 4 frames/block.
        for _ in 0..200 {
            out.clear();
            let mut input = vec![0.25f32; 8];
            engine.process(BusId(0), &mut input, &mut out);
            engine.finish(&mut out);
        }
        let expected = 0.25 * l3o_core::db_to_linear(-6.0);
        assert!(
            (out.monitor[0] - expected).abs() < 1e-3,
            "stored monitor master applies (smoothed) after disable: {}",
            out.monitor[0]
        );
    }

    #[test]
    fn apply_preset_replaces_gains_master_and_chains() {
        let mut preset = Preset::default();
        preset.bus_mut(BusId(0)).unwrap().effects = Vec::new();
        let mut engine = engine(&preset);
        engine.prepare(4);
        let mut sender = engine.take_control_sender().unwrap();

        let mut loaded = Preset::default();
        loaded.bus_mut(BusId(0)).unwrap().gain_db = -12.0;
        loaded.bus_mut(BusId(0)).unwrap().effects = l3o_core::mic_chain();
        sender
            .send(Control::ApplyPreset {
                preset: loaded.clone(),
            })
            .unwrap();
        // Bypass keeps the gain assertion independent of the chain's
        // dynamics (a gate/compressor reshapes a DC probe unpredictably).
        sender
            .send(Control::SetChainBypass {
                id: BusId(0),
                bypassed: true,
            })
            .unwrap();
        engine.drain_controls();

        assert_eq!(
            engine.chain_latency_frames(),
            vec![
                (BusId(0), engine_latency_of(&loaded)),
                (BusId(1), 0),
                (BusId(2), 0),
                (BusId(3), 0),
                (BusId(4), engine_latency_of(&loaded)),
                (BusId(5), 0),
            ]
        );

        let mut out = MixAccumulator::new(4, 2);
        for _ in 0..200 {
            out.clear();
            let mut input = vec![0.5f32; 8];
            engine.process(BusId(0), &mut input, &mut out);
            engine.finish(&mut out);
        }
        let expected = 0.5 * l3o_core::db_to_linear(-12.0);
        assert!(
            (out.monitor[0] - expected).abs() < 1e-3,
            "applied preset gain converged to {expected}, got {}",
            out.monitor[0]
        );
    }

    fn engine_latency_of(preset: &Preset) -> usize {
        // The mic chain's total latency as the engine would report it.
        let mut e = Engine::new(preset, SR, 2).unwrap();
        e.prepare(4);
        e.chain_latency_frames()[0].1
    }
}
