//! Daemon configuration: validated data, atomic and symlink-safe persistence.
//!
//! The file lives at `<config-dir>/l3o/config.toml`. Writes go through
//! [`atomic_write`]: temp file in the same directory, `O_EXFOLLOW`-style
//! guards, 0600 permissions, then `rename`. A malformed file on load is an
//! error for the caller, which keeps its last-known-good state in memory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Written into the file; bump when fields change incompatibly.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

pub const MAX_DEVICE_NAME_LEN: usize = 256;
pub const MAX_SHORTCUT_LEN: usize = 64;
pub const MAX_PUSH_RATE_HZ: u32 = 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// Global hotkey combinations. Empty means "no hotkey"; registration happens
/// only for keys the user configured.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shortcuts {
    pub panic: Option<String>,
    pub panic_clear: Option<String>,
    pub hear_stream: Option<String>,
}

/// The daemon's persistent settings. Every field carries a serde default so
/// older files load; `validate` rejects values defaults cannot express.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "one")]
    pub schema_version: u32,
    /// Selected output device name (cpal id), `None` = system default.
    #[serde(default)]
    pub output_device: Option<String>,
    /// Selected input device name, `None` = system default.
    #[serde(default)]
    pub input_device: Option<String>,
    /// Opt-in catch-all loopback on the `System` bus. Off by default: it
    /// re-captures apps already routed into an L3O sink, duplicating them.
    #[serde(default)]
    pub system_capture: bool,
    /// Expose the processed mic as the `L3O Microphone` input device.
    #[serde(default = "truthy")]
    pub mic_output: bool,
    #[serde(default = "default_block_frames")]
    pub block_frames: u32,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default = "default_language")]
    pub language: String,
    /// Server-side cap for meter push subscriptions.
    #[serde(default = "default_push_rate")]
    pub meter_push_rate_hz: u32,
    #[serde(default)]
    pub shortcuts: Shortcuts,
}

fn one() -> u32 {
    1
}
fn truthy() -> bool {
    true
}
fn default_block_frames() -> u32 {
    128
}
fn default_language() -> String {
    "en".to_string()
}
fn default_push_rate() -> u32 {
    30
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            output_device: None,
            input_device: None,
            system_capture: false,
            mic_output: true,
            block_frames: default_block_frames(),
            theme: Theme::default(),
            language: default_language(),
            meter_push_rate_hz: default_push_rate(),
            shortcuts: Shortcuts::default(),
        }
    }
}

impl Config {
    /// Loads and validates the file at `path`. A missing file yields the
    /// defaults. A malformed or invalid file is an error; the caller keeps
    /// its previous state.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(ConfigError::Io(e.to_string())),
        };
        let config: Config =
            toml::from_str(&text).map_err(|e| ConfigError::Syntax(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Serializes and atomically writes the file at `path`.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let text = toml::to_string_pretty(self).map_err(|e| ConfigError::Syntax(e.to_string()))?;
        atomic_write(path, text.as_bytes()).map_err(|e| ConfigError::Io(e.to_string()))
    }

    /// Applies a patch and re-validates the whole result. A rejected patch
    /// leaves `self` untouched.
    pub fn apply_patch(&mut self, patch: ConfigPatch) -> Result<(), ConfigError> {
        let mut next = self.clone();
        if let Some(v) = patch.schema_version {
            next.schema_version = v;
        }
        if let Some(v) = patch.output_device {
            next.output_device = v;
        }
        if let Some(v) = patch.input_device {
            next.input_device = v;
        }
        if let Some(v) = patch.system_capture {
            next.system_capture = v;
        }
        if let Some(v) = patch.mic_output {
            next.mic_output = v;
        }
        if let Some(v) = patch.block_frames {
            next.block_frames = v;
        }
        if let Some(v) = patch.theme {
            next.theme = v;
        }
        if let Some(v) = patch.language {
            next.language = v;
        }
        if let Some(v) = patch.meter_push_rate_hz {
            next.meter_push_rate_hz = v;
        }
        if let Some(v) = patch.shortcuts {
            next.shortcuts = v;
        }
        next.validate()?;
        *self = next;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.schema_version > CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::SchemaTooNew {
                found: self.schema_version,
                supported: CONFIG_SCHEMA_VERSION,
            });
        }
        if ![128, 256].contains(&self.block_frames) {
            return Err(ConfigError::BadBlockFrames(self.block_frames));
        }
        if !matches!(self.language.as_str(), "en" | "es") {
            return Err(ConfigError::BadLanguage(self.language.clone()));
        }
        if self.meter_push_rate_hz == 0 || self.meter_push_rate_hz > MAX_PUSH_RATE_HZ {
            return Err(ConfigError::BadPushRate(self.meter_push_rate_hz));
        }
        for (what, name) in [
            ("output device", &self.output_device),
            ("input device", &self.input_device),
        ] {
            if let Some(name) = name {
                validate_name(what, name, MAX_DEVICE_NAME_LEN)?;
            }
        }
        for (what, combo) in [
            ("panic shortcut", &self.shortcuts.panic),
            ("panic-clear shortcut", &self.shortcuts.panic_clear),
            ("hear-stream shortcut", &self.shortcuts.hear_stream),
        ] {
            if let Some(combo) = combo {
                validate_shortcut(what, combo)?;
            }
        }
        Ok(())
    }
}

/// Partial update. `Option<Option<String>>` distinguishes "leave alone"
/// (absent) from "clear" (JSON `null`) from "set" (string). Only sent over
/// IPC as JSON; the file always holds the resolved [`Config`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigPatch {
    pub schema_version: Option<u32>,
    pub output_device: Option<Option<String>>,
    pub input_device: Option<Option<String>>,
    pub system_capture: Option<bool>,
    pub mic_output: Option<bool>,
    pub block_frames: Option<u32>,
    pub theme: Option<Theme>,
    pub language: Option<String>,
    pub meter_push_rate_hz: Option<u32>,
    pub shortcuts: Option<Shortcuts>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read or write config: {0}")]
    Io(String),

    #[error("config file is not valid TOML: {0}")]
    Syntax(String),

    #[error("config schema version {found} is newer than supported {supported}")]
    SchemaTooNew { found: u32, supported: u32 },

    #[error("block size {0} is not supported (use 128 or 256)")]
    BadBlockFrames(u32),

    #[error("language {0:?} is not supported (use \"en\" or \"es\")")]
    BadLanguage(String),

    #[error("meter push rate {0} is outside 1..={MAX_PUSH_RATE_HZ}")]
    BadPushRate(u32),

    #[error("invalid {0}: {1}")]
    InvalidField(&'static str, String),
}

fn validate_name(what: &'static str, name: &str, max: usize) -> Result<(), ConfigError> {
    if name.is_empty() {
        return Err(ConfigError::InvalidField(what, "empty".into()));
    }
    if name.len() > max {
        return Err(ConfigError::InvalidField(
            what,
            format!("longer than {max}"),
        ));
    }
    if name
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        return Err(ConfigError::InvalidField(
            what,
            "contains control characters or path separators".into(),
        ));
    }
    Ok(())
}

fn validate_shortcut(what: &'static str, combo: &str) -> Result<(), ConfigError> {
    if combo.is_empty() {
        return Err(ConfigError::InvalidField(what, "empty".into()));
    }
    if combo.len() > MAX_SHORTCUT_LEN {
        return Err(ConfigError::InvalidField(what, "too long".into()));
    }
    let ok = combo
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'));
    if !ok {
        return Err(ConfigError::InvalidField(
            what,
            "only letters, digits, +, -, _ allowed".into(),
        ));
    }
    Ok(())
}

/// Where daemon data lives: `<base>/l3o` with `presets/` below it.
#[derive(Debug, Clone)]
pub struct DataDirs {
    pub root: PathBuf,
}

impl DataDirs {
    /// `$XDG_CONFIG_HOME/l3o` or `~/.config/l3o`.
    pub fn from_env() -> Self {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            root: base.join("l3o"),
        }
    }

    /// Isolated directory for tests.
    pub fn temp(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "l3o-dirs-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        Self { root }
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn presets_dir(&self) -> PathBuf {
        self.root.join("presets")
    }
}

/// Atomic same-directory write: create the parent (0700), refuse to replace
/// a symlink, write a unique temp file (0600, `O_NOFOLLOW`, `O_EXCL`), fsync,
/// rename over the target, then verify the result is a regular file.
pub fn atomic_write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;

    refuse_symlink(path)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    refuse_symlink(&tmp)?;
    let _ = std::fs::remove_file(&tmp);

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    use std::io::Write;
    file.write_all(contents)?;
    file.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)?;
    refuse_symlink(path)?;
    Ok(())
}

fn refuse_symlink(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is a symlink; refusing to write", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> DataDirs {
        DataDirs::temp(tag)
    }

    #[test]
    fn defaults_load_when_file_is_missing() {
        let dirs = dir("missing");
        let config = Config::load(&dirs.config_path()).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn save_load_round_trip() {
        let dirs = dir("roundtrip");
        let config = Config {
            output_device: Some("Device A".into()),
            block_frames: 256,
            language: "es".into(),
            shortcuts: crate::config::Shortcuts {
                panic: Some("Ctrl+F12".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        config.save(&dirs.config_path()).unwrap();
        let loaded = Config::load(&dirs.config_path()).unwrap();
        assert_eq!(loaded, config);
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn permissions_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dirs = dir("perms");
        Config::default().save(&dirs.config_path()).unwrap();
        let meta = std::fs::metadata(dirs.config_path()).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = std::fs::metadata(&dirs.root).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn malformed_file_is_an_error_not_a_default() {
        let dirs = dir("malformed");
        std::fs::create_dir_all(&dirs.root).unwrap();
        std::fs::write(dirs.config_path(), "this is not [[[ toml").unwrap();
        assert!(matches!(
            Config::load(&dirs.config_path()),
            Err(ConfigError::Syntax(_))
        ));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn validation_rejects_bad_values() {
        let mut config = Config {
            block_frames: 512,
            ..Default::default()
        };
        assert!(matches!(
            config.validate(),
            Err(ConfigError::BadBlockFrames(512))
        ));
        config.block_frames = 128;

        config.language = "fr".into();
        assert!(matches!(
            config.validate(),
            Err(ConfigError::BadLanguage(_))
        ));
        config.language = "en".into();

        config.meter_push_rate_hz = 0;
        assert!(matches!(
            config.validate(),
            Err(ConfigError::BadPushRate(0))
        ));
        config.meter_push_rate_hz = 61;
        assert!(matches!(
            config.validate(),
            Err(ConfigError::BadPushRate(61))
        ));
        config.meter_push_rate_hz = 30;

        config.output_device = Some("a/b".into());
        assert!(matches!(
            config.validate(),
            Err(ConfigError::InvalidField(_, _))
        ));
        config.output_device = None;

        config.shortcuts.panic = Some("Ctrl; rm -rf".into());
        assert!(matches!(
            config.validate(),
            Err(ConfigError::InvalidField(_, _))
        ));
        config.shortcuts.panic = Some("Ctrl+F12".into());
        assert_eq!(config.validate(), Ok(()));
    }

    #[test]
    fn schema_newer_than_supported_is_rejected() {
        let dirs = dir("schema");
        std::fs::create_dir_all(&dirs.root).unwrap();
        std::fs::write(
            dirs.config_path(),
            "schema_version = 99\nblock_frames = 128\nlanguage = \"en\"\nmeter_push_rate_hz = 30\n",
        )
        .unwrap();
        assert!(matches!(
            Config::load(&dirs.config_path()),
            Err(ConfigError::SchemaTooNew { found: 99, .. })
        ));
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn patch_merges_and_rejects_without_touching_state() {
        let mut config = Config::default();
        config
            .apply_patch(ConfigPatch {
                block_frames: Some(256),
                language: Some("es".into()),
                ..ConfigPatch::default()
            })
            .unwrap();
        assert_eq!(config.block_frames, 256);
        assert_eq!(config.language, "es");

        let before = config.clone();
        let err = config
            .apply_patch(ConfigPatch {
                language: Some("de".into()),
                ..ConfigPatch::default()
            })
            .unwrap_err();
        assert!(matches!(err, ConfigError::BadLanguage(_)));
        assert_eq!(config, before, "rejected patch must not mutate");
    }

    #[test]
    fn patch_can_clear_a_device_with_null() {
        let mut config = Config {
            output_device: Some("X".into()),
            ..Default::default()
        };
        config
            .apply_patch(ConfigPatch {
                output_device: Some(None),
                ..ConfigPatch::default()
            })
            .unwrap();
        assert_eq!(config.output_device, None);
    }

    #[test]
    fn patch_toggles_capture_and_mic_output() {
        let mut config = Config::default();
        assert!(!config.system_capture, "the catch-all is opt-in");
        assert!(config.mic_output);
        config
            .apply_patch(ConfigPatch {
                system_capture: Some(true),
                mic_output: Some(false),
                ..ConfigPatch::default()
            })
            .unwrap();
        assert!(config.system_capture);
        assert!(!config.mic_output);
    }

    #[test]
    fn old_config_without_the_new_flags_keeps_defaults() {
        let config: Config = toml::from_str("schema_version = 1\n").unwrap();
        assert!(!config.system_capture);
        assert!(config.mic_output);
    }

    #[test]
    fn symlink_target_is_refused() {
        let dirs = dir("symlink");
        std::fs::create_dir_all(&dirs.root).unwrap();
        let outside = dirs.root.join("outside.toml");
        std::fs::write(&outside, "x = 1\n").unwrap();
        std::os::unix::fs::symlink(&outside, dirs.config_path()).unwrap();
        let err = atomic_write(&dirs.config_path(), b"schema_version = 1\n").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        // The target outside the config dir must be untouched.
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "x = 1\n");
        let _ = std::fs::remove_dir_all(&dirs.root);
    }

    #[test]
    fn interrupted_temp_file_does_not_shadow_load() {
        let dirs = dir("tmp");
        let path = dirs.config_path();
        Config::default().save(&path).unwrap();
        // A leftover temp file from a crashed write must be ignored by load.
        std::fs::write(dirs.root.join(".config.toml.999.tmp"), "garbage").unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let _ = std::fs::remove_dir_all(&dirs.root);
    }
}
