use std::path::PathBuf;

pub const DEFAULT_RAIN_NAME: &str = "RAIN.sock"; // special ipc for our PROJECT RAIN
pub const DEFAULT_ADAPTER_NAME: &str = "voicyAdapter.sock"; // socket for adapter specific communication
pub const DEFAULT_SOCKET_NAME: &str = "voicy.sock";
pub const DEFAULT_TARGETS_FILENAME: &str = "targets.json";
pub const DEFAULT_CONFIG_FILENAME: &str = "config.toml";
pub const DEFAULT_RULES_FILENAME: &str = "rules.toml";
pub const DEFAULT_VOICES_FILENAME: &str = "voices.json";
pub const DEFAULT_ADAPTERS_FILENAME: &str = "adapters.toml";
pub const DEFAULT_STT_STATE_FILENAME: &str = "stt_state.json";

// points to the tmp dir where we will place the additional runtime files like sock and targets.json
pub fn get_runtime_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.trim().is_empty() {
            return PathBuf::from(runtime_dir);
        }
    }
    PathBuf::from("/tmp")
}

pub fn get_rain_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_RAIN_NAME)
}

pub fn get_adapter_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_ADAPTER_NAME)
}

pub fn get_socket_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_SOCKET_NAME)
}

pub fn get_runtime_target_file_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_TARGETS_FILENAME)
}

pub fn get_target_file_path() -> PathBuf {
    get_runtime_target_file_path()
}

pub fn get_config_dir() -> PathBuf {
    if let Ok(config_home) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(config_home).join("voicy")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("voicy")
    } else {
        PathBuf::from("/etc/voicy")
    }
}

pub fn get_config_path() -> PathBuf {
    get_config_dir().join(DEFAULT_CONFIG_FILENAME)
}

pub fn get_rules_path() -> PathBuf {
    get_config_dir().join(DEFAULT_RULES_FILENAME)
}

pub fn get_adapters_config_path() -> PathBuf {
    get_config_dir().join(DEFAULT_ADAPTERS_FILENAME)
}

pub fn get_stt_state_path() -> PathBuf {
    get_config_dir().join(DEFAULT_STT_STATE_FILENAME)
}

pub fn get_data_assets_dir() -> Option<PathBuf> {
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        if !data_home.is_empty() {
            return Some(PathBuf::from(data_home).join("voicy").join("assets"));
        }
    }
    std::env::var("HOME").ok().map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("share")
            .join("voicy")
            .join("assets")
    })
}

pub fn get_voices_json_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = get_data_assets_dir() {
        paths.push(dir.join(DEFAULT_VOICES_FILENAME));
    }
    paths.push(PathBuf::from("assets").join(DEFAULT_VOICES_FILENAME));
    paths
}

pub fn get_ui_sound_path(filename: &str) -> PathBuf {
    if let Some(dir) = get_data_assets_dir() {
        let p = dir.join("ui").join(filename);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("assets").join("ui").join(filename)
}
