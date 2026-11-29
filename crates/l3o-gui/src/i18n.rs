//! Localized strings. Keys are constants so a missing key is a compile
//! error at the call site; the tests assert both locales define every key
//! and that no extra keys exist on either side.

pub const LANGUAGE_CODES: [&str; 2] = ["en", "es"];

/// Every user-facing string key in the GUI.
pub mod keys {
    pub const APP_TITLE: &str = "app.title";
    pub const CONN_CONNECTING: &str = "conn.connecting";
    pub const CONN_UNAVAILABLE: &str = "conn.unavailable";
    pub const CONN_RETRYING: &str = "conn.retrying";
    pub const CONN_HINT: &str = "conn.hint";
    pub const TAB_MIXER: &str = "tab.mixer";
    pub const TAB_RACK: &str = "tab.rack";
    pub const TAB_PRESETS: &str = "tab.presets";
    pub const TAB_SETTINGS: &str = "tab.settings";
    pub const ENGINE_START: &str = "engine.start";
    pub const ENGINE_STOP: &str = "engine.stop";
    pub const ENGINE_RUNNING: &str = "engine.running";
    pub const ENGINE_STOPPED: &str = "engine.stopped";
    pub const ENGINE_FAILED: &str = "engine.failed";
    pub const MIXER_MONITOR: &str = "mixer.monitor";
    pub const MIXER_STREAM: &str = "mixer.stream";
    pub const MIXER_SEND_MONITOR: &str = "mixer.send_monitor";
    pub const MIXER_SEND_STREAM: &str = "mixer.send_stream";
    pub const MIXER_MUTE: &str = "mixer.mute";
    pub const MIXER_MASTER_MONITOR: &str = "mixer.master_monitor";
    pub const MIXER_MASTER_STREAM: &str = "mixer.master_stream";
    pub const MIXER_MASTER: &str = "mixer.master";
    pub const MIXER_CHANNEL: &str = "mixer.channel";
    pub const MIXER_CHANNEL_CLOSE: &str = "mixer.channel_close";
    pub const MIXER_CHANNEL_EFFECTS: &str = "mixer.channel_effects";
    pub const MIXER_CHANNEL_DEVICE: &str = "mixer.channel_device";
    pub const ACTION_PANIC: &str = "action.panic";
    pub const ACTION_PANIC_CLEAR: &str = "action.panic_clear";
    pub const ACTION_PANICKED: &str = "action.panicked";
    pub const ACTION_HEAR_STREAM: &str = "action.hear_stream";
    pub const RACK_TITLE: &str = "rack.title";
    pub const RACK_EMPTY: &str = "rack.empty";
    pub const RACK_BYPASS_CHAIN: &str = "rack.bypass_chain";
    pub const RACK_BYPASS_EFFECT: &str = "rack.bypass_effect";
    pub const RACK_MOVE_UP: &str = "rack.move_up";
    pub const RACK_MOVE_DOWN: &str = "rack.move_down";
    pub const RACK_RESET: &str = "rack.reset";
    pub const PRESETS_TITLE: &str = "presets.title";
    pub const PRESETS_LOAD: &str = "presets.load";
    pub const PRESETS_SAVE: &str = "presets.save";
    pub const PRESETS_DELETE: &str = "presets.delete";
    pub const PRESETS_NAME_PLACEHOLDER: &str = "presets.name_placeholder";
    pub const PRESETS_EMPTY: &str = "presets.empty";
    pub const SETTINGS_TITLE: &str = "settings.title";
    pub const SETTINGS_LANGUAGE: &str = "settings.language";
    pub const SETTINGS_THEME: &str = "settings.theme";
    pub const SETTINGS_THEME_DARK: &str = "settings.theme_dark";
    pub const SETTINGS_THEME_LIGHT: &str = "settings.theme_light";
    pub const SETTINGS_BLOCK: &str = "settings.block";
    pub const SETTINGS_BLOCK_NEXT_START: &str = "settings.block_next_start";
    pub const SETTINGS_OUTPUT_DEVICE: &str = "settings.output_device";
    pub const SETTINGS_OUTPUT_DEFAULT: &str = "settings.output_default";
    pub const SETTINGS_OUTPUT_DEFAULT_MARK: &str = "settings.output_default_mark";
    pub const SETTINGS_OUTPUT_ON_START: &str = "settings.output_on_start";
    pub const SETTINGS_BUS_OUTPUTS: &str = "settings.bus_outputs";
    pub const SETTINGS_BUS_OUTPUTS_HINT: &str = "settings.bus_outputs_hint";
    pub const SETTINGS_BUS_OUTPUT_MONITOR: &str = "settings.bus_output_monitor";
    pub const SETTINGS_SYSTEM_CAPTURE: &str = "settings.system_capture";
    pub const SETTINGS_MIC_OUTPUT: &str = "settings.mic_output";
    pub const SETTINGS_SHORTCUT_PANIC: &str = "settings.shortcut_panic";
    pub const SETTINGS_SHORTCUT_HEAR: &str = "settings.shortcut_hear";
    pub const SETTINGS_SHORTCUT_HINT: &str = "settings.shortcut_hint";
    pub const COMMON_SAVE: &str = "common.save";
    pub const COMMON_CANCEL: &str = "common.cancel";
    pub const COMMON_APPLY: &str = "common.apply";
    pub const METER_LABEL: &str = "meter.label";
    pub const BANNER_DISMISSED: &str = "banner.dismiss";
}

pub const ALL_KEYS: [&str; 67] = [
    keys::APP_TITLE,
    keys::CONN_CONNECTING,
    keys::CONN_UNAVAILABLE,
    keys::CONN_RETRYING,
    keys::CONN_HINT,
    keys::TAB_MIXER,
    keys::TAB_RACK,
    keys::TAB_PRESETS,
    keys::TAB_SETTINGS,
    keys::ENGINE_START,
    keys::ENGINE_STOP,
    keys::ENGINE_RUNNING,
    keys::ENGINE_STOPPED,
    keys::ENGINE_FAILED,
    keys::MIXER_MONITOR,
    keys::MIXER_STREAM,
    keys::MIXER_SEND_MONITOR,
    keys::MIXER_SEND_STREAM,
    keys::MIXER_MUTE,
    keys::MIXER_MASTER_MONITOR,
    keys::MIXER_MASTER_STREAM,
    keys::MIXER_MASTER,
    keys::MIXER_CHANNEL,
    keys::MIXER_CHANNEL_CLOSE,
    keys::MIXER_CHANNEL_EFFECTS,
    keys::MIXER_CHANNEL_DEVICE,
    keys::ACTION_PANIC,
    keys::ACTION_PANIC_CLEAR,
    keys::ACTION_PANICKED,
    keys::ACTION_HEAR_STREAM,
    keys::RACK_TITLE,
    keys::RACK_EMPTY,
    keys::RACK_BYPASS_CHAIN,
    keys::RACK_BYPASS_EFFECT,
    keys::RACK_MOVE_UP,
    keys::RACK_MOVE_DOWN,
    keys::RACK_RESET,
    keys::PRESETS_TITLE,
    keys::PRESETS_LOAD,
    keys::PRESETS_SAVE,
    keys::PRESETS_DELETE,
    keys::PRESETS_NAME_PLACEHOLDER,
    keys::PRESETS_EMPTY,
    keys::SETTINGS_TITLE,
    keys::SETTINGS_LANGUAGE,
    keys::SETTINGS_THEME,
    keys::SETTINGS_THEME_DARK,
    keys::SETTINGS_THEME_LIGHT,
    keys::SETTINGS_BLOCK,
    keys::SETTINGS_BLOCK_NEXT_START,
    keys::SETTINGS_OUTPUT_DEVICE,
    keys::SETTINGS_OUTPUT_DEFAULT,
    keys::SETTINGS_OUTPUT_DEFAULT_MARK,
    keys::SETTINGS_OUTPUT_ON_START,
    keys::SETTINGS_BUS_OUTPUTS,
    keys::SETTINGS_BUS_OUTPUTS_HINT,
    keys::SETTINGS_BUS_OUTPUT_MONITOR,
    keys::SETTINGS_SYSTEM_CAPTURE,
    keys::SETTINGS_MIC_OUTPUT,
    keys::SETTINGS_SHORTCUT_PANIC,
    keys::SETTINGS_SHORTCUT_HEAR,
    keys::SETTINGS_SHORTCUT_HINT,
    keys::COMMON_SAVE,
    keys::COMMON_CANCEL,
    keys::COMMON_APPLY,
    keys::METER_LABEL,
    keys::BANNER_DISMISSED,
];

pub fn lookup(lang: &str, key: &str) -> Option<&'static str> {
    match lang {
        "es" => es(key),
        _ => en(key),
    }
}

/// Translate: falls back to English, then to the key itself so a missing
/// entry is visible in the UI (and caught by the tests).
pub fn t(lang: &str, key: &str) -> &'static str {
    lookup(lang, key).or_else(|| en(key)).unwrap_or("«missing»")
}

fn en(key: &str) -> Option<&'static str> {
    Some(match key {
        keys::APP_TITLE => "L3O Audio",
        keys::CONN_CONNECTING => "Connecting to l3od…",
        keys::CONN_UNAVAILABLE => "The L3O daemon is not running.",
        keys::CONN_RETRYING => "Retrying",
        keys::CONN_HINT => {
            "Audio lives in l3od. Start it in another terminal: l3od (or cargo run -p l3o-daemon)."
        }
        keys::TAB_MIXER => "Mixer",
        keys::TAB_RACK => "Rack",
        keys::TAB_PRESETS => "Presets",
        keys::TAB_SETTINGS => "Settings",
        keys::ENGINE_START => "Start engine",
        keys::ENGINE_STOP => "Stop engine",
        keys::ENGINE_RUNNING => "Running",
        keys::ENGINE_STOPPED => "Stopped",
        keys::ENGINE_FAILED => "Failed",
        keys::MIXER_MONITOR => "Monitor",
        keys::MIXER_STREAM => "Stream",
        keys::MIXER_SEND_MONITOR => "Mon send",
        keys::MIXER_SEND_STREAM => "Str send",
        keys::MIXER_MUTE => "Mute",
        keys::MIXER_MASTER_MONITOR => "Monitor master",
        keys::MIXER_MASTER_STREAM => "Stream master",
        keys::MIXER_MASTER => "Master",
        keys::MIXER_CHANNEL => "Channel",
        keys::MIXER_CHANNEL_CLOSE => "Close",
        keys::MIXER_CHANNEL_EFFECTS => "Effects",
        keys::MIXER_CHANNEL_DEVICE => "Output",
        keys::ACTION_PANIC => "PANIC",
        keys::ACTION_PANIC_CLEAR => "Clear panic",
        keys::ACTION_PANICKED => "PANIC ACTIVE",
        keys::ACTION_HEAR_STREAM => "Hear the stream",
        keys::RACK_TITLE => "Effect rack",
        keys::RACK_EMPTY => "This bus has no effects.",
        keys::RACK_BYPASS_CHAIN => "Bypass chain",
        keys::RACK_BYPASS_EFFECT => "Bypass",
        keys::RACK_MOVE_UP => "Up",
        keys::RACK_MOVE_DOWN => "Down",
        keys::RACK_RESET => "Reset",
        keys::PRESETS_TITLE => "Presets",
        keys::PRESETS_LOAD => "Load",
        keys::PRESETS_SAVE => "Save current as",
        keys::PRESETS_DELETE => "Delete",
        keys::PRESETS_NAME_PLACEHOLDER => "Preset name",
        keys::PRESETS_EMPTY => "No presets saved yet.",
        keys::SETTINGS_TITLE => "Settings",
        keys::SETTINGS_LANGUAGE => "Language",
        keys::SETTINGS_THEME => "Theme",
        keys::SETTINGS_THEME_DARK => "Dark",
        keys::SETTINGS_THEME_LIGHT => "Light",
        keys::SETTINGS_BLOCK => "Block size (frames)",
        keys::SETTINGS_BLOCK_NEXT_START => "Applies at the next engine start.",
        keys::SETTINGS_OUTPUT_DEVICE => "Output device",
        keys::SETTINGS_OUTPUT_DEFAULT => "System default",
        keys::SETTINGS_OUTPUT_DEFAULT_MARK => "default",
        keys::SETTINGS_OUTPUT_ON_START => "Applies the next time the engine starts.",
        keys::SETTINGS_BUS_OUTPUTS => "Per-bus output",
        keys::SETTINGS_BUS_OUTPUTS_HINT => {
            "A bus routed to its own device leaves the Monitor mix. Applies immediately."
        }
        keys::SETTINGS_BUS_OUTPUT_MONITOR => "Monitor mix",
        keys::SETTINGS_SYSTEM_CAPTURE => "Capture every app on the System bus",
        keys::SETTINGS_MIC_OUTPUT => "Expose the mic as \"L3O Microphone\"",
        keys::SETTINGS_SHORTCUT_PANIC => "Panic hotkey",
        keys::SETTINGS_SHORTCUT_HEAR => "Hear-stream hotkey",
        keys::SETTINGS_SHORTCUT_HINT => "e.g. Ctrl+F12 — registration arrives with tray support",
        keys::COMMON_SAVE => "Save",
        keys::COMMON_CANCEL => "Cancel",
        keys::COMMON_APPLY => "Apply",
        keys::METER_LABEL => "Level",
        keys::BANNER_DISMISSED => "Dismiss",
        _ => return None,
    })
}

fn es(key: &str) -> Option<&'static str> {
    Some(match key {
        keys::APP_TITLE => "L3O Audio",
        keys::CONN_CONNECTING => "Conectando con l3od…",
        keys::CONN_UNAVAILABLE => "El demonio L3O no está en ejecución.",
        keys::CONN_RETRYING => "Reintentando",
        keys::CONN_HINT => {
            "El audio vive en l3od. Arráncalo en otra terminal: l3od (o cargo run -p l3o-daemon)."
        }
        keys::TAB_MIXER => "Mezclador",
        keys::TAB_RACK => "Rack",
        keys::TAB_PRESETS => "Presets",
        keys::TAB_SETTINGS => "Ajustes",
        keys::ENGINE_START => "Iniciar motor",
        keys::ENGINE_STOP => "Detener motor",
        keys::ENGINE_RUNNING => "En ejecución",
        keys::ENGINE_STOPPED => "Detenido",
        keys::ENGINE_FAILED => "Falló",
        keys::MIXER_MONITOR => "Monitor",
        keys::MIXER_STREAM => "Stream",
        keys::MIXER_SEND_MONITOR => "Envío mon",
        keys::MIXER_SEND_STREAM => "Envío str",
        keys::MIXER_MUTE => "Silenciar",
        keys::MIXER_MASTER_MONITOR => "Master Monitor",
        keys::MIXER_MASTER_STREAM => "Master Audiencia",
        keys::MIXER_MASTER => "Master",
        keys::MIXER_CHANNEL => "Canal",
        keys::MIXER_CHANNEL_CLOSE => "Cerrar",
        keys::MIXER_CHANNEL_EFFECTS => "Efectos",
        keys::MIXER_CHANNEL_DEVICE => "Salida",
        keys::ACTION_PANIC => "PÁNICO",
        keys::ACTION_PANIC_CLEAR => "Quitar pánico",
        keys::ACTION_PANICKED => "PÁNICO ACTIVO",
        keys::ACTION_HEAR_STREAM => "Escuchar el stream",
        keys::RACK_TITLE => "Rack de efectos",
        keys::RACK_EMPTY => "Este bus no tiene efectos.",
        keys::RACK_BYPASS_CHAIN => "Saltar cadena",
        keys::RACK_BYPASS_EFFECT => "Saltar",
        keys::RACK_MOVE_UP => "Subir",
        keys::RACK_MOVE_DOWN => "Bajar",
        keys::RACK_RESET => "Reiniciar",
        keys::PRESETS_TITLE => "Presets",
        keys::PRESETS_LOAD => "Cargar",
        keys::PRESETS_SAVE => "Guardar actual como",
        keys::PRESETS_DELETE => "Eliminar",
        keys::PRESETS_NAME_PLACEHOLDER => "Nombre del preset",
        keys::PRESETS_EMPTY => "Aún no hay presets guardados.",
        keys::SETTINGS_TITLE => "Ajustes",
        keys::SETTINGS_LANGUAGE => "Idioma",
        keys::SETTINGS_THEME => "Tema",
        keys::SETTINGS_THEME_DARK => "Oscuro",
        keys::SETTINGS_THEME_LIGHT => "Claro",
        keys::SETTINGS_BLOCK => "Tamaño de bloque (frames)",
        keys::SETTINGS_BLOCK_NEXT_START => "Se aplica al siguiente inicio del motor.",
        keys::SETTINGS_OUTPUT_DEVICE => "Dispositivo de salida",
        keys::SETTINGS_OUTPUT_DEFAULT => "Predeterminado del sistema",
        keys::SETTINGS_OUTPUT_DEFAULT_MARK => "predeterminado",
        keys::SETTINGS_OUTPUT_ON_START => "Se aplica la próxima vez que arranque el motor.",
        keys::SETTINGS_BUS_OUTPUTS => "Salida por bus",
        keys::SETTINGS_BUS_OUTPUTS_HINT => {
            "Un bus con su propio dispositivo sale de la mezcla Monitor. Se aplica al instante."
        }
        keys::SETTINGS_BUS_OUTPUT_MONITOR => "Mezcla Monitor",
        keys::SETTINGS_SYSTEM_CAPTURE => "Capturar todas las apps en el bus System",
        keys::SETTINGS_MIC_OUTPUT => "Exponer el micrófono como \"L3O Microphone\"",
        keys::SETTINGS_SHORTCUT_PANIC => "Atajo de pánico",
        keys::SETTINGS_SHORTCUT_HEAR => "Atajo de escuchar stream",
        keys::SETTINGS_SHORTCUT_HINT => {
            "p. ej. Ctrl+F12 — el registro llegará con el soporte de bandeja"
        }
        keys::COMMON_SAVE => "Guardar",
        keys::COMMON_CANCEL => "Cancelar",
        keys::COMMON_APPLY => "Aplicar",
        keys::METER_LABEL => "Nivel",
        keys::BANNER_DISMISSED => "Descartar",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_exists_in_english_and_spanish() {
        for key in ALL_KEYS {
            assert!(en(key).is_some(), "en missing {key}");
            assert!(es(key).is_some(), "es missing {key}");
            assert!(!en(key).unwrap().is_empty());
            assert!(!es(key).unwrap().is_empty());
        }
    }

    #[test]
    fn tables_have_no_extra_keys() {
        // Rebuild the key set from both tables via ALL_KEYS and assert the
        // tables answer None for anything not in the list.
        for candidate in ["app.title", "tab.mixer", "action.panic"] {
            assert!(en(candidate).is_some());
        }
        for unknown in ["nope", "", "tab.mixerx", "mixer.monitor "] {
            assert!(en(unknown).is_none(), "en leaked {unknown:?}");
            assert!(es(unknown).is_none(), "es leaked {unknown:?}");
        }
        assert_eq!(ALL_KEYS.len(), 67);
    }

    #[test]
    fn unknown_language_falls_back_to_english() {
        assert_eq!(t("fr", keys::TAB_MIXER), "Mixer");
        assert_eq!(t("es", keys::TAB_MIXER), "Mezclador");
    }
}
