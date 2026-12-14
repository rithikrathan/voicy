// INFO:
// -----------------------------------------------------------------------------
// Name: config.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Configuration schema, defaults, and profile persistence.
// -----------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::paths::get_config_path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfile {
    pub engine: String,
    pub path: PathBuf,
    pub encoder: Option<String>,
    pub decoder: Option<String>,
    pub tokens: Option<String>,
    pub language: String,
    pub num_threads: usize,
}

// NOTE: make the model path as empty and make sure this logs and stops daemon
// by telling model not configured and stop else use the configured path
// TODO: why is this a gneric model need to split into tts and stt for
// configuretion?
impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            engine: "whisper".to_string(),
            path: PathBuf::new(),
            encoder: None,
            decoder: None,
            tokens: None,
            language: "en".to_string(),
            num_threads: 4, // NOTE: runs on cpu btw
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub sample_rate: u32,
    pub silence_threshold: f32,
    pub frame_ms: usize,
    pub pad_ms: usize,
    pub compress_internal: bool,
    pub max_pause_ms: usize,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            sample_rate: 16000,
            silence_threshold: 0.015,
            frame_ms: 30,
            pad_ms: 100,
            compress_internal: false,
            max_pause_ms: 340,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatasetSettings {
    pub audio_enabled: bool,
    pub audio_dir: PathBuf,
    pub text_enabled: bool,
    // <instruction:1>  need to rename this to transcription_dataset
    pub log_file: Option<PathBuf>,
    pub embed_transcript: bool,
    pub rewrite_dataset_enabled: bool,
    pub rewrite_dataset_dir: PathBuf,
}

impl Default for DatasetSettings {
    fn default() -> Self {
        Self {
            audio_enabled: false,
            audio_dir: PathBuf::new(),
            text_enabled: false,
            log_file: None,
            embed_transcript: true,
            rewrite_dataset_enabled: false,
            rewrite_dataset_dir: PathBuf::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub copy_to_clipboard: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            copy_to_clipboard: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SoundSettings {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsSettings {
    pub engine: String,
    pub enabled: bool,
    pub model_dir: PathBuf,
    pub default_voice: String,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            engine: "phonon".to_string(),
            enabled: true,
            model_dir: PathBuf::new(),
            default_voice: "Alba".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RewriteSettings {
    pub enabled: bool,
    pub model: String,
    pub api_url: String,
    pub api_key_env: String,
    pub rewrite_prompt: String,
    pub vocab_path: PathBuf,
    pub timeout_ms: u64,
}

impl Default for RewriteSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model: "nvidia/nemotron-3.5-lightning-30b-a3b".to_string(),
            api_url: "https://integrate.api.nvidia.com/v1/chat/completions".to_string(),
            api_key_env: "NVIDIA_API_KEY".to_string(),
            rewrite_prompt: String::new(),
            vocab_path: PathBuf::new(),
            timeout_ms: 90_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct VoicyConfig {
    pub active_model: String,
    pub models: HashMap<String, ModelProfile>,
    pub audio: AudioSettings,
    pub output: OutputSettings,
    pub dataset: DatasetSettings,
    pub sound: SoundSettings,
    pub tts: TtsSettings,
    pub rewrite: RewriteSettings,
    #[serde(default = "default_ws_port")]
    pub ws_port: u16,
    #[serde(default = "default_share_voices_json_path")]
    pub share_voices_json_path: String,
    #[serde(default = "default_local_voices_json_path")]
    pub local_voices_json_path: String,
}

fn default_ws_port() -> u16 {
    9099
}

fn default_share_voices_json_path() -> String {
    ".local/share/voicy/assets/voices.json".to_string()
}

fn default_local_voices_json_path() -> String {
    "assets/voices.json".to_string()
}

impl VoicyConfig {
    /// Serializes and writes current configuration to disk, current config
    /// are like live reloading models and toggling dataset collection ... etc
    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_path = get_config_path();
        if let Some(parent) = config_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let toml_str = toml::to_string_pretty(self)?;
        fs::write(&config_path, toml_str)?;
        Ok(())
    }

    /// Loads configuration from disk, creating and saving defaults if missing.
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

    /// Returns the active model profile and its identifier.
    pub fn get_active_model_profile(&self) -> Option<(String, ModelProfile)> {
        self.models
            .get(&self.active_model)
            .map(|profile| (self.active_model.clone(), profile.clone()))
    }
}
