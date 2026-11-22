//! Preset storage: daemon-owned JSON files under `<config>/l3o/presets/`.
//!
//! Presets are the only mixer state that persists; clients (GUI, CLI) ask
//! the daemon to load or save them and never touch the files directly —
//! the daemon is the single writer, so corruption and interleaved writes
//! cannot come from client races. File writes go through
//! [`crate::config::atomic_write`].

use std::path::PathBuf;

use l3o_core::{Preset, PresetError};

use crate::config::{DataDirs, atomic_write};

pub const MAX_PRESET_NAME_LEN: usize = 64;
/// List responses stay bounded even if someone fills the directory by hand.
pub const MAX_LISTED_PRESETS: usize = 128;

#[derive(Debug, Clone)]
pub struct PresetStore {
    dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PresetStoreError {
    #[error("invalid preset name: {0}")]
    Name(String),

    #[error("preset {0:?} already exists")]
    Exists(String),

    #[error("preset {0:?} not found")]
    NotFound(String),

    #[error("io error: {0}")]
    Io(String),

    #[error("preset file is not valid JSON: {0}")]
    Syntax(String),

    #[error("preset is invalid: {0}")]
    Invalid(#[from] PresetError),
}

impl PresetStore {
    pub fn new(dirs: &DataDirs) -> Self {
        Self {
            dir: dirs.presets_dir(),
        }
    }

    pub fn load(&self, name: &str) -> Result<Preset, PresetStoreError> {
        let name = validated_name(name)?;
        let path = self.path(&name);
        let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => PresetStoreError::NotFound(name.clone()),
            _ => PresetStoreError::Io(e.to_string()),
        })?;
        let preset: Preset =
            serde_json::from_str(&text).map_err(|e| PresetStoreError::Syntax(e.to_string()))?;
        preset.validate()?;
        Ok(preset)
    }

    /// Writes a new preset. Existing names must be removed first so an
    /// accidental overwrite is always an explicit operation.
    pub fn save_new(&self, name: &str, preset: &Preset) -> Result<(), PresetStoreError> {
        let name = validated_name(name)?;
        preset.validate()?;
        if self.path(&name).exists() {
            return Err(PresetStoreError::Exists(name));
        }
        self.write(&name, preset)
    }

    /// Replaces an existing preset (or creates it).
    pub fn save_overwrite(&self, name: &str, preset: &Preset) -> Result<(), PresetStoreError> {
        let name = validated_name(name)?;
        preset.validate()?;
        self.write(&name, preset)
    }

    pub fn remove(&self, name: &str) -> Result<(), PresetStoreError> {
        let name = validated_name(name)?;
        let path = self.path(&name);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(PresetStoreError::NotFound(name))
            }
            Err(e) => Err(PresetStoreError::Io(e.to_string())),
        }
    }

    pub fn list(&self) -> Result<Vec<String>, PresetStoreError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(PresetStoreError::Io(e.to_string())),
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension()? != "json" {
                    return None;
                }
                let stem = path.file_stem()?.to_str()?.to_string();
                validated_name(&stem).ok()
            })
            .take(MAX_LISTED_PRESETS + 1)
            .collect();
        names.sort();
        names.truncate(MAX_LISTED_PRESETS);
        Ok(names)
    }

    fn write(&self, name: &str, preset: &Preset) -> Result<(), PresetStoreError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| PresetStoreError::Io(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let text = serde_json::to_string_pretty(preset)
            .map_err(|e| PresetStoreError::Syntax(e.to_string()))?;
        atomic_write(&self.path(name), text.as_bytes())
            .map_err(|e| PresetStoreError::Io(e.to_string()))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }
}

/// Names are data, never paths: a strict charset keeps them filesystem-safe
/// on every platform and makes the wire/CLI surface unambiguous.
pub fn validated_name(name: &str) -> Result<String, PresetStoreError> {
    if name.is_empty() {
        return Err(PresetStoreError::Name("empty".into()));
    }
    if name == "." || name == ".." {
        return Err(PresetStoreError::Name("reserved".into()));
    }
    if name.len() > MAX_PRESET_NAME_LEN {
        return Err(PresetStoreError::Name(format!(
            "longer than {MAX_PRESET_NAME_LEN} characters"
        )));
    }
    let ok = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'));
    if !ok {
        return Err(PresetStoreError::Name(
            "only letters, digits, space, _ and - allowed".into(),
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use l3o_core::BusId;

    fn store(tag: &str) -> (PresetStore, DataDirs) {
        let dirs = DataDirs::temp(tag);
        (PresetStore::new(&dirs), dirs)
    }

    #[test]
    fn save_load_list_remove_round_trip() {
        let (store, dirs) = store("roundtrip");
        let preset = Preset::default();
        store.save_new("My Stream", &preset).unwrap();
        store.save_new("night-mode_2", &preset).unwrap();

        assert_eq!(store.list().unwrap(), vec!["My Stream", "night-mode_2"]);
        let loaded = store.load("My Stream").unwrap();
        assert_eq!(loaded, preset);

        store.remove("My Stream").unwrap();
        assert_eq!(store.list().unwrap(), vec!["night-mode_2"]);
        assert!(matches!(
            store.load("My Stream"),
            Err(PresetStoreError::NotFound(_))
        ));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn overwrite_requires_existing_and_new_rejects_duplicates() {
        let (store, dirs) = store("overwrite");
        let preset = Preset::default();
        store.save_new("a", &preset).unwrap();
        assert!(matches!(
            store.save_new("a", &preset),
            Err(PresetStoreError::Exists(_))
        ));
        // Overwrite path works and validates content.
        let mut edited = preset.clone();
        edited.bus_mut(BusId(0)).unwrap().gain_db = -3.0;
        store.save_overwrite("a", &edited).unwrap();
        assert_eq!(store.load("a").unwrap(), edited);
        // Overwrite of a missing name creates it.
        store.save_overwrite("b", &preset).unwrap();
        assert_eq!(store.list().unwrap(), vec!["a", "b"]);
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn names_are_validated_data_never_paths() {
        for bad in ["", ".", "..", "a/b", "..\\x", "x;y", "x`y", &"x".repeat(65)] {
            assert!(validated_name(bad).is_err(), "{bad:?} must be rejected");
        }
        for good in ["Default", "my preset", "a-b_c 1"] {
            assert!(validated_name(good).is_ok(), "{good:?} must pass");
        }
    }

    #[test]
    fn invalid_preset_is_rejected_on_save_and_load() {
        let (store, dirs) = store("invalid");
        let mut bad = Preset::default();
        bad.bus_mut(BusId(0)).unwrap().gain_db = f32::NAN;
        assert!(matches!(
            store.save_new("bad", &bad),
            Err(PresetStoreError::Invalid(_))
        ));
        assert_eq!(
            store.list().unwrap(),
            Vec::<String>::new(),
            "nothing written"
        );

        // Hand-corrupt a file: load must fail, not panic.
        store.save_new("corrupt", &Preset::default()).unwrap();
        let path = dirs.presets_dir().join("corrupt.json");
        std::fs::write(&path, "{\"name\": 42}").unwrap();
        assert!(matches!(
            store.load("corrupt"),
            Err(PresetStoreError::Syntax(_))
        ));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn list_ignores_non_json_and_survives_missing_dir() {
        let (store, dirs) = store("list");
        assert_eq!(store.list().unwrap(), Vec::<String>::new());
        store.save_new("ok", &Preset::default()).unwrap();
        std::fs::write(dirs.presets_dir().join("notes.txt"), "ignore me").unwrap();
        std::fs::write(dirs.presets_dir().join(".hidden.json"), "{}").unwrap();
        assert_eq!(store.list().unwrap(), vec!["ok"]);
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn old_preset_without_effects_field_still_loads() {
        let (store, dirs) = store("old");
        // v1-era preset shape: buses without the effects array.
        let json = r#"{
            "name": "Old",
            "buses": [{
                "id": 0, "name": "Game", "gain_db": 0.0, "muted": false,
                "sends": {
                    "monitor": { "enabled": true, "gain_db": 0.0 },
                    "stream": { "enabled": true, "gain_db": 0.0 }
                }
            }],
            "master": {
                "monitor_gain_db": 0.0, "stream_gain_db": 0.0,
                "monitor_muted": false, "stream_muted": false
            }
        }"#;
        std::fs::create_dir_all(dirs.presets_dir()).unwrap();
        std::fs::write(dirs.presets_dir().join("Old.json"), json).unwrap();
        let preset = store.load("Old").unwrap();
        assert!(preset.buses[0].effects.is_empty());
        assert_eq!(preset.validate(), Ok(()));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }
}
