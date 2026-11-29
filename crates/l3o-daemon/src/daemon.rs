//! Daemon state: owns the engine lifecycle, configuration, preset storage,
//! and the streamer-mode flags (panic, hear-stream). Answers control
//! requests; every mutation goes through one method so state can never be
//! observed mid-transition.

use l3o_core::{BusId, Master, Preset};
use l3o_engine::{Control, ControlSender, Engine};
use l3o_io::DeviceRun;

use crate::config::{Config, DataDirs};
use crate::ipc::{
    EngineState, ErrorCode, ErrorReport, Request, ResultBody, StatusReport, validate_gain_db,
};
use crate::presets::PresetStore;

/// Everything the daemon owns. Lives behind a mutex; request handling is
/// sequential per request, so the engine state can never be observed
/// mid-transition.
pub struct Daemon {
    run: Option<DeviceRun>,
    sender: Option<ControlSender>,
    failed: bool,
    block_frames: usize,
    dirs: DataDirs,
    config: Config,
    store: PresetStore,
    current_preset: Preset,
    /// Sticky global-panic flag. While set, every audio-mutating request is
    /// rejected with [`ErrorCode::Panicked`]; only `PanicClear` lifts it.
    panicked: bool,
    hear_stream: bool,
    /// Last master the client asked for (or a loaded preset carried). Panic
    /// mutes on top of it; `PanicClear` re-sends it verbatim.
    last_master: Master,
    /// Identity tag of this daemon instance, stamped on the PipeWire sinks it
    /// creates so a later instance can tell its own leftovers apart.
    instance: String,
    /// Buses whose audio arrives through an L3O sink (`L3O Game`, …), as
    /// `(bus id, sink name)`. Empty when PipeWire is not available.
    bus_sinks: Vec<(BusId, String)>,
    /// Global id of the `L3O Stream` sink, target of the audience playback.
    #[cfg(target_os = "linux")]
    stream_sink_id: Option<u32>,
    /// Owns the per-bus PipeWire sinks and the client connection behind them.
    /// Dropping it disconnects this client, which removes the sinks (they are
    /// not lingered), so stopping `l3od` cleans up after itself.
    #[cfg(target_os = "linux")]
    pipewire: Option<l3o_pw::PwSession>,
}

impl Daemon {
    /// Test-friendly daemon: isolated temp dirs, defaults everywhere, nothing
    /// touches the user's real configuration.
    pub fn new(block_frames: usize) -> Self {
        let dirs = DataDirs::temp("daemon");
        Self::build(block_frames, dirs)
    }

    /// The production daemon: loads config from `dirs` (falling back to
    /// defaults when the file is missing or malformed), honors an optional
    /// command-line block-size override.
    pub fn load(block_frames_override: Option<usize>, dirs: DataDirs) -> Self {
        let config = match Config::load(&dirs.config_path()) {
            Ok(config) => config,
            Err(err) => {
                tracing::warn!(%err, "config load failed; running on defaults");
                Config::default()
            }
        };
        let block_frames = block_frames_override.unwrap_or(config.block_frames as usize);
        Self::build_with_config(block_frames, dirs, config)
    }

    fn build(block_frames: usize, dirs: DataDirs) -> Self {
        Self::build_with_config(block_frames, dirs, Config::default())
    }

    fn build_with_config(block_frames: usize, dirs: DataDirs, config: Config) -> Self {
        let store = PresetStore::new(&dirs);
        let current_preset = Preset::default();
        let last_master = current_preset.master;
        let instance = format!(
            "l3od-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default()
        );
        Self {
            run: None,
            sender: None,
            failed: false,
            block_frames,
            dirs,
            config,
            store,
            current_preset,
            panicked: false,
            hear_stream: false,
            last_master,
            instance,
            bus_sinks: Vec::new(),
            #[cfg(target_os = "linux")]
            stream_sink_id: None,
            #[cfg(target_os = "linux")]
            pipewire: None,
        }
    }

    /// Creates the per-bus PipeWire sinks (`L3O Game`, `L3O Chat`, …) so
    /// applications can pick them as their output device.
    ///
    /// Deliberately tolerant: without a PipeWire daemon the mixer still runs
    /// (system audio arrives through flexaudio's loopback), it just has no
    /// per-bus devices to route apps into.
    #[cfg(target_os = "linux")]
    pub fn start_pipewire(&mut self) {
        let session = match l3o_pw::PwSession::connect() {
            Ok(session) => session,
            Err(l3o_pw::PwError::Unavailable) => {
                tracing::info!("pipewire is not running; per-bus sinks are unavailable");
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "cannot reach pipewire; per-bus sinks are unavailable");
                return;
            }
        };

        match session.ensure_sinks(&self.instance) {
            Ok(sinks) => {
                let names: Vec<&str> = sinks.iter().map(|sink| sink.name.as_str()).collect();
                tracing::info!(count = sinks.len(), sinks = ?names, "bus sinks ready");
                // Only the buses without another capture source become sink
                // captures: Mic (4) comes from the microphone and System (5)
                // from the default output's loopback.
                self.bus_sinks = sinks
                    .iter()
                    .filter_map(|sink| match sink.target {
                        l3o_pw::BusTarget::Bus(bus) if bus < 4 => {
                            Some((BusId(u32::from(bus)), sink.name.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                self.stream_sink_id = sinks
                    .iter()
                    .find(|sink| sink.target == l3o_pw::BusTarget::Stream)
                    .map(|sink| sink.node_id);
                self.pipewire = Some(session);
            }
            Err(error) => {
                tracing::warn!(%error, "cannot create the per-bus pipewire sinks");
            }
        }
    }

    pub fn status(&self) -> StatusReport {
        let engine = if self.run.is_some() {
            EngineState::Running
        } else if self.failed {
            EngineState::Failed
        } else {
            EngineState::Stopped
        };
        let mut report = StatusReport::bare(engine);
        report.panicked = self.panicked;
        report.hear_stream = self.hear_stream;
        // The daemon mirrors every successful mutating request into the
        // preset, so this is exactly what the engine was told to do.
        report.buses = self.current_preset.buses.clone();
        report.master = self.last_master;
        if let Some(run) = &self.run {
            report.stats = Some(run.stats());
            report.sources = Some(run.source_snapshots());
            report.engine_latency_ms = Some(run.engine_latency_ms());
        }
        report
    }

    /// Current meter payload for subscribed connections.
    pub fn meters(&self) -> (Vec<l3o_io::SourceSnapshot>, l3o_io::RenderStatsSnapshot) {
        match &self.run {
            Some(run) => (run.source_snapshots(), run.stats()),
            None => (Vec::new(), Default::default()),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Handles one validated request. Never panics; errors are client-safe.
    pub fn handle(
        &mut self,
        request: Request,
    ) -> Result<(StatusReport, Option<ResultBody>), ErrorReport> {
        match request {
            Request::Ping | Request::Status => Ok((self.status(), None)),
            Request::EngineStart => self.start_engine(),
            Request::EngineStop => {
                self.stop_engine();
                Ok((self.status(), None))
            }
            Request::SetBusGain { id, gain_db, muted } => {
                self.gate_panic()?;
                if !validate_gain_db(gain_db) {
                    return Err(err(ErrorCode::InvalidParameter, "gain out of range"));
                }
                self.known_bus(id)?;
                let status = self.send(Control::SetBusGain {
                    id: BusId(id),
                    gain_db,
                    muted,
                })?;
                self.mirror(|p| {
                    let bus = p.bus_mut(BusId(id)).expect("checked above");
                    bus.gain_db = gain_db;
                    bus.muted = muted;
                });
                Ok((status, None))
            }
            Request::SetBusSend { id, mix, send } => {
                self.gate_panic()?;
                if !validate_gain_db(send.gain_db) {
                    return Err(err(ErrorCode::InvalidParameter, "send gain out of range"));
                }
                self.known_bus(id)?;
                let status = self.send(Control::SetBusSend {
                    id: BusId(id),
                    mix,
                    send,
                })?;
                self.mirror(|p| {
                    *p.bus_mut(BusId(id))
                        .expect("checked above")
                        .sends
                        .send_mut(mix) = send;
                });
                Ok((status, None))
            }
            Request::SetMaster { master } => {
                self.gate_panic()?;
                if !validate_gain_db(master.monitor_gain_db)
                    || !validate_gain_db(master.stream_gain_db)
                {
                    return Err(err(ErrorCode::InvalidParameter, "master gain out of range"));
                }
                self.last_master = master;
                self.send(Control::SetMaster { master }).map(|s| (s, None))
            }
            Request::SetChainBypass { id, bypassed } => {
                self.gate_panic()?;
                self.known_bus(id)?;
                let status = self.send(Control::SetChainBypass {
                    id: BusId(id),
                    bypassed,
                })?;
                self.mirror(|p| {
                    p.bus_mut(BusId(id)).expect("checked above").chain_bypassed = bypassed;
                });
                Ok((status, None))
            }
            Request::SetEffectBypass {
                id,
                index,
                bypassed,
            } => {
                self.gate_panic()?;
                self.known_bus(id)?;
                self.send(Control::SetEffectBypass {
                    id: BusId(id),
                    index,
                    bypassed,
                })
                .map(|s| (s, None))
            }
            Request::ReorderChain { id, order } => {
                self.gate_panic()?;
                self.known_bus(id)?;
                let status = self.send(Control::ReorderChain {
                    id: BusId(id),
                    order: order.clone(),
                })?;
                // `order[i]` is the old slot index now running at position i
                // (same convention as `l3o_dsp::Chain::reorder`).
                self.mirror(|p| {
                    let bus = p.bus_mut(BusId(id)).expect("checked above");
                    if order.len() == bus.effects.len() {
                        let old = std::mem::take(&mut bus.effects);
                        bus.effects = order.iter().map(|&i| old[i as usize].clone()).collect();
                    }
                });
                Ok((status, None))
            }
            Request::ResetChain { id } => {
                self.gate_panic()?;
                self.known_bus(id)?;
                self.send(Control::ResetChain { id: BusId(id) })
                    .map(|s| (s, None))
            }
            Request::LoadPreset { name } => self.load_preset(&name),
            Request::SavePreset { name, preset } => self.save_preset(&name, &preset),
            Request::RemovePreset { name } => {
                self.store
                    .remove(&name)
                    .map_err(|e| err(ErrorCode::InvalidParameter, e.to_string()))?;
                Ok((
                    self.status(),
                    Some(ResultBody::PresetList {
                        names: self.preset_names()?,
                    }),
                ))
            }
            Request::ListPresets => Ok((
                self.status(),
                Some(ResultBody::PresetList {
                    names: self.preset_names()?,
                }),
            )),
            Request::GetConfig => Ok((
                self.status(),
                Some(ResultBody::Config {
                    config: self.config.clone(),
                }),
            )),
            Request::ListOutputDevices => Ok((
                self.status(),
                Some(ResultBody::OutputDevices {
                    devices: l3o_io::list_output_devices().map_err(|e| {
                        err(
                            ErrorCode::Internal,
                            format!("cannot list output devices: {e}"),
                        )
                    })?,
                }),
            )),
            Request::SetBusOutput { id, device } => self.set_bus_output(id, device),
            Request::SetConfig { patch } => {
                let capture_changed = patch
                    .system_capture
                    .is_some_and(|value| value != self.config.system_capture)
                    || patch
                        .mic_output
                        .is_some_and(|value| value != self.config.mic_output);
                self.config
                    .apply_patch(patch)
                    .map_err(|e| err(ErrorCode::InvalidParameter, e.to_string()))?;
                self.block_frames = self.config.block_frames as usize;
                if let Err(e) = self.config.save(&self.dirs.config_path()) {
                    return Err(err(
                        ErrorCode::Internal,
                        format!("config applied but could not be saved: {e}"),
                    ));
                }
                // Capture sources and the virtual mic are opened at engine
                // start, so a running engine must be restarted to apply them.
                if capture_changed && self.run.is_some() {
                    self.stop_engine();
                    self.start_engine()?;
                }
                // Echo the applied config so clients reflect theme/language
                // changes without a second round trip.
                Ok((
                    self.status(),
                    Some(ResultBody::Config {
                        config: self.config.clone(),
                    }),
                ))
            }
            Request::Subscribe { .. } => Err(err(
                ErrorCode::MalformedRequest,
                "subscribe is handled by the server, not the daemon",
            )),
            Request::Panic => {
                self.panicked = true;
                if self.sender.is_some() {
                    let master = Master {
                        monitor_muted: true,
                        stream_muted: true,
                        ..self.last_master
                    };
                    self.send(Control::SetMaster { master })?;
                }
                Ok((self.status(), None))
            }
            Request::PanicClear => {
                self.panicked = false;
                if self.sender.is_some() {
                    self.send(Control::SetMaster {
                        master: self.last_master,
                    })?;
                }
                Ok((self.status(), None))
            }
            Request::HearStream { enabled } => {
                self.gate_panic()?;
                self.hear_stream = enabled;
                self.send(Control::SetHearStream { enabled })
                    .map(|s| (s, None))
            }
            // The server replies and exits the process; this arm only keeps the
            // match total and leaves the daemon in a stopped state even if it
            // is ever reached on its own (tests, embedded use).
            Request::Shutdown => {
                self.stop_engine();
                Ok((self.status(), None))
            }
        }
    }

    fn start_engine(&mut self) -> Result<(StatusReport, Option<ResultBody>), ErrorReport> {
        if self.run.is_some() {
            return Err(err(ErrorCode::EngineAlreadyRunning, "engine is running"));
        }
        self.failed = false;
        let mut engine = Engine::new(&self.current_preset, l3o_core::CANONICAL_SAMPLE_RATE, 2)
            .map_err(|e| err(ErrorCode::EngineStartFailed, e.to_string()))?;
        let mut sender = engine
            .take_control_sender()
            .expect("fresh engine has a control sender");
        // A fresh engine starts from the preset's master; re-assert panic if
        // it is active so a start can never unmute a panicked system.
        if self.panicked {
            sender
                .send(Control::SetMaster {
                    master: Master {
                        monitor_muted: true,
                        stream_muted: true,
                        ..self.last_master
                    },
                })
                .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        }
        if self.hear_stream {
            sender
                .send(Control::SetHearStream { enabled: true })
                .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        }
        let bus_outputs: Vec<l3o_io::BusOutput> = self
            .current_preset
            .buses
            .iter()
            .filter_map(|bus| {
                bus.output.as_ref().map(|device| l3o_io::BusOutput {
                    bus: bus.id,
                    device: device.clone(),
                })
            })
            .collect();
        // External taps: the audience mix and the processed mic leave the
        // engine through preallocated rings that the PipeWire streams drain.
        #[allow(unused_mut)]
        let mut taps = l3o_io::Taps::default();
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.pipewire {
            let capacity = self.block_frames * 2 * 256;
            if self.stream_sink_id.is_some() {
                let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);
                match session.stream_out(consumer) {
                    Ok(()) => taps.stream = Some(producer),
                    Err(error) => tracing::warn!(%error, "cannot start the L3O Stream playback"),
                }
            }
            if self.config.mic_output {
                let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);
                match session.mic_out(consumer) {
                    Ok(()) => taps.mic = Some(producer),
                    Err(error) => tracing::warn!(%error, "cannot start the L3O Microphone"),
                }
            } else {
                // The device must disappear, not linger silent.
                let _ = session.mic_off();
            }
        }
        match l3o_io::start_device_run(
            self.config.input_device.clone(),
            None,
            self.config.output_device.clone(),
            bus_outputs,
            self.bus_sinks.clone(),
            engine,
            self.block_frames,
            self.config.system_capture,
            taps,
        ) {
            Ok(run) => {
                self.run = Some(run);
                self.sender = Some(sender);
                Ok((self.status(), None))
            }
            Err(e) => {
                self.failed = true;
                Err(err(
                    ErrorCode::EngineStartFailed,
                    format!("audio devices unavailable: {e}"),
                ))
            }
        }
    }

    fn stop_engine(&mut self) {
        self.sender = None;
        self.run = None;
        self.failed = false;
    }

    /// Last stop before the process exits: joins the audio threads and removes
    /// the per-bus sinks instead of relying on the PipeWire client disconnect.
    ///
    /// Used by the IPC `Shutdown` handler. Safe to call at any engine state.
    pub fn shutdown(&mut self) {
        self.sender = None;
        if let Some(run) = self.run.take() {
            run.stop();
        }
        #[cfg(target_os = "linux")]
        if let Some(session) = self.pipewire.take() {
            match session.cleanup(&self.instance) {
                Ok(count) => tracing::info!(count, "bus sinks removed"),
                Err(error) => tracing::warn!(%error, "cannot remove the bus sinks"),
            }
        }
        self.bus_sinks.clear();
        self.failed = false;
    }

    /// Routes one bus to its own physical output (`None` = the Monitor mix).
    ///
    /// Device routing is not an engine control: devices are opened when the
    /// engine starts, so a running engine is restarted (a short audio gap)
    /// instead of silently keeping the old routing.
    fn set_bus_output(
        &mut self,
        id: u32,
        device: Option<String>,
    ) -> Result<(StatusReport, Option<ResultBody>), ErrorReport> {
        self.gate_panic()?;
        self.known_bus(id)?;

        let device = device
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());

        let previous = self
            .current_preset
            .bus(BusId(id))
            .and_then(|b| b.output.clone());
        {
            let bus = self
                .current_preset
                .bus_mut(BusId(id))
                .expect("checked above");
            bus.output = device;
        }
        // Reuse the preset rules (bounded, non-blank, no control characters)
        // and roll back on rejection so a bad name changes nothing.
        if let Err(rejected) = self.current_preset.validate() {
            self.current_preset
                .bus_mut(BusId(id))
                .expect("checked above")
                .output = previous;
            return Err(err(ErrorCode::InvalidParameter, rejected.to_string()));
        }

        if self.run.is_some() {
            self.stop_engine();
            return self.start_engine();
        }
        Ok((self.status(), None))
    }

    fn load_preset(
        &mut self,
        name: &str,
    ) -> Result<(StatusReport, Option<ResultBody>), ErrorReport> {
        self.gate_panic()?;
        let preset = self
            .store
            .load(name)
            .map_err(|e| err(ErrorCode::InvalidParameter, e.to_string()))?;
        // Apply to a running engine first; commit local state only when the
        // handoff succeeded so a rejected request changes nothing.
        if self.sender.is_some() {
            self.send(Control::ApplyPreset {
                preset: preset.clone(),
            })?;
        }
        self.current_preset = preset.clone();
        self.last_master = preset.master;
        Ok((self.status(), None))
    }

    fn save_preset(
        &mut self,
        name: &str,
        preset: &Preset,
    ) -> Result<(StatusReport, Option<ResultBody>), ErrorReport> {
        self.store
            .save_overwrite(name, preset)
            .map_err(|e| err(ErrorCode::InvalidParameter, e.to_string()))?;
        Ok((
            self.status(),
            Some(ResultBody::PresetList {
                names: self.preset_names()?,
            }),
        ))
    }

    fn preset_names(&self) -> Result<Vec<String>, ErrorReport> {
        self.store
            .list()
            .map_err(|e| err(ErrorCode::Internal, format!("cannot list presets: {e}")))
    }

    fn send(&mut self, control: Control) -> Result<StatusReport, ErrorReport> {
        let Some(sender) = self.sender.as_mut() else {
            return Err(err(ErrorCode::EngineNotRunning, "engine is not running"));
        };
        match sender.send(control) {
            Ok(()) => Ok(self.status()),
            Err(l3o_engine::ControlError::QueueFull) => {
                Err(err(ErrorCode::Internal, "control queue is full; retry"))
            }
            Err(l3o_engine::ControlError::Invalid(msg)) => {
                Err(err(ErrorCode::InvalidParameter, msg))
            }
        }
    }

    fn gate_panic(&self) -> Result<(), ErrorReport> {
        if self.panicked {
            return Err(err(
                ErrorCode::Panicked,
                "global panic is active; send PanicClear first",
            ));
        }
        Ok(())
    }

    fn known_bus(&self, id: u32) -> Result<(), ErrorReport> {
        if self.current_preset.bus(BusId(id)).is_none() {
            return Err(err(
                ErrorCode::InvalidParameter,
                format!("unknown bus id {id}"),
            ));
        }
        Ok(())
    }

    /// Mirrors a successful engine mutation into the preset, keeping
    /// `StatusReport.buses` exactly descriptive of engine state. Call only
    /// after the corresponding control handoff succeeded.
    fn mirror(&mut self, f: impl FnOnce(&mut Preset)) {
        f(&mut self.current_preset);
    }
}

fn err(code: ErrorCode, message: impl Into<String>) -> ErrorReport {
    ErrorReport {
        code,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigPatch;
    use crate::ipc::PROTOCOL_VERSION;

    fn daemon() -> Daemon {
        Daemon::new(128)
    }

    fn ok_status(result: Result<(StatusReport, Option<ResultBody>), ErrorReport>) -> StatusReport {
        result.unwrap().0
    }

    #[test]
    fn starts_stopped_and_reports_status() {
        let d = daemon();
        let status = d.status();
        assert_eq!(status.engine, EngineState::Stopped);
        assert_eq!(status.protocol_version, PROTOCOL_VERSION);
        assert!(!status.panicked);
        assert!(!status.hear_stream);
    }

    #[test]
    fn rejects_controls_when_stopped() {
        let mut d = daemon();
        let result = d.handle(Request::SetBusGain {
            id: 0,
            gain_db: -3.0,
            muted: false,
        });
        assert!(matches!(
            result,
            Err(ErrorReport {
                code: ErrorCode::EngineNotRunning,
                ..
            })
        ));
    }

    #[test]
    fn rejects_invalid_gains_without_touching_state() {
        let mut d = daemon();
        for bad in [f32::NAN, 500.0, f32::NEG_INFINITY] {
            let result = d.handle(Request::SetBusGain {
                id: 0,
                gain_db: bad,
                muted: false,
            });
            assert!(matches!(
                result,
                Err(ErrorReport {
                    code: ErrorCode::InvalidParameter,
                    ..
                })
            ));
        }
        assert_eq!(d.status().engine, EngineState::Stopped);
    }

    #[test]
    fn rejects_unknown_bus_ids() {
        let mut d = daemon();
        let result = d.handle(Request::SetBusGain {
            id: 42,
            gain_db: 0.0,
            muted: false,
        });
        assert!(matches!(
            result,
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));
    }

    #[test]
    fn stop_when_stopped_is_a_clean_noop() {
        let mut d = daemon();
        let status = ok_status(d.handle(Request::EngineStop));
        assert_eq!(status.engine, EngineState::Stopped);
    }

    #[test]
    fn panic_is_sticky_and_blocks_mutations_until_cleared() {
        let mut d = daemon();
        // Not running: flag sets without a control send.
        let status = ok_status(d.handle(Request::Panic));
        assert!(status.panicked);

        for request in [
            Request::SetBusGain {
                id: 0,
                gain_db: -3.0,
                muted: false,
            },
            Request::SetMaster {
                master: Master::default(),
            },
            Request::HearStream { enabled: true },
            Request::LoadPreset {
                name: "Default".into(),
            },
        ] {
            assert!(matches!(
                d.handle(request),
                Err(ErrorReport {
                    code: ErrorCode::Panicked,
                    ..
                })
            ));
        }
        // Non-mutating requests still work.
        assert!(d.handle(Request::Status).is_ok());

        let status = ok_status(d.handle(Request::PanicClear));
        assert!(!status.panicked);
        // Mutations flow again (engine still stopped: EngineNotRunning proves
        // the panic gate lifted).
        assert!(matches!(
            d.handle(Request::SetBusGain {
                id: 0,
                gain_db: -1.0,
                muted: true,
            }),
            Err(ErrorReport {
                code: ErrorCode::EngineNotRunning,
                ..
            })
        ));
    }

    #[test]
    fn panic_tracks_last_master_for_clear() {
        let mut d = daemon();
        d.last_master = Master {
            monitor_gain_db: -6.0,
            stream_gain_db: -12.0,
            monitor_muted: false,
            stream_muted: false,
        };
        let _ = d.handle(Request::Panic);
        assert!(d.status().panicked);
        let _ = d.handle(Request::PanicClear);
        // last_master is untouched by panic: clear can restore it verbatim.
        assert_eq!(d.last_master.monitor_gain_db, -6.0);
        assert_eq!(d.last_master.stream_gain_db, -12.0);
    }

    #[test]
    fn hear_stream_flag_flows_to_status() {
        let mut d = daemon();
        // Engine not running: the send fails, but the flag is sticky state
        // that a later engine start must honor (covered in start_engine).
        let result = d.handle(Request::HearStream { enabled: true });
        assert!(matches!(
            result,
            Err(ErrorReport {
                code: ErrorCode::EngineNotRunning,
                ..
            })
        ));
        assert!(d.status().hear_stream, "flag commits for the next start");
    }

    #[test]
    fn preset_save_list_load_round_trip() {
        let mut d = daemon();
        let mut preset = Preset::default();
        preset.bus_mut(BusId(1)).unwrap().gain_db = -9.0;
        let (_, result) = d
            .handle(Request::SavePreset {
                name: "stream".into(),
                preset: preset.clone(),
            })
            .unwrap();
        let ResultBody::PresetList { names } = result.unwrap() else {
            panic!("expected PresetList");
        };
        assert_eq!(names, vec!["stream".to_string()]);

        let (_, result) = d.handle(Request::ListPresets).unwrap();
        let ResultBody::PresetList { names } = result.unwrap() else {
            panic!("expected PresetList");
        };
        assert_eq!(names, vec!["stream".to_string()]);

        ok_status(d.handle(Request::LoadPreset {
            name: "stream".into(),
        }));
        assert_eq!(d.current_preset.bus(BusId(1)).unwrap().gain_db, -9.0);
        assert_eq!(d.last_master, preset.master);

        assert!(matches!(
            d.handle(Request::LoadPreset {
                name: "missing".into()
            }),
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));

        // Removal echoes the remaining list too, so clients never show a
        // preset that no longer exists on disk.
        let (_, result) = d
            .handle(Request::RemovePreset {
                name: "stream".into(),
            })
            .unwrap();
        let ResultBody::PresetList { names } = result.unwrap() else {
            panic!("expected PresetList");
        };
        assert!(names.is_empty());
    }

    #[test]
    fn invalid_preset_name_is_rejected() {
        let mut d = daemon();
        assert!(matches!(
            d.handle(Request::SavePreset {
                name: "../evil".into(),
                preset: Preset::default(),
            }),
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));
    }

    #[test]
    fn set_bus_output_routes_and_validates() {
        let mut d = daemon();
        let status = ok_status(d.handle(Request::SetBusOutput {
            id: 0,
            device: Some("  Analog Output - Razer  ".into()),
        }));
        assert_eq!(
            status.buses[0].output.as_deref(),
            Some("Analog Output - Razer"),
            "names are trimmed and echoed in the status"
        );
        assert_eq!(
            d.current_preset.bus(BusId(0)).unwrap().output.as_deref(),
            Some("Analog Output - Razer")
        );

        // Back to the Monitor mix.
        let status = ok_status(d.handle(Request::SetBusOutput {
            id: 0,
            device: None,
        }));
        assert_eq!(status.buses[0].output, None);

        // Unknown bus and unusable names change nothing.
        assert!(matches!(
            d.handle(Request::SetBusOutput {
                id: 99,
                device: Some("Razer".into()),
            }),
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));
        let before = d.current_preset.clone();
        assert!(matches!(
            d.handle(Request::SetBusOutput {
                id: 1,
                device: Some("bad\u{7}name".into()),
            }),
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));
        assert_eq!(d.current_preset, before);
    }

    #[test]
    fn set_bus_output_is_rejected_while_panicked() {
        let mut d = daemon();
        d.panicked = true;
        assert!(matches!(
            d.handle(Request::SetBusOutput {
                id: 0,
                device: None,
            }),
            Err(ErrorReport {
                code: ErrorCode::Panicked,
                ..
            })
        ));
    }

    #[test]
    fn get_config_returns_defaults_and_set_config_persists() {
        let mut d = daemon();
        let (_, result) = d.handle(Request::GetConfig).unwrap();
        let ResultBody::Config { config } = result.unwrap() else {
            panic!("expected Config");
        };
        assert_eq!(config, Config::default());

        let (_, result) = d
            .handle(Request::SetConfig {
                patch: ConfigPatch {
                    language: Some("es".into()),
                    block_frames: Some(256),
                    ..ConfigPatch::default()
                },
            })
            .unwrap();
        // The applied config is echoed back, so clients can reflect the new
        // theme/language immediately.
        let ResultBody::Config { config } = result.unwrap() else {
            panic!("expected Config");
        };
        assert_eq!(config.language, "es");
        assert_eq!(config.block_frames, 256);
        assert_eq!(d.block_frames, 256);
        // Written to the daemon's (temp) config path and reloadable.
        let reloaded = Config::load(&d.dirs.config_path()).unwrap();
        assert_eq!(reloaded.language, "es");
        assert_eq!(reloaded.block_frames, 256);

        // A rejected patch changes nothing on disk or in memory.
        let before = d.config.clone();
        assert!(matches!(
            d.handle(Request::SetConfig {
                patch: ConfigPatch {
                    language: Some("de".into()),
                    ..ConfigPatch::default()
                },
            }),
            Err(ErrorReport {
                code: ErrorCode::InvalidParameter,
                ..
            })
        ));
        assert_eq!(d.config, before);
    }

    #[test]
    fn load_uses_config_defaults_when_file_is_missing() {
        let dirs = DataDirs::temp("load-defaults");
        let d = Daemon::load(None, dirs);
        assert_eq!(d.block_frames, 128);
        assert_eq!(d.config, Config::default());
    }

    #[test]
    fn block_frames_override_wins_over_config() {
        let dirs = DataDirs::temp("override");
        std::fs::create_dir_all(&dirs.root).unwrap();
        std::fs::write(
            dirs.config_path(),
            "schema_version = 1\nblock_frames = 256\nlanguage = \"en\"\nmeter_push_rate_hz = 30\n",
        )
        .unwrap();
        let d = Daemon::load(Some(128), dirs);
        assert_eq!(d.block_frames, 128);
        let d2_dirs = DataDirs::temp("override2");
        std::fs::create_dir_all(&d2_dirs.root).unwrap();
        std::fs::write(
            d2_dirs.config_path(),
            "schema_version = 1\nblock_frames = 256\nlanguage = \"en\"\nmeter_push_rate_hz = 30\n",
        )
        .unwrap();
        let d2 = Daemon::load(None, d2_dirs);
        assert_eq!(d2.block_frames, 256);
    }

    #[test]
    fn load_preset_updates_status_buses() {
        let mut d = daemon();
        let mut preset = Preset::default();
        preset.bus_mut(BusId(2)).unwrap().gain_db = -4.0;
        preset.bus_mut(BusId(2)).unwrap().name = "Music".into();
        preset.bus_mut(BusId(2)).unwrap().sends.stream.enabled = false;
        ok_status(d.handle(Request::SavePreset {
            name: "live".into(),
            preset: preset.clone(),
        }));
        ok_status(d.handle(Request::LoadPreset {
            name: "live".into(),
        }));

        let status = d.status();
        assert_eq!(status.buses.len(), 6);
        let bus = &status.buses[2];
        assert_eq!(bus.name, "Music");
        assert_eq!(bus.gain_db, -4.0);
        assert!(!bus.sends.stream.enabled);
        assert_eq!(status.master, preset.master);
    }

    // EngineStart on hardware-less CI returns EngineStartFailed and moves the
    // state to Failed; covered by the ipc integration test against a real
    // socket rather than unit-tested here.
}
