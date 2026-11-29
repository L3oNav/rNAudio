//! The iced layer: renders [`GuiModel`] state and forwards user intents as
//! IPC requests. All decisions live in the model or the daemon; this file
//! only draws widgets and sends messages.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc as event_mpsc;
use futures::stream::{self, BoxStream};

use iced::keyboard::{self, Key};
use iced::widget::{
    Space, button, checkbox, column, container, pick_list, row, rule, scrollable, slider, svg,
    text, text_input,
};
use iced::{Alignment, Border, Color, Element, Font, Length, Subscription, Task, Theme};

use iced_audio::VSlider;
use iced_audio::style::v_slider::{
    Appearance as FaderAppearance, ClassicAppearance, ClassicHandle, ClassicRail,
    StyleSheet as FaderStyleSheet,
};
use iced_audio::virtual_slider::Gesture;

use l3o_core::{Bus, EffectSpec, Master, MixId, Send};
use l3o_daemon::config::{Config, ConfigPatch, Theme as ConfigTheme};
use l3o_daemon::ipc::{EngineState, Request, StatusReport};

use crate::actor::DaemonStart;
use crate::i18n::{self, keys};
use crate::model::{Channel, ConnState, Event, GuiModel, Tab, shortcut_for};

/// Minimum interval between gain requests while a control is dragged. The
/// final value is always sent when the gesture ends.
const GAIN_THROTTLE: Duration = Duration::from_millis(40);

/// Identity of a draggable gain control. Used to keep one live value and one
/// throttle timestamp per control, so a drag never floods the daemon with a
/// new socket connection per mouse move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ControlKey {
    Bus(u32),
    Send(u32, MixId),
    Master(MixId),
}

/// Fader range in dB (the mixer strip's gain span).
const FADER_MIN_DB: f32 = -60.0;
const FADER_MAX_DB: f32 = 12.0;

const SEND_MIN_DB: f32 = -24.0;
const SEND_MAX_DB: f32 = 12.0;

fn gain_to_normal(gain_db: f32) -> f32 {
    ((gain_db - FADER_MIN_DB) / (FADER_MAX_DB - FADER_MIN_DB)).clamp(0.0, 1.0)
}

fn normal_to_gain(normal: f32) -> f32 {
    FADER_MIN_DB + normal.clamp(0.0, 1.0) * (FADER_MAX_DB - FADER_MIN_DB)
}

// ---------------------------------------------------------------------------
// Mixer body styling and icons.
// ---------------------------------------------------------------------------

mod icons {
    pub const SLIDERS: &[u8] = include_bytes!("../assets/icons/sliders.svg");
    pub const GAMEPAD: &[u8] = include_bytes!("../assets/icons/gamepad.svg");
    pub const CHAT: &[u8] = include_bytes!("../assets/icons/chat.svg");
    pub const MEDIA: &[u8] = include_bytes!("../assets/icons/media.svg");
    pub const PEN: &[u8] = include_bytes!("../assets/icons/pen.svg");
    pub const MIC: &[u8] = include_bytes!("../assets/icons/mic.svg");
    pub const SPEAKER: &[u8] = include_bytes!("../assets/icons/speaker.svg");
    pub const SPEAKER_MUTED: &[u8] = include_bytes!("../assets/icons/speaker-muted.svg");
    pub const GEAR: &[u8] = include_bytes!("../assets/icons/gear.svg");
}

const ACCENT_MASTER: Color = Color {
    r: 0.90,
    g: 0.90,
    b: 0.92,
    a: 1.0,
};
const ACCENT_MUTED: Color = Color {
    r: 1.0,
    g: 0.42,
    b: 0.51,
    a: 0.9,
};
const TEXT_DIM: Color = Color {
    r: 0.54,
    g: 0.54,
    b: 0.56,
    a: 1.0,
};
const TRACK_IDLE: Color = Color {
    r: 0.25,
    g: 0.25,
    b: 0.27,
    a: 1.0,
};
const HANDLE: Color = Color {
    r: 0.95,
    g: 0.95,
    b: 0.96,
    a: 1.0,
};

fn accent(id: u32) -> Color {
    match id {
        0 => Color::from_rgb8(0x5b, 0x8d, 0xef),
        1 => Color::from_rgb8(0x9b, 0x6d, 0xff),
        2 => Color::from_rgb8(0xff, 0x9d, 0x4d),
        3 => Color::from_rgb8(0x3f, 0xd0, 0xc9),
        4 => Color::from_rgb8(0xff, 0x6b, 0x81),
        _ => ACCENT_MASTER,
    }
}

fn icon_for(id: u32) -> &'static [u8] {
    match id {
        0 => icons::GAMEPAD,
        1 => icons::CHAT,
        2 => icons::MEDIA,
        3 => icons::PEN,
        4 => icons::MIC,
        _ => icons::SLIDERS,
    }
}

fn icon<'a>(bytes: &'static [u8], color: Color) -> Element<'a, Message> {
    svg(svg::Handle::from_memory(bytes))
        .width(Length::Fixed(18.0))
        .height(Length::Fixed(18.0))
        .style(move |_theme: &Theme, _status| svg::Style { color: Some(color) })
        .into()
}

/// Clips a device label so a long name never widens the column.
fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        let mut clipped: String = value.chars().take(max.saturating_sub(1)).collect();
        clipped.push('…');
        clipped
    }
}

fn strip_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(palette.background.weak.color.into()),
        border: Border {
            color: palette.background.strong.color,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

fn icon_button_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then(|| palette.background.strong.color.into()),
        text_color: palette.background.base.text,
        border: Border {
            color: palette.background.strong.color,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

/// Fader look: 4 px two-tone rail centred in the 24 px hit area, with a
/// rounded handle that takes the channel accent when muted.
struct FaderStyle {
    accent: Color,
    muted: bool,
}

impl FaderStyle {
    fn appearance(&self, hovered: bool) -> FaderAppearance {
        FaderAppearance::Classic(ClassicAppearance {
            rail: ClassicRail {
                rail_colors: (TRACK_IDLE, TRACK_IDLE),
                rail_widths: (2.0, 2.0),
                rail_padding: 0.0,
            },
            handle: ClassicHandle {
                color: if self.muted { self.accent } else { HANDLE },
                height: if hovered { 12 } else { 10 },
                notch_width: 0.0,
                notch_color: Color::TRANSPARENT,
                border_radius: 2.0,
                border_width: 0.0,
                border_color: Color::TRANSPARENT,
            },
        })
    }
}

impl FaderStyleSheet for FaderStyle {
    type Style = Theme;

    fn idle(&self, _style: &Self::Style) -> FaderAppearance {
        self.appearance(false)
    }

    fn hovered(&self, _style: &Self::Style) -> FaderAppearance {
        self.appearance(true)
    }

    fn gesturing(&self, _style: &Self::Style) -> FaderAppearance {
        self.appearance(true)
    }
}

/// The actor's event receiver behind a shared slot, so the fn-pointer
/// subscription builder (which cannot capture state) can take it exactly
/// once. The manual `Hash` impl gives the subscription a constant identity:
/// iced creates the stream on the first call and keeps it alive, dropping
/// the `pending` streams later calls would build.
#[derive(Clone)]
struct SharedEvents(Arc<Mutex<Option<event_mpsc::UnboundedReceiver<Event>>>>);

impl Hash for SharedEvents {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::any::TypeId::of::<Self>().hash(state);
    }
}

fn event_stream(shared: &SharedEvents) -> BoxStream<'static, Message> {
    let receiver = shared.0.lock().ok().and_then(|mut slot| slot.take());
    match receiver {
        Some(receiver) => Box::pin(receiver.map(Message::Event)),
        None => Box::pin(stream::pending()),
    }
}

/// A `pick_list` option: a value plus its display label.
#[derive(Debug, Clone, PartialEq)]
struct Choice<T: PartialEq>(T, String);

impl<T: PartialEq> std::fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

/// Editable copy of the daemon config shown in Settings. Synced from every
/// `ConfigLoaded` event; Apply sends the diff as a `ConfigPatch`.
#[derive(Debug, Clone, PartialEq)]
struct SettingsDraft {
    language: String,
    theme: ConfigTheme,
    block_frames: u32,
    output_device: String,
    panic_shortcut: String,
    hear_stream_shortcut: String,
}

impl From<&Config> for SettingsDraft {
    fn from(config: &Config) -> Self {
        Self {
            language: config.language.clone(),
            theme: config.theme,
            block_frames: config.block_frames,
            output_device: config.output_device.clone().unwrap_or_default(),
            panic_shortcut: config.shortcuts.panic.clone().unwrap_or_default(),
            hear_stream_shortcut: config.shortcuts.hear_stream.clone().unwrap_or_default(),
        }
    }
}

impl SettingsDraft {
    /// The patch that would turn `config` into this draft (empty if equal).
    fn patch(&self, config: &Config) -> ConfigPatch {
        let mut patch = ConfigPatch::default();
        if self.language != config.language {
            patch.language = Some(self.language.clone());
        }
        if self.theme != config.theme {
            patch.theme = Some(self.theme);
        }
        if self.block_frames != config.block_frames {
            patch.block_frames = Some(self.block_frames);
        }
        let device = nonempty(&self.output_device);
        if device != config.output_device {
            patch.output_device = Some(device);
        }
        let panic = nonempty(&self.panic_shortcut);
        let hear_stream = nonempty(&self.hear_stream_shortcut);
        if panic != config.shortcuts.panic || hear_stream != config.shortcuts.hear_stream {
            patch.shortcuts = Some(l3o_daemon::config::Shortcuts {
                panic,
                hear_stream,
                ..config.shortcuts.clone()
            });
        }
        patch
    }
}

fn nonempty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Something arrived from the daemon over the actor channel.
    Event(Event),
    /// A key press no widget consumed (see [`keyboard::listen`]).
    KeyPressed(keyboard::Event),
    ToggleEngine,
    ToggleHearStream,
    Panic,
    PanicClear,
    SelectTab(Tab),
    DismissBanner,
    FaderStart(u32),
    FaderDrag {
        id: u32,
        normal: f32,
    },
    FaderEnd(u32),
    /// A slider drag finished: send the last value verbatim.
    SendReleased {
        id: u32,
        mix: MixId,
    },
    MasterReleased(MixId),
    BusMuteToggled {
        id: u32,
        muted: bool,
    },
    /// Open (or close) the settings panel for one channel strip.
    ChannelSettings(Channel),
    CloseChannelPanel,
    /// Immediately patch the catch-all capture flag (restarts a running engine).
    /// Open the effect rack for one bus (channel panel shortcut).
    OpenRack(u32),
    SystemCaptureToggled(bool),
    /// Immediately patch the virtual-microphone flag.
    MicOutputToggled(bool),
    SendToggled {
        id: u32,
        mix: MixId,
        enabled: bool,
    },
    SendGainChanged {
        id: u32,
        mix: MixId,
        gain_db: f32,
    },
    MasterGainChanged {
        mix: MixId,
        gain_db: f32,
    },
    MasterMuteToggled {
        mix: MixId,
        muted: bool,
    },
    RackBusSelected(u32),
    ChainBypassToggled(bool),
    MoveEffect {
        from: usize,
        to: usize,
    },
    ResetChain,
    LoadPreset(String),
    DeletePreset(String),
    PresetDraftChanged(String),
    SavePreset,
    LanguageSelected(String),
    ThemeSelected(ConfigTheme),
    BlockFramesSelected(u32),
    /// A device name from the dropdown; empty means the system default.
    OutputDeviceSelected(String),
    /// Per-bus physical output; `None` keeps the bus in the Monitor mix.
    BusOutputSelected {
        id: u32,
        device: Option<String>,
    },
    PanicShortcutChanged(String),
    HearStreamShortcutChanged(String),
    ApplyConfig,
}

pub struct L3oApp {
    model: GuiModel,
    requests: mpsc::Sender<Request>,
    events: SharedEvents,
    /// Live gain values while a drag is in flight, so the control tracks the
    /// pointer instead of rubber-banding to the last daemon echo.
    drag: HashMap<ControlKey, f32>,
    /// Last time each control sent a request, for [`GAIN_THROTTLE`].
    last_sent: HashMap<ControlKey, Instant>,
    /// Set when this launch started the daemon: the first connection then
    /// also starts the engine, so opening the app yields a working mixer.
    autostart_engine: bool,
    settings: Option<SettingsDraft>,
}

impl Default for L3oApp {
    fn default() -> Self {
        Self::new()
    }
}

impl L3oApp {
    pub fn new() -> Self {
        // Opening the app brings the pipeline up: if no daemon answers on the
        // socket, start one; if we started it, also start the engine, so the
        // window is functional instead of a mixer attached to silence.
        let start = crate::actor::ensure_daemon();
        let autostart_engine = matches!(start, DaemonStart::Started);
        let actor = crate::actor::spawn();

        let mut model = GuiModel::default();
        if let DaemonStart::Failed(error) = &start {
            tracing::error!("daemon unavailable: {error}");
            model.banner = Some(error.clone());
        }

        Self {
            model,
            requests: actor.requests,
            events: SharedEvents(Arc::new(Mutex::new(Some(actor.events)))),
            drag: HashMap::new(),
            last_sent: HashMap::new(),
            autostart_engine,
            settings: None,
        }
    }

    fn send(&self, request: Request) {
        tracing::debug!(?request, "ui intent");
        let _ = self.requests.send(request);
    }

    fn t(&self, key: &str) -> &'static str {
        i18n::t(self.model.language(), key)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Event(event) => {
                let connected = matches!(&event, Event::Connected(_));
                if connected {
                    // The daemon only answers these on request, and both the
                    // Settings and Presets views are empty without them.
                    self.send(Request::GetConfig);
                    self.send(Request::ListPresets);
                    self.send(Request::ListOutputDevices);
                }
                if let Event::ConfigLoaded(config) = &event {
                    self.settings = Some(SettingsDraft::from(config));
                }
                let previous_conn = self.model.conn.clone();
                let previous_engine = self.model.engine();
                self.model.apply(event);
                if previous_conn != self.model.conn {
                    tracing::info!(state = ?self.model.conn, "connection state changed");
                }
                if previous_engine != self.model.engine() {
                    tracing::info!(engine = ?self.model.engine(), "engine state changed");
                }
                // Only the connection that follows our own daemon launch
                // starts the engine: an already-running daemon keeps the state
                // its user chose, including a deliberate stop.
                if connected && self.autostart_engine {
                    self.autostart_engine = false;
                    if !matches!(self.model.engine(), Some(EngineState::Running)) {
                        self.send(Request::EngineStart);
                    }
                }
            }
            Message::KeyPressed(event) => self.handle_key(event),
            Message::ToggleEngine => {
                let request = match self.model.engine() {
                    Some(EngineState::Running) => Request::EngineStop,
                    _ => Request::EngineStart,
                };
                self.send(request);
            }
            Message::ToggleHearStream => {
                self.send(Request::HearStream {
                    enabled: !self.model.hear_stream(),
                });
            }
            Message::Panic => self.send(Request::Panic),
            Message::PanicClear => self.send(Request::PanicClear),
            Message::SelectTab(tab) => self.model.tab = tab,
            Message::DismissBanner => self.model.banner = None,
            Message::FaderStart(id) => {
                self.drag.remove(&ControlKey::Bus(id));
            }
            Message::FaderDrag { id, normal } => {
                let gain_db = normal_to_gain(normal);
                if self.note_drag(ControlKey::Bus(id), gain_db) {
                    self.send_bus_gain(id, gain_db);
                }
            }
            Message::FaderEnd(id) => {
                if let Some(gain_db) = self.drag.remove(&ControlKey::Bus(id)) {
                    self.send_bus_gain(id, gain_db);
                }
            }
            Message::BusMuteToggled { id, muted } => {
                let gain_db = self
                    .drag
                    .get(&ControlKey::Bus(id))
                    .copied()
                    .or_else(|| self.model.bus(id).map(|b| b.gain_db))
                    .unwrap_or(0.0);
                self.send(Request::SetBusGain { id, gain_db, muted });
            }
            Message::ChannelSettings(channel) => {
                self.model.channel_panel = if self.model.channel_panel == Some(channel) {
                    None
                } else {
                    Some(channel)
                };
            }
            Message::CloseChannelPanel => self.model.channel_panel = None,
            Message::SystemCaptureToggled(enabled) => self.send(Request::SetConfig {
                patch: ConfigPatch {
                    system_capture: Some(enabled),
                    ..Default::default()
                },
            }),
            Message::MicOutputToggled(enabled) => self.send(Request::SetConfig {
                patch: ConfigPatch {
                    mic_output: Some(enabled),
                    ..Default::default()
                },
            }),
            Message::SendToggled { id, mix, enabled } => {
                let gain_db = self
                    .drag
                    .get(&ControlKey::Send(id, mix))
                    .copied()
                    .or_else(|| self.model.bus(id).map(|b| b.sends.send(mix).gain_db))
                    .unwrap_or(0.0);
                self.send(Request::SetBusSend {
                    id,
                    mix,
                    send: Send { enabled, gain_db },
                });
            }
            Message::SendGainChanged { id, mix, gain_db } => {
                if self.note_drag(ControlKey::Send(id, mix), gain_db) {
                    self.send_bus_send(id, mix, gain_db);
                }
            }
            Message::SendReleased { id, mix } => {
                if let Some(gain_db) = self.drag.remove(&ControlKey::Send(id, mix)) {
                    self.send_bus_send(id, mix, gain_db);
                }
            }
            Message::MasterGainChanged { mix, gain_db } => {
                if self.note_drag(ControlKey::Master(mix), gain_db) {
                    self.send_master_gain(mix, gain_db);
                }
            }
            Message::MasterReleased(mix) => {
                if let Some(gain_db) = self.drag.remove(&ControlKey::Master(mix)) {
                    self.send_master_gain(mix, gain_db);
                }
            }
            Message::MasterMuteToggled { mix, muted } => {
                let gain_db = self
                    .drag
                    .get(&ControlKey::Master(mix))
                    .copied()
                    .unwrap_or_else(|| self.master_gain(mix));
                let next = self.master_with(mix, gain_db, muted);
                self.send(Request::SetMaster { master: next });
            }
            Message::RackBusSelected(id) => self.model.rack_bus = id,
            Message::OpenRack(id) => {
                self.model.rack_bus = id;
                self.model.tab = Tab::Rack;
                self.model.channel_panel = None;
            }
            Message::ChainBypassToggled(bypassed) => {
                self.send(Request::SetChainBypass {
                    id: self.model.rack_bus,
                    bypassed,
                });
            }
            Message::MoveEffect { from, to } => {
                if let Some(bus) = self.model.bus(self.model.rack_bus) {
                    let count = bus.effects.len();
                    if from < count && to < count {
                        let mut order: Vec<u16> = (0..count as u16).collect();
                        order.swap(from, to);
                        self.send(Request::ReorderChain {
                            id: bus.id.0,
                            order,
                        });
                    }
                }
            }
            Message::ResetChain => {
                self.send(Request::ResetChain {
                    id: self.model.rack_bus,
                });
            }
            Message::LoadPreset(name) => self.send(Request::LoadPreset { name }),
            Message::DeletePreset(name) => self.send(Request::RemovePreset { name }),
            Message::PresetDraftChanged(draft) => self.model.preset_draft = draft,
            Message::SavePreset => {
                let name = self.model.preset_draft.trim().to_string();
                if !name.is_empty()
                    && let Some(status) = self.model.status.clone()
                {
                    self.send(Request::SavePreset {
                        name,
                        preset: preset_from_status(&status),
                    });
                    self.model.preset_draft.clear();
                }
            }
            Message::LanguageSelected(language) => {
                if let Some(draft) = &mut self.settings {
                    draft.language = language;
                }
            }
            Message::ThemeSelected(theme) => {
                if let Some(draft) = &mut self.settings {
                    draft.theme = theme;
                }
            }
            Message::BlockFramesSelected(block_frames) => {
                if let Some(draft) = &mut self.settings {
                    draft.block_frames = block_frames;
                }
            }
            Message::OutputDeviceSelected(device) => {
                if let Some(draft) = &mut self.settings {
                    draft.output_device = device;
                }
            }
            Message::BusOutputSelected { id, device } => {
                self.send(Request::SetBusOutput { id, device });
            }
            Message::PanicShortcutChanged(shortcut) => {
                if let Some(draft) = &mut self.settings {
                    draft.panic_shortcut = shortcut;
                }
            }
            Message::HearStreamShortcutChanged(shortcut) => {
                if let Some(draft) = &mut self.settings {
                    draft.hear_stream_shortcut = shortcut;
                }
            }
            Message::ApplyConfig => {
                if let (Some(config), Some(draft)) = (&self.model.config, &self.settings) {
                    let patch = draft.patch(config);
                    if patch != ConfigPatch::default() {
                        self.send(Request::SetConfig { patch });
                    }
                }
            }
        }
        Task::none()
    }

    fn handle_key(&mut self, event: keyboard::Event) {
        // Key repeat is ignored so holding Ctrl+P cannot oscillate panic.
        // [`keyboard::listen`] only yields events no widget captured, so
        // keys typed into a text input never reach the shortcuts.
        let keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat: false,
            ..
        } = event
        else {
            return;
        };
        let Key::Character(character) = key else {
            return;
        };
        if let Some(shortcut) = shortcut_for(character.as_str(), modifiers.control())
            && let Some(request) = self.model.apply_shortcut(shortcut)
        {
            // Same rule as the buttons: a request with no daemon to receive
            // it must say so instead of vanishing.
            if self.model.connected() {
                self.send(request);
            } else {
                let message = self.t(keys::CONN_UNAVAILABLE).to_string();
                self.model.banner = Some(message);
            }
        }
    }

    fn send_bus_gain(&self, id: u32, gain_db: f32) {
        let muted = self.model.bus(id).is_some_and(|b| b.muted);
        self.send(Request::SetBusGain { id, gain_db, muted });
    }

    fn send_bus_send(&self, id: u32, mix: MixId, gain_db: f32) {
        let enabled = self
            .model
            .bus(id)
            .map(|b| b.sends.send(mix).enabled)
            .unwrap_or(false);
        self.send(Request::SetBusSend {
            id,
            mix,
            send: Send { enabled, gain_db },
        });
    }

    fn send_master_gain(&self, mix: MixId, gain_db: f32) {
        let muted = self.master_muted(mix);
        let next = self.master_with(mix, gain_db, muted);
        self.send(Request::SetMaster { master: next });
    }

    /// Records a live drag value and reports whether the change is due to be
    /// sent, given [`GAIN_THROTTLE`]. The final value is always sent on
    /// release, so a throttled interaction never loses the last position.
    fn note_drag(&mut self, key: ControlKey, value: f32) -> bool {
        self.drag.insert(key, value);
        let due = self
            .last_sent
            .get(&key)
            .is_none_or(|t| t.elapsed() >= GAIN_THROTTLE);
        if due {
            self.last_sent.insert(key, Instant::now());
        }
        due
    }

    fn master_gain(&self, mix: MixId) -> f32 {
        match self.model.master() {
            Some(master) => match mix {
                MixId::Monitor => master.monitor_gain_db,
                MixId::Stream => master.stream_gain_db,
            },
            None => 0.0,
        }
    }

    fn master_muted(&self, mix: MixId) -> bool {
        match self.model.master() {
            Some(master) => match mix {
                MixId::Monitor => master.monitor_muted,
                MixId::Stream => master.stream_muted,
            },
            None => false,
        }
    }

    /// Builds the next master, applying one control's change to the snapshot.
    fn master_with(&self, mix: MixId, gain_db: f32, muted: bool) -> Master {
        let mut next = self.model.master().copied().unwrap_or_default();
        match mix {
            MixId::Monitor => {
                next.monitor_gain_db = gain_db;
                next.monitor_muted = muted;
            }
            MixId::Stream => {
                next.stream_gain_db = gain_db;
                next.stream_muted = muted;
            }
        }
        next
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let daemon = Subscription::run_with(self.events.clone(), event_stream);
        let keys = keyboard::listen().map(Message::KeyPressed);
        Subscription::batch([daemon, keys])
    }

    pub fn theme(&self) -> Theme {
        match self
            .model
            .config
            .as_ref()
            .map(|c| c.theme)
            .unwrap_or(ConfigTheme::Dark)
        {
            ConfigTheme::Dark => Theme::Dark,
            ConfigTheme::Light => Theme::Light,
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut content = column![self.top_bar()];
        if self.model.panicked() {
            content = content.push(self.panic_strip());
        }
        content = content.push(self.body());
        if let Some(banner) = &self.model.banner {
            content = content.push(self.banner_view(banner));
        }
        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn top_bar(&self) -> Element<'_, Message> {
        let (dot, label) = match &self.model.conn {
            ConnState::Connected => (
                Color::from_rgb8(80, 200, 100),
                self.t(keys::ENGINE_RUNNING).to_string(),
            ),
            ConnState::Connecting => (
                Color::from_rgb8(140, 140, 140),
                self.t(keys::CONN_CONNECTING).to_string(),
            ),
            ConnState::Reconnecting { attempt } => (
                Color::from_rgb8(220, 190, 60),
                format!("{} (#{attempt})", self.t(keys::CONN_RETRYING)),
            ),
            ConnState::Unavailable => (
                Color::from_rgb8(230, 90, 90),
                self.t(keys::CONN_UNAVAILABLE).to_string(),
            ),
        };

        let engine_label = match self.model.engine() {
            Some(EngineState::Running) => self.t(keys::ENGINE_STOP),
            _ => self.t(keys::ENGINE_START),
        };

        let hear_style = if self.model.hear_stream() {
            button::primary
        } else {
            button::secondary
        };

        // Every one of these is a request to the daemon, so they are dead
        // controls while it is unreachable. iced draws a disabled button for
        // widgets without `on_press`, which is the honest state.
        let connected = self.model.connected();

        let mut engine_button = button(engine_label);
        if connected {
            engine_button = engine_button.on_press(Message::ToggleEngine);
        }

        let mut hear_button = button(self.t(keys::ACTION_HEAR_STREAM)).style(hear_style);
        if connected {
            hear_button = hear_button.on_press(Message::ToggleHearStream);
        }

        let mut panic_button = if self.model.panicked() {
            button(text(self.t(keys::ACTION_PANIC_CLEAR)).font(bold()))
        } else {
            button(text(self.t(keys::ACTION_PANIC)).font(bold())).style(button::danger)
        };
        if connected {
            panic_button = panic_button.on_press(if self.model.panicked() {
                Message::PanicClear
            } else {
                Message::Panic
            });
        }

        let mut bar = row![
            text("●").color(dot),
            text(label),
            engine_button,
            hear_button,
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        for (tab, label_key) in [
            (Tab::Mixer, keys::TAB_MIXER),
            (Tab::Rack, keys::TAB_RACK),
            (Tab::Presets, keys::TAB_PRESETS),
            (Tab::Settings, keys::TAB_SETTINGS),
        ] {
            let style = if self.model.tab == tab {
                button::primary
            } else {
                button::text
            };
            bar = bar.push(
                button(self.t(label_key))
                    .style(style)
                    .on_press(Message::SelectTab(tab)),
            );
        }

        bar.push(Space::new().width(Length::Fill))
            .push(panic_button)
            .padding(8)
            .into()
    }

    fn panic_strip(&self) -> Element<'_, Message> {
        container(
            text(format!("⚠ {}", self.t(keys::ACTION_PANICKED)))
                .font(bold())
                .color(Color::WHITE),
        )
        .width(Length::Fill)
        .padding([4.0, 8.0])
        .style(|_theme| container::Style::default().background(Color::from_rgb8(140, 20, 20)))
        .into()
    }

    fn banner_view<'a>(&'a self, message: &'a str) -> Element<'a, Message> {
        row![
            text(message).color(Color::from_rgb8(230, 90, 90)),
            Space::new().width(Length::Fill),
            button(self.t(keys::BANNER_DISMISSED)).on_press(Message::DismissBanner),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding([4.0, 8.0])
        .into()
    }

    fn body(&self) -> Element<'_, Message> {
        if !self.model.connected() {
            // "Connecting" is not the same as "not running": the placeholder
            // used to claim the daemon was down during the very first frame.
            let message = match self.model.conn {
                ConnState::Connecting | ConnState::Connected => self.t(keys::CONN_CONNECTING),
                ConnState::Reconnecting { .. } | ConnState::Unavailable => {
                    self.t(keys::CONN_UNAVAILABLE)
                }
            };
            return container(
                column![
                    text(message).size(24),
                    text(self.t(keys::CONN_HINT)).size(13),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        }
        match self.model.tab {
            Tab::Mixer => self.mixer_view(),
            Tab::Rack => scrollable(self.rack_view())
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            Tab::Presets => scrollable(self.presets_view())
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            Tab::Settings => scrollable(self.settings_view())
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        }
    }

    fn mixer_view(&self) -> Element<'_, Message> {
        if self.model.buses().is_empty() {
            return text(self.t(keys::CONN_CONNECTING)).into();
        }
        let mut strips: Vec<Element<'_, Message>> = vec![self.master_strip()];
        for bus in self.model.mixer_buses() {
            strips.push(self.strip(bus));
        }

        let mut content = column![].height(Length::Fill).width(Length::Fill);
        if let Some(channel) = self.model.channel_panel {
            content = content.push(self.channel_panel_view(channel));
        }
        content
            .push(
                row(strips)
                    .spacing(8)
                    .padding(8)
                    .height(Length::Fill)
                    .width(Length::Fill),
            )
            .into()
    }

    /// The Master column: header, monitor device, Monitor-master fader, mute.
    /// The Audience master lives in the gear panel.
    fn master_strip(&self) -> Element<'_, Message> {
        let mix = MixId::Monitor;
        let gain_db = self
            .drag
            .get(&ControlKey::Master(mix))
            .copied()
            .unwrap_or_else(|| self.master_gain(mix));
        let muted = self.master_muted(mix);
        let start_db = gain_db;
        let fader = VSlider::new(gain_to_normal(gain_db))
            .on_gesture(move |gesture| match gesture {
                Gesture::GestureStart => Message::MasterGainChanged {
                    mix,
                    gain_db: start_db,
                },
                Gesture::Gesturing(normal) => Message::MasterGainChanged {
                    mix,
                    gain_db: normal_to_gain(normal.into()),
                },
                Gesture::GestureEnd => Message::MasterReleased(mix),
            })
            .width(Length::Fixed(24.0))
            .height(Length::FillPortion(77))
            .style(FaderStyle {
                accent: ACCENT_MASTER,
                muted,
            });

        self.strip_shell(
            self.t(keys::MIXER_MASTER).to_uppercase(),
            ACCENT_MASTER,
            icons::SLIDERS,
            fader,
            muted,
            Message::MasterMuteToggled { mix, muted: !muted },
            Channel::Master,
            self.channel_device(None),
        )
    }

    fn strip<'a>(&'a self, bus: &'a Bus) -> Element<'a, Message> {
        let id = bus.id.0;
        let gain_db = self
            .drag
            .get(&ControlKey::Bus(id))
            .copied()
            .unwrap_or(bus.gain_db);
        let fader = VSlider::new(gain_to_normal(gain_db))
            .on_gesture(move |gesture| match gesture {
                Gesture::GestureStart => Message::FaderStart(id),
                Gesture::Gesturing(normal) => Message::FaderDrag {
                    id,
                    normal: normal.into(),
                },
                Gesture::GestureEnd => Message::FaderEnd(id),
            })
            .width(Length::Fixed(24.0))
            .height(Length::FillPortion(77))
            .style(FaderStyle {
                accent: accent(id),
                muted: bus.muted,
            });

        self.strip_shell(
            bus.name.to_uppercase(),
            accent(id),
            icon_for(id),
            fader,
            bus.muted,
            Message::BusMuteToggled {
                id,
                muted: !bus.muted,
            },
            Channel::Bus(id),
            self.channel_device(Some(id)),
        )
    }

    /// One equal-width column: header (glyph, accent name, gear), device label,
    /// full-height fader area, footer mute.
    #[allow(clippy::too_many_arguments)]
    fn strip_shell<'a>(
        &'a self,
        name: String,
        accent_color: Color,
        glyph: &'static [u8],
        fader: VSlider<'a, Message, Theme>,
        muted: bool,
        mute_message: Message,
        channel: Channel,
        device: String,
    ) -> Element<'a, Message> {
        let header = container(
            row![
                icon(glyph, accent_color),
                text(name).size(14).font(bold()).color(accent_color),
                Space::new().width(Length::Fill).height(Length::Shrink),
                self.gear_button(channel),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed(64.0))
        .align_y(Alignment::Center);

        let fader_area = container(
            column![
                Space::new()
                    .width(Length::Fill)
                    .height(Length::FillPortion(15)),
                fader,
                Space::new()
                    .width(Length::Fill)
                    .height(Length::FillPortion(8)),
            ]
            .height(Length::Fill)
            .width(Length::Fill)
            .align_x(Alignment::Center),
        )
        .height(Length::Fill)
        .width(Length::Fill)
        .center_x(Length::Fill);

        let footer = container(self.mute_button(muted, mute_message))
            .height(Length::Fixed(56.0))
            .center_y(Length::Fixed(56.0));

        container(
            column![
                header,
                text(truncate(&device, 22)).size(13).color(TEXT_DIM),
                fader_area,
                footer,
            ]
            .height(Length::Fill)
            .spacing(6),
        )
        .padding(8)
        .width(Length::FillPortion(1))
        .height(Length::Fill)
        .style(strip_style)
        .into()
    }

    fn gear_button(&self, channel: Channel) -> Element<'_, Message> {
        let mut gear = button(icon(icons::GEAR, TEXT_DIM))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .padding(0)
            .style(icon_button_style);
        if self.model.connected() {
            gear = gear.on_press(Message::ChannelSettings(channel));
        }
        gear.into()
    }

    fn mute_button(&self, muted: bool, message: Message) -> Element<'_, Message> {
        let glyph = if muted {
            icons::SPEAKER_MUTED
        } else {
            icons::SPEAKER
        };
        let color = if muted { ACCENT_MUTED } else { TEXT_DIM };
        let mut mute = button(icon(glyph, color))
            .width(Length::Fixed(40.0))
            .height(Length::Fixed(40.0))
            .padding(0)
            .style(icon_button_style);
        if self.model.connected() {
            mute = mute.on_press(message);
        }
        mute.into()
    }

    /// One-line settings panel above the strips: per-bus device and sends, or
    /// both masters for the Master column.
    fn channel_panel_view(&self, channel: Channel) -> Element<'_, Message> {
        let close = button(text("×").size(16))
            .padding(0)
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .style(icon_button_style)
            .on_press(Message::CloseChannelPanel);

        let (title, accent_color, body): (String, Color, Element<'_, Message>) = match channel {
            Channel::Master => (
                self.t(keys::MIXER_MASTER).to_uppercase(),
                ACCENT_MASTER,
                column![
                    self.master_column(MixId::Monitor, keys::MIXER_MASTER_MONITOR),
                    self.master_column(MixId::Stream, keys::MIXER_MASTER_STREAM),
                ]
                .spacing(10)
                .into(),
            ),
            Channel::Bus(id) => {
                let Some(bus) = self.model.bus(id) else {
                    return Space::new().into();
                };
                let options = self.bus_device_choices();
                let selected = options
                    .iter()
                    .find(|choice| choice.0 == bus.output)
                    .cloned();
                let body = column![
                    row![
                        text(self.t(keys::MIXER_CHANNEL_DEVICE)).size(12),
                        pick_list(options, selected, move |choice: Choice<Option<String>>| {
                            Message::BusOutputSelected {
                                id,
                                device: choice.0,
                            }
                        }),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    self.send_row(bus, MixId::Monitor, self.t(keys::MIXER_SEND_MONITOR)),
                    self.send_row(bus, MixId::Stream, self.t(keys::MIXER_SEND_STREAM)),
                    button(text(self.t(keys::MIXER_CHANNEL_EFFECTS)))
                        .on_press(Message::OpenRack(id))
                        .style(button::secondary),
                ]
                .spacing(8);
                (bus.name.to_uppercase(), accent(id), body.into())
            }
        };

        container(
            column![
                row![
                    text(title).size(13).font(bold()).color(accent_color),
                    Space::new().width(Length::Fill).height(Length::Shrink),
                    close,
                ]
                .align_y(Alignment::Center),
                body,
            ]
            .spacing(8),
        )
        .padding(10)
        .width(Length::Fill)
        .style(container::bordered_box)
        .into()
    }

    /// Output-device choices for one bus (`None` = the Monitor mix).
    fn bus_device_choices(&self) -> Vec<Choice<Option<String>>> {
        let mut options = vec![Choice(
            None::<String>,
            self.t(keys::SETTINGS_BUS_OUTPUT_MONITOR).to_string(),
        )];
        options.extend(self.model.output_devices.iter().map(|device| {
            let label = if device.is_default {
                format!(
                    "{} ({})",
                    device.name,
                    self.t(keys::SETTINGS_OUTPUT_DEFAULT_MARK)
                )
            } else {
                device.name.clone()
            };
            Choice(Some(device.name.clone()), label)
        }));
        options
    }

    /// The device a channel ends up on: its own output, else the monitor
    /// output (the mic shows its capture device).
    fn channel_device(&self, bus: Option<u32>) -> String {
        let config = self.model.config.as_ref();
        let default = self.t(keys::SETTINGS_OUTPUT_DEFAULT).to_string();
        match bus {
            Some(4) => config
                .and_then(|config| config.input_device.clone())
                .unwrap_or(default),
            Some(id) => self
                .model
                .bus(id)
                .and_then(|bus| bus.output.clone())
                .or_else(|| config.and_then(|config| config.output_device.clone()))
                .unwrap_or(default),
            None => config
                .and_then(|config| config.output_device.clone())
                .unwrap_or(default),
        }
    }

    fn send_row<'a>(&'a self, bus: &'a Bus, mix: MixId, label: &'a str) -> Element<'a, Message> {
        let id = bus.id.0;
        let send = bus.sends.send(mix);
        let gain_db = self
            .drag
            .get(&ControlKey::Send(id, mix))
            .copied()
            .unwrap_or(send.gain_db);
        row![
            checkbox(send.enabled).on_toggle(move |enabled| Message::SendToggled {
                id,
                mix,
                enabled
            }),
            text(label).size(11),
            slider(SEND_MIN_DB..=SEND_MAX_DB, gain_db, move |gain_db| {
                Message::SendGainChanged { id, mix, gain_db }
            })
            .on_release(Message::SendReleased { id, mix }),
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .into()
    }

    fn master_column(&self, mix: MixId, title_key: &str) -> Element<'_, Message> {
        let muted = self.master_muted(mix);
        let gain_db = self
            .drag
            .get(&ControlKey::Master(mix))
            .copied()
            .unwrap_or_else(|| self.master_gain(mix));
        column![
            text(self.t(title_key)).font(bold()),
            slider(-60.0..=12.0, gain_db, move |gain_db| {
                Message::MasterGainChanged { mix, gain_db }
            })
            .on_release(Message::MasterReleased(mix))
            .width(Length::Fixed(200.0)),
            checkbox(muted)
                .label(self.t(keys::MIXER_MUTE))
                .on_toggle(move |muted| Message::MasterMuteToggled { mix, muted }),
        ]
        .spacing(6)
        .into()
    }

    fn rack_view(&self) -> Element<'_, Message> {
        let buses = self.model.buses();
        if buses.is_empty() {
            return text(self.t(keys::CONN_CONNECTING)).into();
        }

        let options: Vec<Choice<u32>> = buses
            .iter()
            .map(|bus| Choice(bus.id.0, bus.name.clone()))
            .collect();
        let selected = options
            .iter()
            .find(|choice| choice.0 == self.model.rack_bus)
            .cloned();

        let mut content = column![
            row![
                text(self.t(keys::RACK_TITLE)).size(20).font(bold()),
                pick_list(options, selected, |choice: Choice<u32>| {
                    Message::RackBusSelected(choice.0)
                }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8)
        .padding(8);

        let Some(bus) = buses.iter().find(|b| b.id.0 == self.model.rack_bus) else {
            return content.into();
        };

        content = content.push(
            checkbox(bus.chain_bypassed)
                .label(self.t(keys::RACK_BYPASS_CHAIN))
                .on_toggle(Message::ChainBypassToggled),
        );

        if bus.effects.is_empty() {
            content = content.push(text(self.t(keys::RACK_EMPTY)));
        } else {
            let count = bus.effects.len();
            for (index, spec) in bus.effects.iter().enumerate() {
                let mut up = button(text(format!("↑ {}", self.t(keys::RACK_MOVE_UP))));
                if !bus.chain_bypassed && index > 0 {
                    up = up.on_press(Message::MoveEffect {
                        from: index,
                        to: index - 1,
                    });
                }
                let mut down = button(text(format!("↓ {}", self.t(keys::RACK_MOVE_DOWN))));
                if !bus.chain_bypassed && index + 1 < count {
                    down = down.on_press(Message::MoveEffect {
                        from: index,
                        to: index + 1,
                    });
                }
                content = content.push(
                    row![text(effect_label(spec)), up, down]
                        .spacing(8)
                        .align_y(Alignment::Center),
                );
            }
            content = content.push(button(self.t(keys::RACK_RESET)).on_press(Message::ResetChain));
        }

        content.into()
    }

    fn presets_view(&self) -> Element<'_, Message> {
        let mut content = column![text(self.t(keys::PRESETS_TITLE)).size(20).font(bold())]
            .spacing(8)
            .padding(8);

        if self.model.presets.is_empty() {
            content = content.push(text(self.t(keys::PRESETS_EMPTY)));
        } else {
            for name in &self.model.presets {
                content = content.push(
                    row![
                        text(name.as_str()),
                        button(self.t(keys::PRESETS_LOAD))
                            .on_press(Message::LoadPreset(name.clone())),
                        button(self.t(keys::PRESETS_DELETE))
                            .on_press(Message::DeletePreset(name.clone())),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
        }

        let draft_empty = self.model.preset_draft.trim().is_empty();
        let mut save = button(self.t(keys::COMMON_SAVE));
        if !draft_empty {
            save = save.on_press(Message::SavePreset);
        }

        content
            .push(rule::horizontal(1.0))
            .push(
                row![
                    text(self.t(keys::PRESETS_SAVE)),
                    text_input(
                        self.t(keys::PRESETS_NAME_PLACEHOLDER),
                        &self.model.preset_draft
                    )
                    .on_input(Message::PresetDraftChanged),
                    save,
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .into()
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let (Some(config), Some(draft)) = (&self.model.config, &self.settings) else {
            return text(self.t(keys::CONN_CONNECTING)).into();
        };

        let language_options = vec![
            Choice("en".to_string(), "English".to_string()),
            Choice("es".to_string(), "Español".to_string()),
        ];
        let selected_language = language_options
            .iter()
            .find(|choice| choice.0 == draft.language)
            .cloned();

        let theme_options = vec![
            Choice(
                ConfigTheme::Dark,
                self.t(keys::SETTINGS_THEME_DARK).to_string(),
            ),
            Choice(
                ConfigTheme::Light,
                self.t(keys::SETTINGS_THEME_LIGHT).to_string(),
            ),
        ];
        let selected_theme = theme_options
            .iter()
            .find(|choice| choice.0 == draft.theme)
            .cloned();

        let block_options = vec![
            Choice(128u32, "128".to_string()),
            Choice(256u32, "256".to_string()),
        ];
        let selected_block = block_options
            .iter()
            .find(|choice| choice.0 == draft.block_frames)
            .cloned();

        // Real devices as last enumerated by the daemon (cpal names, the same
        // strings the engine passes to `start_device_run`).
        let mut device_options = vec![Choice(
            String::new(),
            self.t(keys::SETTINGS_OUTPUT_DEFAULT).to_string(),
        )];
        device_options.extend(self.model.output_devices.iter().map(|device| {
            let label = if device.is_default {
                format!(
                    "{} ({})",
                    device.name,
                    self.t(keys::SETTINGS_OUTPUT_DEFAULT_MARK)
                )
            } else {
                device.name.clone()
            };
            Choice(device.name.clone(), label)
        }));
        let selected_device = device_options
            .iter()
            .find(|choice| choice.0 == draft.output_device)
            .cloned();

        // One row per bus: its own physical output, or the Monitor mix.
        let mut bus_rows = column![].spacing(6);
        let device_choices = self.bus_device_choices();
        for bus in self.model.buses() {
            let selected = device_choices
                .iter()
                .find(|choice| choice.0 == bus.output)
                .cloned();
            let id = bus.id.0;
            bus_rows = bus_rows.push(
                row![
                    text(bus.name.as_str()).width(Length::Fixed(80.0)),
                    pick_list(
                        device_choices.clone(),
                        selected,
                        move |choice: Choice<Option<String>>| Message::BusOutputSelected {
                            id,
                            device: choice.0,
                        }
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }

        let changed = draft.patch(config) != ConfigPatch::default();
        let mut apply = button(self.t(keys::COMMON_APPLY));
        if changed {
            apply = apply.on_press(Message::ApplyConfig);
        }

        column![
            text(self.t(keys::SETTINGS_TITLE)).size(20).font(bold()),
            row![
                text(self.t(keys::SETTINGS_LANGUAGE)),
                pick_list(
                    language_options,
                    selected_language,
                    |choice: Choice<String>| { Message::LanguageSelected(choice.0) }
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text(self.t(keys::SETTINGS_THEME)),
                pick_list(
                    theme_options,
                    selected_theme,
                    |choice: Choice<ConfigTheme>| { Message::ThemeSelected(choice.0) }
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text(self.t(keys::SETTINGS_BLOCK)),
                pick_list(block_options, selected_block, |choice: Choice<u32>| {
                    Message::BlockFramesSelected(choice.0)
                }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(self.t(keys::SETTINGS_BLOCK_NEXT_START)).size(11),
            row![
                text(self.t(keys::SETTINGS_OUTPUT_DEVICE)),
                pick_list(device_options, selected_device, |choice: Choice<String>| {
                    Message::OutputDeviceSelected(choice.0)
                }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(self.t(keys::SETTINGS_OUTPUT_ON_START)).size(11),
            rule::horizontal(1.0),
            text(self.t(keys::SETTINGS_BUS_OUTPUTS))
                .size(16)
                .font(bold()),
            text(self.t(keys::SETTINGS_BUS_OUTPUTS_HINT)).size(11),
            bus_rows,
            rule::horizontal(1.0),
            checkbox(config.system_capture)
                .label(self.t(keys::SETTINGS_SYSTEM_CAPTURE))
                .on_toggle(Message::SystemCaptureToggled),
            checkbox(config.mic_output)
                .label(self.t(keys::SETTINGS_MIC_OUTPUT))
                .on_toggle(Message::MicOutputToggled),
            rule::horizontal(1.0),
            row![
                text(self.t(keys::SETTINGS_SHORTCUT_PANIC)),
                text_input("", &draft.panic_shortcut).on_input(Message::PanicShortcutChanged),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text(self.t(keys::SETTINGS_SHORTCUT_HEAR)),
                text_input("", &draft.hear_stream_shortcut)
                    .on_input(Message::HearStreamShortcutChanged),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(self.t(keys::SETTINGS_SHORTCUT_HINT)).size(11),
            apply,
        ]
        .spacing(8)
        .padding(8)
        .into()
    }
}

fn bold() -> Font {
    Font {
        weight: iced::font::Weight::Bold,
        ..Font::DEFAULT
    }
}

/// Builds a preset from the live status snapshot (what Save stores).
fn preset_from_status(status: &StatusReport) -> l3o_core::Preset {
    l3o_core::Preset {
        name: String::new(),
        buses: status.buses.clone(),
        master: status.master,
    }
}

fn effect_label(spec: &EffectSpec) -> &'static str {
    match spec {
        EffectSpec::Gain { .. } => "Gain",
        EffectSpec::Pan { .. } => "Pan",
        EffectSpec::Balance { .. } => "Balance",
        EffectSpec::Width { .. } => "Width",
        EffectSpec::Eq { .. } => "EQ",
        EffectSpec::Compressor { .. } => "Compressor",
        EffectSpec::Gate { .. } => "Gate",
        EffectSpec::Limiter { .. } => "Limiter",
        EffectSpec::DeEsser { .. } => "De-esser",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_labels_cover_every_variant() {
        let eq = EffectSpec::Eq {
            bands: vec![],
            high_pass: None,
            low_pass: None,
        };
        let comp = EffectSpec::Compressor {
            threshold_db: -20.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            hold_ms: 0.0,
            makeup_db: 0.0,
        };
        let gate = EffectSpec::Gate {
            open_db: -50.0,
            close_db: -55.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            hold_ms: 0.0,
        };
        let lim = EffectSpec::Limiter {
            ceiling_db: -1.0,
            lookahead_ms: 1.0,
            release_ms: 50.0,
        };
        let de = EffectSpec::DeEsser {
            freq_hz: 6000.0,
            threshold_db: -30.0,
            ratio: 3.0,
            release_ms: 20.0,
        };
        let specs = [
            EffectSpec::Gain { gain_db: 0.0 },
            EffectSpec::Pan { pan: 0.0 },
            EffectSpec::Balance { balance: 0.0 },
            EffectSpec::Width { width: 1.0 },
            eq,
            comp,
            gate,
            lim,
            de,
        ];
        for spec in &specs {
            assert!(!effect_label(spec).is_empty());
        }
        assert_eq!(specs.len(), 9);
    }

    #[test]
    fn fader_normal_mapping_roundtrips() {
        assert_eq!(gain_to_normal(FADER_MIN_DB), 0.0);
        assert_eq!(gain_to_normal(FADER_MAX_DB), 1.0);
        assert_eq!(normal_to_gain(0.0), FADER_MIN_DB);
        assert_eq!(normal_to_gain(1.0), FADER_MAX_DB);
        for gain in [-60.0, -24.0, -12.0, 0.0, 6.0, 12.0] {
            let roundtrip = normal_to_gain(gain_to_normal(gain));
            assert!((roundtrip - gain).abs() < 1e-4, "{gain} -> {roundtrip}");
        }
        // Out-of-range values clamp instead of panicking.
        assert_eq!(normal_to_gain(2.0), FADER_MAX_DB);
        assert_eq!(gain_to_normal(-120.0), 0.0);
    }

    #[test]
    fn settings_draft_patch_only_carries_changes() {
        let config = Config::default();
        let draft = SettingsDraft::from(&config);
        assert_eq!(draft.patch(&config), ConfigPatch::default());

        let mut draft = SettingsDraft::from(&config);
        draft.language = "es".into();
        draft.output_device = "  usb-interface  ".into();
        let patch = draft.patch(&config);
        assert_eq!(patch.language.as_deref(), Some("es"));
        assert_eq!(patch.output_device, Some(Some("usb-interface".to_string())));
        assert_eq!(patch.theme, None);
        assert_eq!(patch.block_frames, None);
        assert_eq!(patch.shortcuts, None);
    }
}
