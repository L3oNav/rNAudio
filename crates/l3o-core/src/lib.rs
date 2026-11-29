//! Core domain model for L3O Audio.
//!
//! Deliberately free of platform and audio-API code so it can be tested on
//! every target and reused by the daemon, the GUI and the CLI.
//!
//! # Contents
//!
//! - `Bus`, `Sends`, `Send`, `Master` and `Preset`: the complete mixer state
//!   the daemon persists and the engine applies.
//! - [`effects`]: serializable `EffectSpec` values plus their validation, so a
//!   malformed chain is rejected before it reaches the audio callback.
//! - [`gain`]: dB <-> linear conversion with the shared silence floor.
//!
//! # How it is built
//!
//! Plain `serde` structs and enums; the only logic is validation
//! (`Preset::validate` rejects duplicate bus ids, non-finite or out-of-range
//! gains, and over-long device names). Everything is `Serialize +
//! Deserialize` because presets and status reports cross the daemon socket as
//! JSON. No I/O, no threads, no media types: those live in `l3o-io`,
//! `l3o-engine` and `l3o-pw`.
//!
//! Fixed points the other crates rely on: `CANONICAL_SAMPLE_RATE` (48 kHz),
//! `MAX_CHANNELS` (stereo) and the `MIN_GAIN_DB`/`MAX_GAIN_DB` range.


use serde::{Deserialize, Serialize};

pub mod effects;
pub mod gain;

pub use effects::{
    EffectError, EffectSpec, EqBand, EqFilter, MAX_CHAIN_EFFECTS, mic_chain, validate_chain,
};
pub use gain::{db_to_linear, linear_to_db};

/// Maximum supported per-bus/master gain, in dB.
pub const MAX_GAIN_DB: f32 = 24.0;

/// Minimum supported per-bus/master gain, in dB.
pub const MIN_GAIN_DB: f32 = -144.0;

/// Everything inside the engine runs at this rate. Device rates are converted
/// at the I/O boundary.
pub const CANONICAL_SAMPLE_RATE: u32 = 48_000;

/// Stereo for v1. Multichannel layouts come later.
pub const MAX_CHANNELS: usize = 2;

/// Upper bound for an output device name stored in a preset.
pub const MAX_DEVICE_NAME_LEN: usize = 256;

/// Stable identifier for a mixer channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BusId(pub u32);

/// The two output mixes of Streamer Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MixId {
    /// What the operator hears (headphones/speakers).
    Monitor,
    /// What the audience hears (OBS / capture software).
    Stream,
}

impl MixId {
    pub const ALL: [MixId; 2] = [MixId::Monitor, MixId::Stream];

    pub fn label(self) -> &'static str {
        match self {
            MixId::Monitor => "Monitor",
            MixId::Stream => "Stream",
        }
    }
}

/// Routing of one bus into one mix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Send {
    pub enabled: bool,
    pub gain_db: f32,
}

impl Send {
    pub const UNITY: Self = Self {
        enabled: true,
        gain_db: 0.0,
    };

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            gain_db: 0.0,
        }
    }

    pub fn linear_gain(self) -> f32 {
        if self.enabled {
            db_to_linear(self.gain_db)
        } else {
            0.0
        }
    }
}

impl Default for Send {
    fn default() -> Self {
        Self::UNITY
    }
}

/// Per-bus send configuration for both mixes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sends {
    pub monitor: Send,
    pub stream: Send,
}

impl Default for Sends {
    fn default() -> Self {
        Self {
            monitor: Send::UNITY,
            stream: Send::UNITY,
        }
    }
}

impl Sends {
    pub fn send(&self, mix: MixId) -> Send {
        match mix {
            MixId::Monitor => self.monitor,
            MixId::Stream => self.stream,
        }
    }

    pub fn send_mut(&mut self, mix: MixId) -> &mut Send {
        match mix {
            MixId::Monitor => &mut self.monitor,
            MixId::Stream => &mut self.stream,
        }
    }
}

/// One mixer channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bus {
    pub id: BusId,
    pub name: String,
    pub gain_db: f32,
    pub muted: bool,
    pub sends: Sends,
    /// Ordered built-in effects. Empty for most buses by default; the Mic
    /// bus carries the MVP chain. `default` keeps old presets loadable.
    #[serde(default)]
    pub effects: Vec<EffectSpec>,
    /// Whole-chain bypass; persisted so a loaded preset restores the exact
    /// rack state the user saved. `default` keeps old presets loadable.
    #[serde(default)]
    pub chain_bypassed: bool,
    /// Physical output device this bus is played on instead of the Monitor
    /// mix. `None` keeps the bus in the Monitor/Stream mixes (the default).
    /// `default` keeps old presets loadable.
    #[serde(default)]
    pub output: Option<String>,
}

impl Bus {
    pub fn new(id: u32, name: impl Into<String>) -> Self {
        Self {
            id: BusId(id),
            name: name.into(),
            gain_db: 0.0,
            muted: false,
            sends: Sends::default(),
            effects: Vec::new(),
            chain_bypassed: false,
            output: None,
        }
    }

    pub fn linear_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            db_to_linear(self.gain_db)
        }
    }
}

/// Master settings for both mixes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Master {
    pub monitor_gain_db: f32,
    pub stream_gain_db: f32,
    pub monitor_muted: bool,
    pub stream_muted: bool,
}

impl Default for Master {
    fn default() -> Self {
        Self {
            monitor_gain_db: 0.0,
            stream_gain_db: 0.0,
            monitor_muted: false,
            stream_muted: false,
        }
    }
}

impl Master {
    pub fn linear_gain(&self, mix: MixId) -> f32 {
        let (db, muted) = match mix {
            MixId::Monitor => (self.monitor_gain_db, self.monitor_muted),
            MixId::Stream => (self.stream_gain_db, self.stream_muted),
        };
        if muted { 0.0 } else { db_to_linear(db) }
    }
}

/// A complete mixer state that can be persisted and restored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub buses: Vec<Bus>,
    pub master: Master,
}

impl Preset {
    /// The default channel layout, modelled after Sonar's Streamer Mode.
    pub fn default_layout() -> Self {
        let mut buses = vec![
            Bus::new(0, "Game"),
            Bus::new(1, "Chat"),
            Bus::new(2, "Media"),
            Bus::new(3, "Aux"),
            Bus::new(4, "Mic"),
            Bus::new(5, "System"),
        ];
        buses[4].effects = effects::mic_chain();
        Self {
            name: "Default".to_string(),
            buses,
            master: Master::default(),
        }
    }

    /// Validates everything the engine needs before it can run.
    ///
    /// Rejects duplicate bus IDs and non-finite or out-of-range gains so the
    /// audio callback never sees malformed state.
    pub fn validate(&self) -> Result<(), PresetError> {
        let mut ids = std::collections::BTreeSet::new();
        for bus in &self.buses {
            if !ids.insert(bus.id.0) {
                return Err(PresetError::DuplicateBusId(bus.id.0));
            }
            check_gain("bus gain", bus.gain_db)?;
            check_gain("monitor send", bus.sends.monitor.gain_db)?;
            check_gain("stream send", bus.sends.stream.gain_db)?;
            if let Some(output) = &bus.output {
                check_device_name(output)?;
            }
            effects::validate_chain(&bus.effects)?;
        }
        check_gain("master monitor gain", self.master.monitor_gain_db)?;
        check_gain("master stream gain", self.master.stream_gain_db)?;
        Ok(())
    }

    pub fn bus(&self, id: BusId) -> Option<&Bus> {
        self.buses.iter().find(|bus| bus.id == id)
    }

    pub fn bus_mut(&mut self, id: BusId) -> Option<&mut Bus> {
        self.buses.iter_mut().find(|bus| bus.id == id)
    }
}

fn check_gain(what: &str, db: f32) -> Result<(), PresetError> {
    if !db.is_finite() || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&db) {
        return Err(PresetError::InvalidGain(format!("{what}: {db}")));
    }
    Ok(())
}

/// Device names come from cpal, so they are opaque strings; reject the two
/// shapes that cannot be a device name (empty/blanks and control characters)
/// and cap the length so a preset stays bounded.
fn check_device_name(name: &str) -> Result<(), PresetError> {
    if name.trim().is_empty()
        || name.len() > MAX_DEVICE_NAME_LEN
        || name.chars().any(char::is_control)
    {
        return Err(PresetError::InvalidDeviceName(name.to_string()));
    }
    Ok(())
}

/// Why a preset cannot be used by the engine.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PresetError {
    #[error("duplicate bus id: {0}")]
    DuplicateBusId(u32),

    #[error("invalid gain: {0}")]
    InvalidGain(String),

    #[error("invalid effect chain: {0}")]
    InvalidEffects(#[from] EffectError),

    #[error("invalid output device name: {0:?}")]
    InvalidDeviceName(String),
}

impl Default for Preset {
    fn default() -> Self {
        Self::default_layout()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_has_sonar_channels() {
        let preset = Preset::default();
        let names: Vec<_> = preset.buses.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Game", "Chat", "Media", "Aux", "Mic", "System"]);
    }

    #[test]
    fn default_layout_mic_bus_has_the_mvp_chain() {
        let preset = Preset::default();
        assert_eq!(preset.bus(BusId(4)).unwrap().effects.len(), 5);
        assert!(preset.buses[0].effects.is_empty());
        assert_eq!(preset.validate(), Ok(()));
    }

    #[test]
    fn old_preset_json_without_effects_field_still_loads() {
        let json = r#"{
            "name": "Old",
            "buses": [
                {
                    "id": 0,
                    "name": "Game",
                    "gain_db": 0.0,
                    "muted": false,
                    "sends": {
                        "monitor": { "enabled": true, "gain_db": 0.0 },
                        "stream": { "enabled": true, "gain_db": 0.0 }
                    }
                }
            ],
            "master": {
                "monitor_gain_db": 0.0,
                "stream_gain_db": 0.0,
                "monitor_muted": false,
                "stream_muted": false
            }
        }"#;
        let preset: Preset = serde_json::from_str(json).unwrap();
        assert!(preset.buses[0].effects.is_empty());
        assert_eq!(preset.validate(), Ok(()));
    }

    #[test]
    fn preset_with_invalid_effect_fails_validation() {
        let mut preset = Preset::default();
        preset.buses[0].effects = vec![EffectSpec::Pan { pan: 5.0 }];
        assert!(preset.validate().is_err());
    }

    #[test]
    fn muted_bus_is_silent() {
        let mut bus = Bus::new(0, "Game");
        bus.muted = true;
        assert_eq!(bus.linear_gain(), 0.0);
    }

    #[test]
    fn disabling_a_send_zeroes_its_gain() {
        let mut sends = Sends::default();
        sends.stream.enabled = false;
        assert_eq!(sends.send(MixId::Stream).linear_gain(), 0.0);
        assert!(sends.send(MixId::Monitor).linear_gain() > 0.0);
    }

    #[test]
    fn master_mute_applies_per_mix() {
        let master = Master {
            stream_muted: true,
            ..Master::default()
        };
        assert_eq!(master.linear_gain(MixId::Stream), 0.0);
        assert_eq!(master.linear_gain(MixId::Monitor), 1.0);
    }

    #[test]
    fn preset_lookup_works() {
        let mut preset = Preset::default();
        assert_eq!(preset.bus(BusId(2)).unwrap().name, "Media");
        preset.bus_mut(BusId(2)).unwrap().name = "Music".into();
        assert_eq!(preset.bus(BusId(2)).unwrap().name, "Music");
    }

    #[test]
    fn validate_accepts_default_layout() {
        assert_eq!(Preset::default().validate(), Ok(()));
    }

    #[test]
    fn validate_rejects_duplicate_bus_ids() {
        let mut preset = Preset::default();
        preset.buses.push(Bus::new(0, "Duplicate"));
        assert_eq!(preset.validate(), Err(PresetError::DuplicateBusId(0)));
    }

    #[test]
    fn validate_rejects_bad_output_device_names() {
        let mut preset = Preset::default();
        preset.buses[0].output = Some("   ".into());
        assert!(matches!(
            preset.validate(),
            Err(PresetError::InvalidDeviceName(_))
        ));

        let mut preset = Preset::default();
        preset.buses[0].output = Some("bad\u{7}name".into());
        assert!(matches!(
            preset.validate(),
            Err(PresetError::InvalidDeviceName(_))
        ));

        // A real cpal name (spaces, dash, digits) is accepted.
        let mut preset = Preset::default();
        preset.buses[0].output = Some("Analog Output - Razer".into());
        assert_eq!(preset.validate(), Ok(()));
    }

    #[test]
    fn validate_rejects_non_finite_and_out_of_range_gains() {
        let mut preset = Preset::default();
        preset.buses[0].gain_db = f32::NAN;
        assert!(matches!(
            preset.validate(),
            Err(PresetError::InvalidGain(_))
        ));

        let mut preset = Preset::default();
        preset.master.stream_gain_db = 60.0;
        assert!(matches!(
            preset.validate(),
            Err(PresetError::InvalidGain(_))
        ));
    }
}
