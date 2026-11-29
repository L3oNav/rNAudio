//! The GUI's view model: pure state plus transitions, with no GUI toolkit
//! and no sockets, so every behavior here is unit-testable. The iced layer
//! renders this state and forwards user intents as IPC requests; daemon
//! responses and pushes come back as [`Event`]s.

use l3o_core::{Bus, Master};
use l3o_daemon::config::Config;
use l3o_daemon::ipc::{EngineState, ErrorReport, PushBody, ResultBody, StatusReport};

/// Which panel the main area shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Mixer,
    Rack,
    Presets,
    Settings,
}

/// Connection health, rendered as the top-bar indicator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
    Unavailable,
}

/// Anything the background threads deliver to the UI thread.
#[derive(Debug, Clone)]
pub enum Event {
    /// Initial snapshot right after (re)connect.
    Connected(StatusReport),
    /// A control request failed.
    RequestFailed(ErrorReport),
    Status(StatusReport),
    Push(PushBody),
    PresetNames(Vec<String>),
    ConfigLoaded(Config),
    /// Physical output devices reported by the daemon (settings menu).
    OutputDevices(Vec<l3o_io::OutputDeviceInfo>),
    ConnectionLost,
}

/// Keyboard shortcuts for primary workflows (accessibility). The mapping is
/// pure so it is unit-testable; the iced layer translates keyboard events
/// into these. iced only delivers key presses no widget consumed, so typing
/// in a text field never triggers a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Tab(Tab),
    ToggleHearStream,
    TogglePanic,
}

/// Maps a key name (case-insensitive) + Ctrl modifier to a shortcut.
/// Digits switch tabs; Ctrl+H toggles hear-the-stream; Ctrl+P toggles
/// global panic (PanicClear when panicked, Panic otherwise).
pub fn shortcut_for(key: &str, ctrl: bool) -> Option<Shortcut> {
    let key = key.to_ascii_lowercase();
    if ctrl {
        match key.as_str() {
            "h" => Some(Shortcut::ToggleHearStream),
            "p" => Some(Shortcut::TogglePanic),
            _ => None,
        }
    } else {
        match key.as_str() {
            "1" => Some(Shortcut::Tab(Tab::Mixer)),
            "2" => Some(Shortcut::Tab(Tab::Rack)),
            "3" => Some(Shortcut::Tab(Tab::Presets)),
            "4" => Some(Shortcut::Tab(Tab::Settings)),
            _ => None,
        }
    }
}

/// Failed connection attempts before the UI stops saying "retrying" and
/// states that the daemon is not running. The worker keeps reconnecting, so a
/// daemon started later still snaps the UI back to connected.
pub const MAX_CONNECT_ATTEMPTS: u32 = 3;

/// Which channel strip the settings panel is editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Master,
    Bus(u32),
}

#[derive(Debug, Clone)]
pub struct GuiModel {
    pub conn: ConnState,
    pub status: Option<StatusReport>,
    pub presets: Vec<String>,
    pub config: Option<Config>,
    /// Output devices the daemon can play to, as last enumerated.
    pub output_devices: Vec<l3o_io::OutputDeviceInfo>,
    /// The language the model reports with (from config once loaded).
    pub lang: String,
    pub tab: Tab,
    /// Bus selected in the rack view.
    pub rack_bus: u32,
    /// Channel whose settings panel is open, if any.
    pub channel_panel: Option<Channel>,
    /// Last error, shown as a banner until dismissed.
    pub banner: Option<String>,
    /// Draft text for "save preset as".
    pub preset_draft: String,
}

impl Default for GuiModel {
    fn default() -> Self {
        Self {
            conn: ConnState::Connecting,
            status: None,
            presets: Vec::new(),
            config: None,
            output_devices: Vec::new(),
            lang: "en".to_string(),
            tab: Tab::Mixer,
            rack_bus: 4, // Mic carries the MVP chain by default.
            channel_panel: None,
            banner: None,
            preset_draft: String::new(),
        }
    }
}

impl GuiModel {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Connected(status) => {
                self.conn = ConnState::Connected;
                self.status = Some(status);
            }
            Event::Status(status) => {
                self.conn = ConnState::Connected;
                self.status = Some(status);
            }
            Event::Push(PushBody::Meters { sources, .. }) => {
                if let Some(status) = &mut self.status {
                    status.sources = Some(sources);
                }
            }
            Event::Push(PushBody::Status {
                engine,
                panicked,
                hear_stream,
            }) => {
                if let Some(status) = &mut self.status {
                    status.engine = engine;
                    status.panicked = panicked;
                    status.hear_stream = hear_stream;
                }
            }
            Event::PresetNames(names) => {
                self.presets = names;
                self.presets.sort();
            }
            Event::ConfigLoaded(config) => {
                self.lang = config.language.clone();
                self.config = Some(config);
            }
            Event::OutputDevices(devices) => {
                self.output_devices = devices;
            }
            Event::RequestFailed(error) => {
                self.banner = Some(format!("{} ({:?})", error.message, error.code));
            }
            Event::ConnectionLost => {
                self.conn = match self.conn {
                    ConnState::Reconnecting { attempt } if attempt + 1 >= MAX_CONNECT_ATTEMPTS => {
                        ConnState::Unavailable
                    }
                    ConnState::Reconnecting { attempt } => ConnState::Reconnecting {
                        attempt: attempt + 1,
                    },
                    // Stay unavailable across further failed attempts: the
                    // worker retries in the background either way.
                    ConnState::Unavailable => ConnState::Unavailable,
                    _ => ConnState::Reconnecting { attempt: 1 },
                };
            }
        }
    }

    pub fn connected(&self) -> bool {
        self.conn == ConnState::Connected
    }

    pub fn language(&self) -> &str {
        const SUPPORTED: [&str; 2] = ["en", "es"];
        if SUPPORTED.contains(&self.lang.as_str()) {
            &self.lang
        } else {
            "en"
        }
    }

    /// Buses in display order (stable ids 0..=5 as loaded from the daemon).
    pub fn buses(&self) -> &[Bus] {
        self.status
            .as_ref()
            .map(|s| s.buses.as_slice())
            .unwrap_or(&[])
    }

    /// Buses shown as mixer strips. `System` is a catch-all that duplicates
    /// apps already routed into a bus, so it stays hidden unless enabled.
    pub fn mixer_buses(&self) -> Vec<&Bus> {
        let system = self
            .config
            .as_ref()
            .is_some_and(|config| config.system_capture);
        self.buses()
            .iter()
            .filter(|bus| system || bus.id.0 != 5)
            .collect()
    }

    pub fn bus(&self, id: u32) -> Option<&Bus> {
        self.buses().iter().find(|b| b.id.0 == id)
    }

    pub fn master(&self) -> Option<&Master> {
        self.status.as_ref().map(|s| &s.master)
    }

    pub fn engine(&self) -> Option<EngineState> {
        self.status.as_ref().map(|s| s.engine)
    }

    pub fn panicked(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.panicked)
    }

    pub fn hear_stream(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.hear_stream)
    }

    /// Applies a keyboard shortcut. Tab switches are pure model changes;
    /// audio shortcuts resolve against current state and return the IPC
    /// request to send (`None` when the shortcut only changed the UI).
    pub fn apply_shortcut(&mut self, shortcut: Shortcut) -> Option<l3o_daemon::ipc::Request> {
        use l3o_daemon::ipc::Request;
        match shortcut {
            Shortcut::Tab(tab) => {
                self.tab = tab;
                None
            }
            Shortcut::ToggleHearStream => Some(Request::HearStream {
                enabled: !self.hear_stream(),
            }),
            Shortcut::TogglePanic => {
                if self.panicked() {
                    Some(Request::PanicClear)
                } else {
                    Some(Request::Panic)
                }
            }
        }
    }

    /// A mutation was rejected: the daemon state is authoritative, so the
    /// next status refresh reconciles the UI. The banner carries the why.
    pub fn note_rejection(&mut self, error: ErrorReport) {
        self.banner = Some(format!("{} ({:?})", error.message, error.code));
    }

    /// Merge a control response: carries the authoritative status.
    pub fn note_response(&mut self, status: StatusReport, result: Option<ResultBody>) {
        self.status = Some(status);
        if let Some(ResultBody::PresetList { names }) = result {
            self.presets = names;
            self.presets.sort();
        }
    }
}

/// Extension kept next to the model so the GUI reads naturally.
#[cfg(test)]
mod config_language_codes_tests {
    #[test]
    fn language_codes_are_en_and_es() {
        let codes = crate::i18n::LANGUAGE_CODES;
        assert_eq!(codes, ["en", "es"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use l3o_core::{BusId, Send, Sends};

    fn status_with_gain(bus: u32, gain_db: f32) -> StatusReport {
        let mut status = StatusReport::bare(EngineState::Stopped);
        let mut buses: Vec<Bus> = (0..6).map(|i| Bus::new(i, format!("Bus {i}"))).collect();
        buses[bus as usize].gain_db = gain_db;
        status.buses = buses;
        status
    }

    #[test]
    fn connects_and_exposes_buses() {
        let mut model = GuiModel::default();
        assert_eq!(model.conn, ConnState::Connecting);
        model.apply(Event::Connected(status_with_gain(0, -3.0)));
        assert!(model.connected());
        assert_eq!(model.buses().len(), 6);
        assert_eq!(model.bus(0).unwrap().gain_db, -3.0);
    }

    #[test]
    fn meter_push_updates_sources_only() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        let snapshot = l3o_io::SourceSnapshot {
            bus: 0,
            peak: 0.5,
            rms: 0.3,
            underflows: 0,
            stalled: false,
            queue_fill: 2,
            resampler_fill: 0,
            denoise: "unavailable".into(),
        };
        model.apply(Event::Push(PushBody::Meters {
            sources: vec![snapshot.clone()],
            stats: Default::default(),
        }));
        let status = model.status.clone().unwrap();
        let sources = status.sources.unwrap();
        assert_eq!(sources[0].peak, 0.5);
        // Bus state untouched by meter pushes.
        assert_eq!(model.buses()[0].gain_db, 0.0);
    }

    #[test]
    fn status_push_merges_flags() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        model.apply(Event::Push(PushBody::Status {
            engine: EngineState::Running,
            panicked: true,
            hear_stream: false,
        }));
        assert!(model.panicked());
        assert_eq!(model.engine(), Some(EngineState::Running));
    }

    #[test]
    fn connection_loss_escalates_retry_counter() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        model.apply(Event::ConnectionLost);
        assert_eq!(model.conn, ConnState::Reconnecting { attempt: 1 });
        model.apply(Event::ConnectionLost);
        assert_eq!(model.conn, ConnState::Reconnecting { attempt: 2 });
        // After a few failures the honest answer is "not running", not
        // "retrying" forever.
        model.apply(Event::ConnectionLost);
        assert_eq!(model.conn, ConnState::Unavailable);
        model.apply(Event::ConnectionLost);
        assert_eq!(model.conn, ConnState::Unavailable);
        // A good status snaps back to connected.
        model.apply(Event::Status(status_with_gain(0, 0.0)));
        assert!(model.connected());
    }

    #[test]
    fn rejection_sets_banner_and_keeps_state() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(1, -6.0)));
        model.note_rejection(ErrorReport {
            code: l3o_daemon::ipc::ErrorCode::Panicked,
            message: "global panic is active".into(),
        });
        assert!(model.banner.is_some());
        // Prior state is untouched: the daemon remains the source of truth
        // and the next status refresh reconciles.
        assert_eq!(model.buses()[1].gain_db, -6.0);
    }

    #[test]
    fn response_updates_status_and_preset_list() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        let mut status = status_with_gain(0, -2.0);
        status.buses[0].sends = Sends {
            monitor: Send::UNITY,
            stream: Send::disabled(),
        };
        model.note_response(
            status,
            Some(ResultBody::PresetList {
                names: vec!["b".into(), "a".into()],
            }),
        );
        assert_eq!(model.buses()[0].gain_db, -2.0);
        assert!(!model.buses()[0].sends.stream.enabled);
        assert_eq!(model.presets, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn config_loaded_drives_language() {
        let mut model = GuiModel::default();
        assert_eq!(model.language(), "en");
        model.apply(Event::ConfigLoaded(Config {
            language: "es".into(),
            ..Default::default()
        }));
        assert_eq!(model.language(), "es");
        // Unknown language in config falls back to English.
        model.apply(Event::ConfigLoaded(Config {
            language: "fr".into(),
            ..Default::default()
        }));
        assert_eq!(model.language(), "en");
    }

    #[test]
    fn output_devices_event_populates_list() {
        let mut model = GuiModel::default();
        assert!(model.output_devices.is_empty());
        model.apply(Event::OutputDevices(vec![l3o_io::OutputDeviceInfo {
            name: "Analog Output - Razer".into(),
            is_default: true,
            channels: 2,
            sample_rate: 48_000,
            sample_format: "F32".into(),
            min_buffer_frames: None,
            max_buffer_frames: None,
        }]));
        assert_eq!(model.output_devices.len(), 1);
        assert_eq!(model.output_devices[0].name, "Analog Output - Razer");
        assert!(model.output_devices[0].is_default);
    }

    #[test]
    fn keyboard_shortcuts_map_and_apply() {
        // Mapping: digits switch tabs, Ctrl+H hear-stream, Ctrl+P panic.
        assert_eq!(shortcut_for("1", false), Some(Shortcut::Tab(Tab::Mixer)));
        assert_eq!(shortcut_for("4", false), Some(Shortcut::Tab(Tab::Settings)));
        assert_eq!(shortcut_for("h", true), Some(Shortcut::ToggleHearStream));
        assert_eq!(shortcut_for("H", true), Some(Shortcut::ToggleHearStream));
        assert_eq!(shortcut_for("p", true), Some(Shortcut::TogglePanic));
        assert_eq!(shortcut_for("5", false), None);
        assert_eq!(shortcut_for("p", false), None, "bare p types text");

        let mut model = GuiModel::default();
        // Tab switch is a pure UI change: no IPC request.
        assert_eq!(model.apply_shortcut(Shortcut::Tab(Tab::Rack)), None);
        assert_eq!(model.tab, Tab::Rack);

        // Hear-stream toggle resolves against current state.
        let request = model.apply_shortcut(Shortcut::ToggleHearStream).unwrap();
        assert!(matches!(
            request,
            l3o_daemon::ipc::Request::HearStream { enabled: true }
        ));

        // Panic shortcut sends Panic when calm, PanicClear when panicked.
        let request = model.apply_shortcut(Shortcut::TogglePanic).unwrap();
        assert!(matches!(request, l3o_daemon::ipc::Request::Panic));
        let mut status = status_with_gain(0, 0.0);
        status.panicked = true;
        model.apply(Event::Status(status));
        let request = model.apply_shortcut(Shortcut::TogglePanic).unwrap();
        assert!(matches!(request, l3o_daemon::ipc::Request::PanicClear));
    }

    #[test]
    fn system_channel_is_hidden_until_enabled() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        assert_eq!(model.mixer_buses().len(), 5, "master layout has no System");
        assert!(model.mixer_buses().iter().all(|bus| bus.id.0 != 5));

        model.config = Some(Config {
            system_capture: true,
            ..Config::default()
        });
        assert!(model.mixer_buses().iter().any(|bus| bus.id.0 == 5));
    }

    #[test]
    fn bus_lookup_and_rack_selection() {
        let mut model = GuiModel::default();
        model.apply(Event::Connected(status_with_gain(0, 0.0)));
        assert!(model.bus(4).is_some());
        assert!(model.bus(99).is_none());
        model.rack_bus = BusId(4).0;
        assert_eq!(model.bus(model.rack_bus).unwrap().id, BusId(4));
    }
}
