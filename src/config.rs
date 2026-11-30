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
            path: PathBuf::from("models/sherpa-onnx-whisper-distil-small.en"),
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
    pub enable_high_pass: bool,
    pub high_pass_cutoff: f32,
    pub enable_peak_norm: bool,
    pub peak_target: f32,
    pub timeout_seconds: u64,
    pub vad_model: PathBuf,
    pub vad_min_silence_duration: f32,
    pub vad_min_speech_duration: f32,
    pub vad_threshold: f32,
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
            enable_high_pass: true,
            high_pass_cutoff: 80.0,
            enable_peak_norm: true,
            peak_target: 0.90,
            timeout_seconds: 30,
            // <question> where are these paths come from
            vad_model: PathBuf::from("models/silero_vad.onnx"),
            vad_min_silence_duration: 0.70,
            vad_min_speech_duration: 0.40,
            vad_threshold: 0.45,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatasetSettings {
    pub audio_enabled: bool,
    pub audio_dir: PathBuf,
    pub embed_transcript: bool,
    pub text_enabled: bool,
    pub text_log_file: Option<PathBuf>,
}

impl Default for DatasetSettings {
    fn default() -> Self {
        Self {
            audio_enabled: true,
            // <question> where are these paths come from
            audio_dir: PathBuf::from("dataset/audio"),
            embed_transcript: true,
            text_enabled: true,
            text_log_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub typing_delay_ms: u64,
    pub copy_to_clipboard: bool,
    // <question> will this setting conflict when the mode is target to a
    pub type_to_active_window: bool,
    pub append_to_file: bool,
    /// Path to append transcriptions for dataset collection. Set to "" or None to disable.
    pub log_file: Option<PathBuf>,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            typing_delay_ms: 10,
            copy_to_clipboard: true,
            type_to_active_window: true,
            append_to_file: true,
            log_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    pub play_cues: bool,
    pub mute_external_audio: bool,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            play_cues: true,
            mute_external_audio: true,
        }
    }
}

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
            model_dir: PathBuf::from("models/phonon-31m-en"),
            default_voice: "Alba".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoicyConfig {
    pub active_model: String,
    pub models: HashMap<String, ModelProfile>,
    pub audio: AudioSettings,
    pub output: OutputSettings,
    pub dataset: DatasetSettings,
    pub sound: SoundSettings,
    pub tts: TtsSettings,
}

impl Default for VoicyConfig {
    fn default() -> Self {
        let mut models = HashMap::new();
        models.insert(
            "distil-small.en".to_string(),
            ModelProfile {
                engine: "whisper".to_string(),
                // <question> where are these paths come from
                path: PathBuf::from("models/sherpa-onnx-whisper-distil-small.en"),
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
                engine: "whisper".to_string(),
                // <question> where are these paths come from
                path: PathBuf::from("models/sherpa-onnx-whisper-small.en"),
                encoder: Some("small.en-encoder.int8.onnx".to_string()),
                decoder: Some("small.en-decoder.int8.onnx".to_string()),
                tokens: Some("small.en-tokens.txt".to_string()),
                language: "en".to_string(),
                num_threads: 4,
            },
        );

        Self {
            active_model: "distil-small.en".to_string(),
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
    // <question>what is this used for, will this write a default config when there is none found?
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

    pub fn get_active_model_profile(&self) -> Option<(String, ModelProfile)> {
        self.models
            .get(&self.active_model)
            .map(|profile| (self.active_model.clone(), profile.clone()))
    }
}
