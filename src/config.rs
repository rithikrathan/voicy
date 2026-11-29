#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_SOCKET_NAME: &str = "voicy.sock";
pub const DEFAULT_TARGET_FILENAME: &str = "voicy_target.json";
pub const DEFAULT_CONFIG_FILENAME: &str = "config.toml";

// Host & default filesystem locations
pub const HOST_SHERPA_MODELS_DIR: &str = "/mnt/sda4/models/sherpa-onnx";
pub const HOST_PHONON_MODEL_DIR: &str = "/mnt/sda4/models/phonon-31m-en";
pub const HOST_DEV_LOG_FILE: &str = "/mnt/sda4/projects/tin/data/test_input.txt";
pub const HOST_DATASET_AUDIO_DIR: &str = "/mnt/sda3/dataset/voice";
pub const HOST_DATASET_TEXT_FILE: &str = "/mnt/sda3/dataset/text/transcriptions.txt";
pub const SILERO_VAD_FILENAME: &str = "silero_vad.onnx";

pub fn get_default_model_dir(model_name: &str) -> PathBuf {
    // 1. If /mnt/sda4/models/sherpa-onnx/<name> exists, prefer it
    let host_path = PathBuf::from(HOST_SHERPA_MODELS_DIR).join(model_name);
    if host_path.exists() {
        return host_path;
    }

    // 2. Standard XDG data directory (~/.local/share/voicy/models/<name>)
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(data_home)
            .join("voicy/models")
            .join(model_name)
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home)
            .join(".local/share/voicy/models")
            .join(model_name)
    } else {
        PathBuf::from("models").join(model_name)
    }
}

pub fn get_default_log_file() -> Option<PathBuf> {
    let dev_log = PathBuf::from(HOST_DEV_LOG_FILE);
    if dev_log.parent().map(|p| p.exists()).unwrap_or(false) {
        Some(dev_log)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    #[serde(default = "default_stt_engine")]
    pub engine: String,
    pub path: PathBuf,
    pub encoder: Option<String>,
    pub decoder: Option<String>,
    pub tokens: Option<String>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_num_threads")]
    pub num_threads: usize,
}

fn default_stt_engine() -> String {
    "whisper".to_string()
}

fn default_language() -> String {
    "en".to_string()
}

fn default_num_threads() -> usize {
    4
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioSettings {
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_silence_threshold")]
    pub silence_threshold: f32,
    #[serde(default = "default_frame_ms")]
    pub frame_ms: usize,
    #[serde(default = "default_pad_ms")]
    pub pad_ms: usize,
    #[serde(default = "default_bool_false")]
    pub compress_internal: bool,
    #[serde(default = "default_max_pause_ms")]
    pub max_pause_ms: usize,
    #[serde(default = "default_bool_true")]
    pub enable_high_pass: bool,
    #[serde(default = "default_high_pass_cutoff")]
    pub high_pass_cutoff: f32,
    #[serde(default = "default_bool_true")]
    pub enable_peak_norm: bool,
    #[serde(default = "default_peak_target")]
    pub peak_target: f32,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default = "default_vad_model_path")]
    pub vad_model: PathBuf,
    #[serde(default = "default_vad_min_silence_duration")]
    pub vad_min_silence_duration: f32,
    #[serde(default = "default_vad_min_speech_duration")]
    pub vad_min_speech_duration: f32,
    #[serde(default = "default_vad_threshold")]
    pub vad_threshold: f32,
}

pub fn get_default_vad_model_path() -> PathBuf {
    let host_path = PathBuf::from(HOST_SHERPA_MODELS_DIR).join(SILERO_VAD_FILENAME);
    if host_path.exists() {
        return host_path;
    }
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(data_home).join("voicy/models").join(SILERO_VAD_FILENAME)
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local/share/voicy/models").join(SILERO_VAD_FILENAME)
    } else {
        PathBuf::from("models").join(SILERO_VAD_FILENAME)
    }
}

fn default_vad_model_path() -> PathBuf {
    get_default_vad_model_path()
}

fn default_vad_min_silence_duration() -> f32 {
    0.70
}

fn default_vad_min_speech_duration() -> f32 {
    0.40
}

fn default_vad_threshold() -> f32 {
    0.45
}

fn default_sample_rate() -> u32 {
    16000
}

fn default_silence_threshold() -> f32 {
    0.015
}

fn default_frame_ms() -> usize {
    30
}

fn default_pad_ms() -> usize {
    100
}

fn default_max_pause_ms() -> usize {
    340
}

fn default_bool_false() -> bool {
    false
}

fn default_bool_true() -> bool {
    true
}

fn default_high_pass_cutoff() -> f32 {
    80.0
}

fn default_peak_target() -> f32 {
    0.90
}

fn default_timeout_seconds() -> u64 {
    30
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            sample_rate: default_sample_rate(),
            silence_threshold: default_silence_threshold(),
            frame_ms: default_frame_ms(),
            pad_ms: default_pad_ms(),
            compress_internal: default_bool_false(),
            max_pause_ms: default_max_pause_ms(),
            enable_high_pass: default_bool_true(),
            high_pass_cutoff: default_high_pass_cutoff(),
            enable_peak_norm: default_bool_true(),
            peak_target: default_peak_target(),
            timeout_seconds: default_timeout_seconds(),
            vad_model: default_vad_model_path(),
            vad_min_silence_duration: default_vad_min_silence_duration(),
            vad_min_speech_duration: default_vad_min_speech_duration(),
            vad_threshold: default_vad_threshold(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetSettings {
    #[serde(default = "default_bool_true")]
    pub audio_enabled: bool,
    #[serde(default = "default_dataset_audio_dir")]
    pub audio_dir: PathBuf,
    #[serde(default = "default_bool_true")]
    pub embed_transcript: bool,
    #[serde(default = "default_bool_true")]
    pub text_enabled: bool,
    pub text_log_file: Option<PathBuf>,
}

pub fn default_dataset_audio_dir() -> PathBuf {
    let sda3_path = PathBuf::from(HOST_DATASET_AUDIO_DIR);
    if sda3_path.parent().map(|p| p.exists()).unwrap_or(false) {
        return sda3_path;
    }
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(data_home).join("voicy/dataset/audio")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local/share/voicy/dataset/audio")
    } else {
        PathBuf::from("dataset/audio")
    }
}

pub fn default_dataset_text_log_file() -> Option<PathBuf> {
    let sda3_text = PathBuf::from(HOST_DATASET_TEXT_FILE);
    if sda3_text.parent().map(|p| p.exists()).unwrap_or(false) {
        return Some(sda3_text);
    }
    get_default_log_file()
}

impl Default for DatasetSettings {
    fn default() -> Self {
        Self {
            audio_enabled: default_bool_true(),
            audio_dir: default_dataset_audio_dir(),
            embed_transcript: default_bool_true(),
            text_enabled: default_bool_true(),
            text_log_file: default_dataset_text_log_file(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputSettings {
    #[serde(default = "default_typing_delay_ms")]
    pub typing_delay_ms: u64,
    #[serde(default = "default_bool_true")]
    pub copy_to_clipboard: bool,
    #[serde(default = "default_bool_true")]
    pub type_to_active_window: bool,
    #[serde(default = "default_bool_true")]
    pub append_to_file: bool,
    /// Path to append transcriptions for dataset collection. Set to "" or None to disable.
    pub log_file: Option<PathBuf>,
}

fn default_typing_delay_ms() -> u64 {
    10
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            typing_delay_ms: default_typing_delay_ms(),
            copy_to_clipboard: default_bool_true(),
            type_to_active_window: default_bool_true(),
            append_to_file: default_bool_true(),
            log_file: get_default_log_file(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoundSettings {
    #[serde(default = "default_bool_true")]
    pub play_cues: bool,
    #[serde(default = "default_bool_true")]
    pub mute_external_audio: bool,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            play_cues: default_bool_true(),
            mute_external_audio: default_bool_true(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsSettings {
    #[serde(default = "default_tts_engine")]
    pub engine: String,
    #[serde(default = "default_tts_enabled")]
    pub enabled: bool,
    #[serde(default = "default_tts_model_dir")]
    pub model_dir: PathBuf,
    #[serde(default = "default_tts_voice")]
    pub default_voice: String,
}

fn default_tts_engine() -> String {
    "phonon".to_string()
}

fn default_tts_enabled() -> bool {
    true
}

pub fn get_default_tts_model_dir() -> PathBuf {
    let host_path = PathBuf::from(HOST_PHONON_MODEL_DIR);
    if host_path.exists() {
        return host_path;
    }
    if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(data_home).join("voicy/models/phonon-31m-en")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local/share/voicy/models/phonon-31m-en")
    } else {
        PathBuf::from("models/phonon-31m-en")
    }
}

fn default_tts_model_dir() -> PathBuf {
    get_default_tts_model_dir()
}

fn default_tts_voice() -> String {
    "Alfie".to_string()
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            engine: default_tts_engine(),
            enabled: default_tts_enabled(),
            model_dir: default_tts_model_dir(),
            default_voice: default_tts_voice(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoicyConfig {
    #[serde(default = "default_active_model")]
    pub active_model: String,
    #[serde(default)]
    pub models: HashMap<String, ModelProfile>,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub output: OutputSettings,
    #[serde(default)]
    pub dataset: DatasetSettings,
    #[serde(default)]
    pub sound: SoundSettings,
    #[serde(default)]
    pub tts: TtsSettings,
}

fn default_active_model() -> String {
    "distil-small.en".to_string()
}

impl Default for VoicyConfig {
    fn default() -> Self {
        let mut models = HashMap::new();
        models.insert(
            "distil-small.en".to_string(),
            ModelProfile {
                engine: default_stt_engine(),
                path: get_default_model_dir("sherpa-onnx-whisper-distil-small.en"),
                encoder: None,
                decoder: None,
                tokens: None,
                language: "en".to_string(),
                num_threads: 4,
            },
        );
        models.insert(
            "small.en".to_string(),
            ModelProfile {
                engine: default_stt_engine(),
                path: get_default_model_dir("sherpa-onnx-whisper-small.en"),
                encoder: Some("small.en-encoder.int8.onnx".to_string()),
                decoder: Some("small.en-decoder.int8.onnx".to_string()),
                tokens: Some("small.en-tokens.txt".to_string()),
                language: "en".to_string(),
                num_threads: 4,
            },
        );

        Self {
            active_model: default_active_model(),
            models,
            audio: AudioSettings::default(),
            output: OutputSettings::default(),
            dataset: DatasetSettings::default(),
            sound: SoundSettings::default(),
            tts: TtsSettings::default(),
        }
    }
}

impl VoicyConfig {
    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_path = get_config_path();
        if let Some(parent) = config_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let toml_str = toml::to_string_pretty(self)?;
        fs::write(&config_path, toml_str)?;
        Ok(())
    }
    pub fn load() -> Self {
        let config_path = get_config_path();
        if config_path.exists() {
            match fs::read_to_string(&config_path) {
                Ok(content) => match toml::from_str::<VoicyConfig>(&content) {
                    Ok(cfg) => {
                        println!(
                            "[voicy] Loaded configuration from {}",
                            config_path.display()
                        );
                        return cfg;
                    }
                    Err(e) => {
                        eprintln!(
                            "[voicy] Warning: Failed to parse {}, using defaults: {}",
                            config_path.display(),
                            e
                        );
                    }
                },
                Err(e) => {
                    eprintln!(
                        "[voicy] Warning: Could not read {}, using defaults: {}",
                        config_path.display(),
                        e
                    );
                }
            }
        } else {
            let default_cfg = VoicyConfig::default();
            if let Some(parent) = config_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(toml_str) = toml::to_string_pretty(&default_cfg) {
                let _ = fs::write(&config_path, toml_str);
                println!(
                    "[voicy] Created default configuration at {}",
                    config_path.display()
                );
            }
            return default_cfg;
        }

        VoicyConfig::default()
    }

    pub fn get_active_model_profile(&self) -> (String, ModelProfile) {
        if let Some(profile) = self.models.get(&self.active_model) {
            if profile.path.exists() {
                return (self.active_model.clone(), profile.clone());
            }
            eprintln!(
                "[voicy] Active model '{}' path '{}' does not exist yet.",
                self.active_model,
                profile.path.display()
            );
        }

        if let Some(profile) = self.models.get("small.en") {
            if profile.path.exists() {
                eprintln!(
                    "[voicy] Falling back to 'small.en' at {}",
                    profile.path.display()
                );
                return ("small.en".to_string(), profile.clone());
            }
        }

        for (name, profile) in &self.models {
            if profile.path.exists() {
                eprintln!(
                    "[voicy] Falling back to model '{}' at {}",
                    name,
                    profile.path.display()
                );
                return (name.clone(), profile.clone());
            }
        }

        let fallback = self
            .models
            .get(&self.active_model)
            .cloned()
            .unwrap_or_else(|| ModelProfile {
                engine: default_stt_engine(),
                path: get_default_model_dir("sherpa-onnx-whisper-distil-small.en"),
                encoder: None,
                decoder: None,
                tokens: None,
                language: "en".to_string(),
                num_threads: 4,
            });

        (self.active_model.clone(), fallback)
    }
}

pub fn get_socket_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime_dir).join(DEFAULT_SOCKET_NAME)
    } else {
        PathBuf::from("/tmp").join(DEFAULT_SOCKET_NAME)
    }
}

pub fn get_runtime_target_file_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime_dir).join(DEFAULT_TARGET_FILENAME)
    } else {
        PathBuf::from("/tmp").join(DEFAULT_TARGET_FILENAME)
    }
}

pub fn get_target_file_path() -> PathBuf {
    get_runtime_target_file_path()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetState {
    pub target: Option<String>,
    #[serde(default)]
    pub slots: HashMap<u8, String>,
}

impl TargetState {
    pub fn load() -> Self {
        let runtime_path = get_runtime_target_file_path();
        if runtime_path.exists() {
            if let Ok(content) = fs::read_to_string(&runtime_path) {
                if let Ok(state) = serde_json::from_str::<TargetState>(&content) {
                    return state;
                }
            }
        }
        TargetState::default()
    }

    pub fn save(&self) {
        if let Ok(json_str) = serde_json::to_string_pretty(self) {
            let runtime_path = get_runtime_target_file_path();
            if let Some(parent) = runtime_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&runtime_path, &json_str);
        }
    }

    pub fn set_primary(&mut self, target: Option<&str>) {
        self.target = target.map(|s| s.to_string());
        self.save();
    }

    pub fn set_slot(&mut self, slot: u8, target: Option<&str>) {
        match target {
            Some(t) if !t.is_empty() && t != "none" => {
                self.slots.insert(slot, t.to_string());
                if slot == 0 {
                    self.slots.insert(10, t.to_string());
                } else if slot == 10 {
                    self.slots.insert(0, t.to_string());
                }
            }
            _ => {
                self.slots.remove(&slot);
                if slot == 0 {
                    self.slots.remove(&10);
                } else if slot == 10 {
                    self.slots.remove(&0);
                }
            }
        }
        self.save();
    }

    pub fn get_slot(&self, slot: u8) -> Option<&String> {
        if slot == 0 {
            self.slots.get(&0).or_else(|| self.slots.get(&10))
        } else if slot == 10 {
            self.slots.get(&10).or_else(|| self.slots.get(&0))
        } else {
            self.slots.get(&slot)
        }
    }

    pub fn clear_all(&mut self) {
        self.target = None;
        self.slots.clear();
        self.save();
    }
}

pub fn get_config_dir() -> PathBuf {
    if let Ok(config_home) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(config_home).join("voicy")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("voicy")
    } else {
        PathBuf::from(".config/voicy")
    }
}

pub fn get_config_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        let voic_path = PathBuf::from(&home)
            .join(".config")
            .join("voic")
            .join(DEFAULT_CONFIG_FILENAME);
        if voic_path.exists() {
            return voic_path;
        }
    }
    get_config_dir().join(DEFAULT_CONFIG_FILENAME)
}
