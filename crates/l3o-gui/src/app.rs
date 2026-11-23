//! The egui layer: renders [`GuiModel`] state and forwards user intents as
//! IPC requests. All decisions live in the model or the daemon; this file
//! only draws widgets and sends messages.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use l3o_core::{Bus, EffectSpec, Master, MixId, Send};
use l3o_daemon::config::{ConfigPatch, Theme};
use l3o_daemon::ipc::{EngineState, Request, StatusReport};

use crate::i18n::{self, keys};
use crate::model::{ConnState, Event, GuiModel, Tab};

/// Minimum interval between gain requests while a fader is dragged. The
/// final value is always sent on release.
const GAIN_THROTTLE: Duration = Duration::from_millis(40);

pub struct L3oApp {
    model: GuiModel,
    events: mpsc::Receiver<Event>,
    requests: mpsc::Sender<Request>,
    last_gain_sent: HashMap<u32, Instant>,
}

impl L3oApp {
    pub fn new(actor: crate::actor::Actor) -> Self {
        Self {
            model: GuiModel::default(),
            events: actor.events,
            requests: actor.requests,
            last_gain_sent: HashMap::new(),
        }
    }

    fn send(&self, request: Request) {
        let _ = self.requests.send(request);
    }

    fn drain_events(&mut self) {
        for event in self.events.try_iter() {
            self.model.apply(event);
        }
    }

    fn t(&self, key: &str) -> &'static str {
        i18n::t(self.model.language(), key)
    }

    fn apply_theme(&self, ctx: &egui::Context) {
        let theme = self
            .model
            .config
            .as_ref()
            .map(|c| c.theme)
            .unwrap_or(Theme::Dark);
        match theme {
            Theme::Dark => ctx.set_theme(egui::Theme::Dark),
            Theme::Light => ctx.set_theme(egui::Theme::Light),
        }
    }

    /// Keyboard shortcuts (see [`crate::model::shortcut_for`]). Skipped
    /// while a text field has focus so typing never triggers audio actions.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        use crate::model::{Shortcut, shortcut_for};
        let mut fired: Vec<Shortcut> = Vec::new();
        ctx.input_mut(|input| {
            for key in [
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::H,
                egui::Key::P,
            ] {
                let modifiers = if matches!(key, egui::Key::H | egui::Key::P) {
                    egui::Modifiers::CTRL
                } else {
                    egui::Modifiers::NONE
                };
                if input.consume_key(modifiers, key)
                    && let Some(shortcut) = shortcut_for(key.name(), modifiers.ctrl)
                {
                    fired.push(shortcut);
                }
            }
        });
        for shortcut in fired {
            if let Some(request) = self.model.apply_shortcut(shortcut) {
                self.send(request);
            }
        }
    }
}

impl eframe::App for L3oApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.apply_theme(ctx);
        self.handle_shortcuts(ctx);

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            top_bar(self, ui);
        });
        if let Some(message) = self.model.banner.clone() {
            egui::TopBottomPanel::bottom("banner").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::LIGHT_RED, &message);
                    if ui.button(self.t(keys::BANNER_DISMISSED)).clicked() {
                        self.model.banner = None;
                    }
                });
            });
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.model.panicked() {
                panic_strip(self, ui);
            }
            if !self.model.connected() {
                disconnected(self, ui);
                return;
            }
            match self.model.tab {
                Tab::Mixer => mixer_view(self, ui),
                Tab::Rack => rack_view(self, ui),
                Tab::Presets => presets_view(self, ui),
                Tab::Settings => settings_view(self, ui),
            }
        });

        // Keep repainting so meter pushes animate at ~30 fps without input.
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

fn top_bar(app: &mut L3oApp, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        // Connection indicator.
        let (dot, label) = match &app.model.conn {
            ConnState::Connected => (
                egui::Color32::from_rgb(80, 200, 100),
                app.t(keys::ENGINE_RUNNING).to_string(),
            ),
            ConnState::Connecting => (
                egui::Color32::GRAY,
                app.t(keys::CONN_CONNECTING).to_string(),
            ),
            ConnState::Reconnecting { attempt } => (
                egui::Color32::YELLOW,
                format!("{} (#{attempt})", app.t(keys::CONN_RETRYING)),
            ),
            ConnState::Unavailable => (
                egui::Color32::LIGHT_RED,
                app.t(keys::CONN_UNAVAILABLE).to_string(),
            ),
        };
        ui.colored_label(dot, "●");
        ui.label(label);

        ui.separator();

        // Engine start/stop.
        match app.model.engine() {
            Some(EngineState::Running) => {
                if ui.button(app.t(keys::ENGINE_STOP)).clicked() {
                    app.send(Request::EngineStop);
                }
            }
            _ => {
                if ui.button(app.t(keys::ENGINE_START)).clicked() {
                    app.send(Request::EngineStart);
                }
            }
        }

        ui.separator();

        // Hear the stream toggle.
        let hear = app.model.hear_stream();
        if ui
            .selectable_label(hear, app.t(keys::ACTION_HEAR_STREAM))
            .clicked()
        {
            app.send(Request::HearStream { enabled: !hear });
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Global panic: prominent, one click, reversible.
            if app.model.panicked() {
                if ui
                    .button(egui::RichText::new(app.t(keys::ACTION_PANIC_CLEAR)).strong())
                    .clicked()
                {
                    app.send(Request::PanicClear);
                }
            } else if ui
                .button(
                    egui::RichText::new(app.t(keys::ACTION_PANIC))
                        .color(egui::Color32::WHITE)
                        .background_color(egui::Color32::from_rgb(180, 30, 30)),
                )
                .clicked()
            {
                app.send(Request::Panic);
            }
        });

        ui.separator();

        // Tabs.
        for (tab, label_key) in [
            (Tab::Mixer, keys::TAB_MIXER),
            (Tab::Rack, keys::TAB_RACK),
            (Tab::Presets, keys::TAB_PRESETS),
            (Tab::Settings, keys::TAB_SETTINGS),
        ] {
            if ui
                .selectable_label(app.model.tab == tab, app.t(label_key))
                .clicked()
            {
                app.model.tab = tab;
            }
        }
    });
}

fn panic_strip(app: &L3oApp, ui: &mut egui::Ui) {
    ui.add_space(4.0);
    ui.painter().rect_filled(
        ui.available_rect_before_wrap(),
        4.0,
        egui::Color32::from_rgb(140, 20, 20),
    );
    ui.colored_label(
        egui::Color32::WHITE,
        egui::RichText::new(format!("⚠ {}", app.t(keys::ACTION_PANICKED))).strong(),
    );
    ui.add_space(4.0);
}

fn disconnected(app: &L3oApp, ui: &mut egui::Ui) {
    ui.centered_and_justified(|ui| {
        ui.heading(app.t(keys::CONN_UNAVAILABLE));
    });
}

fn mixer_view(app: &mut L3oApp, ui: &mut egui::Ui) {
    let buses = app.model.buses().to_vec();
    if buses.is_empty() {
        ui.label(app.t(keys::CONN_CONNECTING));
        return;
    }
    let sources = app
        .model
        .status
        .as_ref()
        .and_then(|s| s.sources.clone())
        .unwrap_or_default();

    ui.horizontal_wrapped(|ui| {
        for bus in &buses {
            strip(app, ui, bus, &sources);
        }
    });

    ui.separator();
    ui.horizontal(|ui| {
        if let Some(master) = app.model.master().copied() {
            master_section(app, ui, master);
        }
    });
}

fn strip(app: &mut L3oApp, ui: &mut egui::Ui, bus: &Bus, sources: &[l3o_io::SourceSnapshot]) {
    let peak = sources
        .iter()
        .find(|s| s.bus == bus.id.0)
        .map(|s| s.peak)
        .unwrap_or(0.0);

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(96.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(&bus.name).strong());
            ui.add(
                egui::ProgressBar::new(peak.clamp(0.0, 1.0))
                    .desired_height(6.0)
                    .fill(egui::Color32::from_rgb(90, 170, 255)),
            );

            // Fader.
            let mut gain_db = bus.gain_db;
            let fader = egui::Slider::new(&mut gain_db, -60.0..=12.0)
                .vertical()
                .suffix(" dB");
            let response = ui.add_sized([40.0, 140.0], fader);
            if response.changed() {
                let last = app.last_gain_sent.get(&bus.id.0).copied();
                let due = last.is_none_or(|t| t.elapsed() >= GAIN_THROTTLE);
                if due {
                    app.last_gain_sent.insert(bus.id.0, Instant::now());
                    app.send(Request::SetBusGain {
                        id: bus.id.0,
                        gain_db,
                        muted: bus.muted,
                    });
                }
            }
            if response.drag_stopped() {
                app.last_gain_sent.insert(bus.id.0, Instant::now());
                app.send(Request::SetBusGain {
                    id: bus.id.0,
                    gain_db,
                    muted: bus.muted,
                });
            }

            // Mute.
            let mut muted = bus.muted;
            if ui.checkbox(&mut muted, app.t(keys::MIXER_MUTE)).changed() {
                app.send(Request::SetBusGain {
                    id: bus.id.0,
                    gain_db: bus.gain_db,
                    muted,
                });
            }

            send_control(app, ui, bus, MixId::Monitor, keys::MIXER_SEND_MONITOR);
            send_control(app, ui, bus, MixId::Stream, keys::MIXER_SEND_STREAM);
        });
    });
}

fn send_control(app: &mut L3oApp, ui: &mut egui::Ui, bus: &Bus, mix: MixId, label: &str) {
    let send = bus.sends.send(mix);
    let mut enabled = send.enabled;
    let mut gain_db = send.gain_db;
    ui.horizontal(|ui| {
        ui.checkbox(&mut enabled, "");
        ui.add_enabled_ui(enabled, |ui| {
            ui.label(label);
            if ui
                .add(egui::Slider::new(&mut gain_db, -24.0..=12.0).suffix(""))
                .changed()
            {
                app.send(Request::SetBusSend {
                    id: bus.id.0,
                    mix,
                    send: Send { enabled, gain_db },
                });
            }
        });
    });
    // Checkbox change is captured after the closure.
    if enabled != send.enabled {
        app.send(Request::SetBusSend {
            id: bus.id.0,
            mix,
            send: Send { enabled, gain_db },
        });
    }
}

fn master_section(app: &mut L3oApp, ui: &mut egui::Ui, master: Master) {
    for (mix, gain, muted, title_key) in [
        (
            MixId::Monitor,
            master.monitor_gain_db,
            master.monitor_muted,
            keys::MIXER_MASTER_MONITOR,
        ),
        (
            MixId::Stream,
            master.stream_gain_db,
            master.stream_muted,
            keys::MIXER_MASTER_STREAM,
        ),
    ] {
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(app.t(title_key)).strong());
            let mut gain_db = gain;
            let mut is_muted = muted;
            if ui
                .add(egui::Slider::new(&mut gain_db, -60.0..=12.0).suffix(" dB"))
                .changed()
            {
                let next = master_with(app, mix, gain_db, is_muted);
                app.send(Request::SetMaster { master: next });
            }
            if ui
                .checkbox(&mut is_muted, app.t(keys::MIXER_MUTE))
                .changed()
            {
                let next = master_with(app, mix, gain_db, is_muted);
                app.send(Request::SetMaster { master: next });
            }
        });
    }
}

/// Builds the next master, applying one control's change to the snapshot.
fn master_with(app: &L3oApp, mix: MixId, gain_db: f32, muted: bool) -> Master {
    let mut next = app.model.master().copied().unwrap_or_default();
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

fn rack_view(app: &mut L3oApp, ui: &mut egui::Ui) {
    let buses = app.model.buses().to_vec();
    if buses.is_empty() {
        ui.label(app.t(keys::CONN_CONNECTING));
        return;
    }

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(app.t(keys::RACK_TITLE)).heading());
        let mut selected = app.model.rack_bus;
        egui::ComboBox::from_id_salt("rack_bus")
            .selected_text(
                buses
                    .iter()
                    .find(|b| b.id.0 == selected)
                    .map(|b| b.name.clone())
                    .unwrap_or_default(),
            )
            .show_ui(ui, |ui| {
                for bus in &buses {
                    ui.selectable_value(&mut selected, bus.id.0, bus.name.as_str());
                }
            });
        app.model.rack_bus = selected;
    });

    let Some(bus) = buses.iter().find(|b| b.id.0 == app.model.rack_bus).cloned() else {
        return;
    };

    let mut chain_bypassed = bus.chain_bypassed;
    if ui
        .checkbox(&mut chain_bypassed, app.t(keys::RACK_BYPASS_CHAIN))
        .changed()
    {
        app.send(Request::SetChainBypass {
            id: bus.id.0,
            bypassed: chain_bypassed,
        });
    }

    if bus.effects.is_empty() {
        ui.label(app.t(keys::RACK_EMPTY));
        return;
    }

    let count = bus.effects.len();
    for (index, spec) in bus.effects.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(effect_label(spec));
            if ui
                .add_enabled_ui(!chain_bypassed, |ui| {
                    ui.small_button(format!("↑ {}", app.t(keys::RACK_MOVE_UP)))
                })
                .inner
                .clicked()
                && index > 0
            {
                reorder(app, &bus, index, index - 1);
            }
            if ui
                .add_enabled_ui(!chain_bypassed, |ui| {
                    ui.small_button(format!("↓ {}", app.t(keys::RACK_MOVE_DOWN)))
                })
                .inner
                .clicked()
                && index + 1 < count
            {
                reorder(app, &bus, index, index + 1);
            }
        });
    }

    if ui.button(app.t(keys::RACK_RESET)).clicked() {
        app.send(Request::ResetChain { id: bus.id.0 });
    }
}

/// Sends a reorder that swaps `from` and `to` in the current chain.
fn reorder(app: &L3oApp, bus: &Bus, from: usize, to: usize) {
    let mut order: Vec<u16> = (0..bus.effects.len() as u16).collect();
    order.swap(from, to);
    app.send(Request::ReorderChain {
        id: bus.id.0,
        order,
    });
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

fn presets_view(app: &mut L3oApp, ui: &mut egui::Ui) {
    ui.label(egui::RichText::new(app.t(keys::PRESETS_TITLE)).heading());

    if app.model.presets.is_empty() {
        ui.label(app.t(keys::PRESETS_EMPTY));
    } else {
        for name in app.model.presets.clone() {
            ui.horizontal(|ui| {
                ui.label(&name);
                if ui.button(app.t(keys::PRESETS_LOAD)).clicked() {
                    app.send(Request::LoadPreset { name: name.clone() });
                }
                if ui.button(app.t(keys::PRESETS_DELETE)).clicked() {
                    app.send(Request::RemovePreset { name: name.clone() });
                }
            });
        }
    }

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(app.t(keys::PRESETS_SAVE));
        ui.text_edit_singleline(&mut app.model.preset_draft);
        let name = app.model.preset_draft.trim().to_string();
        if ui
            .add_enabled(
                !name.is_empty(),
                egui::Button::new(app.t(keys::COMMON_SAVE)),
            )
            .clicked()
        {
            let Some(status) = app.model.status.clone() else {
                return;
            };
            app.send(Request::SavePreset {
                name: name.clone(),
                preset: preset_from_status(&status),
            });
            app.model.preset_draft.clear();
        }
    });
}

/// Builds a preset from the live status snapshot (what Save stores).
fn preset_from_status(status: &StatusReport) -> l3o_core::Preset {
    l3o_core::Preset {
        name: String::new(),
        buses: status.buses.clone(),
        master: status.master,
    }
}

fn settings_view(app: &mut L3oApp, ui: &mut egui::Ui) {
    ui.label(egui::RichText::new(app.t(keys::SETTINGS_TITLE)).heading());

    let Some(config) = app.model.config.clone() else {
        ui.label(app.t(keys::CONN_CONNECTING));
        return;
    };

    let mut patch = ConfigPatch::default();

    // Language.
    let mut lang = config.language.clone();
    egui::ComboBox::from_id_salt("language")
        .selected_text(lang.clone())
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut lang, "en".to_string(), "English");
            ui.selectable_value(&mut lang, "es".to_string(), "Español");
        });
    if lang != config.language {
        patch.language = Some(lang);
    }

    // Theme.
    let mut theme = config.theme;
    egui::ComboBox::from_id_salt("theme")
        .selected_text(match theme {
            Theme::Dark => app.t(keys::SETTINGS_THEME_DARK),
            Theme::Light => app.t(keys::SETTINGS_THEME_LIGHT),
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut theme, Theme::Dark, app.t(keys::SETTINGS_THEME_DARK));
            ui.selectable_value(&mut theme, Theme::Light, app.t(keys::SETTINGS_THEME_LIGHT));
        });
    if theme != config.theme {
        patch.theme = Some(theme);
    }

    // Block size (applies at next engine start).
    let mut block = config.block_frames;
    egui::ComboBox::from_id_salt("block")
        .selected_text(block.to_string())
        .show_ui(ui, |ui| {
            for value in [128u32, 256] {
                ui.selectable_value(&mut block, value, value.to_string());
            }
        });
    if block != config.block_frames {
        patch.block_frames = Some(block);
    }
    ui.small(app.t(keys::SETTINGS_BLOCK_NEXT_START));

    // Output device (empty = system default).
    ui.horizontal(|ui| {
        ui.label(app.t(keys::SETTINGS_OUTPUT_DEVICE));
        let mut device = config.output_device.clone().unwrap_or_default();
        ui.text_edit_singleline(&mut device);
        let trimmed = device.trim().to_string();
        let next: Option<String> = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        if next != config.output_device {
            patch.output_device = Some(next);
        }
    });

    // Shortcuts (registration arrives with tray/hotkey support; stored now).
    ui.horizontal(|ui| {
        ui.label(app.t(keys::SETTINGS_SHORTCUT_PANIC));
        let mut panic_key = config.shortcuts.panic.clone().unwrap_or_default();
        ui.text_edit_singleline(&mut panic_key);
        let next = if panic_key.trim().is_empty() {
            None
        } else {
            Some(panic_key.trim().to_string())
        };
        if next != config.shortcuts.panic {
            patch.shortcuts = Some(l3o_daemon::config::Shortcuts {
                panic: next,
                ..config.shortcuts.clone()
            });
        }
    });
    ui.horizontal(|ui| {
        ui.label(app.t(keys::SETTINGS_SHORTCUT_HEAR));
        let mut hear_key = config.shortcuts.hear_stream.clone().unwrap_or_default();
        ui.text_edit_singleline(&mut hear_key);
        let next = if hear_key.trim().is_empty() {
            None
        } else {
            Some(hear_key.trim().to_string())
        };
        if next != config.shortcuts.hear_stream {
            patch.shortcuts = Some(l3o_daemon::config::Shortcuts {
                hear_stream: next,
                ..config.shortcuts.clone()
            });
        }
    });
    ui.small(app.t(keys::SETTINGS_SHORTCUT_HINT));

    let changed = patch != ConfigPatch::default();
    if ui
        .add_enabled(changed, egui::Button::new(app.t(keys::COMMON_APPLY)))
        .clicked()
    {
        app.send(Request::SetConfig { patch });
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
}
