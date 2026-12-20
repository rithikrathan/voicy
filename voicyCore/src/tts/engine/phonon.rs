use crate::tts::playback::PlaybackService;
pub use crate::tts::preprocess::strip_markdown;
use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{SpeechOptions, Synth};
use std::fs;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

struct SynthesisJob {
    id: u64,
    text: String,
    voice: Option<String>,
    volume: Option<f32>,
}

pub struct TtsManager {
    default_voice: Arc<Mutex<String>>,
    synth_tx: Sender<SynthesisJob>,
    playback: PlaybackService,
}

impl TtsManager {
    pub fn new(model_dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_playback(model_dir, PlaybackService::new())
    }

    pub fn with_playback(
        model_dir: &Path,
        playback: PlaybackService,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let config_path = model_dir.join("config.json");
        let model_path = model_dir.join("model.q8.gguf");
        let tokenizer_path = model_dir.join("tokenizer.json");
        let default_voice_path = model_dir.join("default-voice.safetensors");
        let voices_dir = model_dir.join("voices");

        let cfg = read_config(&config_path)?;
        let mut builder =
            Synth::builder(cfg, &model_path, Lang::En).tokenizer_file(&tokenizer_path);

        if default_voice_path.exists() {
            builder = builder.add_voice("default", &default_voice_path);
        }

        // Pre-register all available voices
        if voices_dir.exists() {
            if let Ok(entries) = fs::read_dir(&voices_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|s| s.to_str()) == Some("safetensors") {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            builder = builder.add_voice(stem, &path);
                        }
                    }
                }
            }
        }

        let synth = builder.build()?;
        let initial_voice = if default_voice_path.exists() {
            "default".to_string()
        } else {
            "Alfie".to_string()
        };

        let synth_arc = Arc::new(Mutex::new(synth));
        let default_voice_arc = Arc::new(Mutex::new(initial_voice));

        // Pipeline channels:
        // Client -> synth_tx -> [Synthesis Thread] -> PlaybackService
        let (synth_tx, synth_rx): (Sender<SynthesisJob>, Receiver<SynthesisJob>) = mpsc::channel();

        // 1. Pipeline Stage 1: Synthesis Thread (Synthesizes ahead into playback service)
        let s_clone = Arc::clone(&synth_arc);
        let dv_clone = Arc::clone(&default_voice_arc);
        let playback_synth = playback.clone();

        std::thread::spawn(move || {
            while let Ok(job) = synth_rx.recv() {
                // Check if cancelled before starting synthesis
                if playback_synth.is_cancelled(job.id) {
                    crate::log_info!(
                        "[voicy] [tts] Skipping cancelled job #{} before synthesis.",
                        job.id
                    );
                    continue;
                }

                let cleaned = strip_markdown(&job.text);
                if cleaned.is_empty() {
                    continue;
                }

                let chosen_voice = match job.voice {
                    Some(ref v) if !v.trim().is_empty() => v.trim().to_string(),
                    _ => dv_clone.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                };

                let opts = SpeechOptions {
                    voice: Some(chosen_voice),
                    temperature: None,
                    seed: None,
                    cfg_coef: None,
                    max_tokens_per_chunk: None,
                    post_process: None,
                };

                crate::log_info!(
                    "[voicy] [tts] [pipeline] Synthesizing speech #{} ahead: \"{}\"...",
                    job.id,
                    job.text
                );

                let synth_res: Result<(Vec<f32>, u32), String> = {
                    match s_clone.lock() {
                        Ok(synth) => {
                            let sr = synth.sample_rate();
                            synth
                                .say_with(&cleaned, &opts)
                                .map(|pcm| (pcm, sr))
                                .map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e.to_string()),
                    }
                };

                // Check again if cancelled while synthesizing
                if playback_synth.is_cancelled(job.id) {
                    crate::log_info!(
                        "[voicy] [tts] Discarding synthesized job #{} due to cancellation.",
                        job.id
                    );
                    continue;
                }

                let (samples, sample_rate) = match synth_res {
                    Ok((s, sr)) => (s, sr),
                    Err(e) => {
                        crate::log_error!("[voicy] [tts] Synthesis failed for #{}: {}", job.id, e);
                        continue;
                    }
                };

                if samples.is_empty() {
                    continue;
                }

                playback_synth.enqueue_pcm(job.id, samples, sample_rate, job.volume);
            }
        });

        Ok(Self {
            default_voice: default_voice_arc,
            synth_tx,
            playback,
        })
    }

    pub fn pause_playback(&self) {
        self.playback.pause_playback();
    }

    pub fn resume_playback(&self) {
        self.playback.resume_playback();
    }

    pub fn set_default_voice(&self, voice: &str) {
        if let Ok(mut v) = self.default_voice.lock() {
            *v = voice.to_string();
        }
    }

    pub fn get_current_voice(&self) -> String {
        self.default_voice
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| "Alba".to_string())
    }

    pub fn enqueue_speech(&self, text: String, voice: Option<String>, volume: Option<f32>) -> u64 {
        let id = self.playback.next_job_id();
        let _ = self.synth_tx.send(SynthesisJob {
            id,
            text,
            voice,
            volume,
        });
        id
    }

    /// Stop ongoing playback immediately, without clearing the queued speech jobs behind it
    pub fn stop_current(&self) {
        self.playback.stop_current();
    }

    /// Stop ongoing playback AND cancel/clear all pending queued speech jobs
    pub fn queue_free(&self) {
        self.playback.queue_free();
    }

    pub fn is_speaking(&self) -> bool {
        self.playback.is_speaking()
    }
}

impl crate::tts::TtsEngine for TtsManager {
    fn pause_playback(&self) {
        TtsManager::pause_playback(self);
    }

    fn resume_playback(&self) {
        TtsManager::resume_playback(self);
    }

    fn set_default_voice(&self, voice: &str) {
        TtsManager::set_default_voice(self, voice);
    }

    fn get_current_voice(&self) -> String {
        TtsManager::get_current_voice(self)
    }

    fn enqueue_speech(&self, text: String, voice: Option<String>, volume: Option<f32>) -> u64 {
        TtsManager::enqueue_speech(self, text, voice, volume)
    }

    fn stop_current(&self) {
        TtsManager::stop_current(self);
    }

    fn queue_free(&self) {
        TtsManager::queue_free(self);
    }

    fn is_speaking(&self) -> bool {
        TtsManager::is_speaking(self)
    }
}
