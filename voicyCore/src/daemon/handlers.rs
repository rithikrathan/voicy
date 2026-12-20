use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use crate::comms::remote::ws_server;
use crate::config;
use crate::stt;

use super::commands::ParsedCommand;
use super::worker::{SttWorkerTask, WorkerState};
use super::DaemonContext;

pub(super) fn handle_client_command(
    parsed: &ParsedCommand,
    ctx: &DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    match parsed.base_cmd.as_str() {
        "CLIENT:STATUS" => {
            let is_on = ctx.shared_state.client_mode_enabled.load(Ordering::SeqCst);
            let _ = stream.write_all(format!("{}\n", is_on).as_bytes());
        }
        "CLIENT:ON" => {
            ctx.shared_state
                .client_mode_enabled
                .store(true, Ordering::SeqCst);
            ctx.ws_server
                .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: true });
            let _ = stream.write_all(b"on\n");
        }
        "CLIENT:OFF" => {
            ctx.shared_state
                .client_mode_enabled
                .store(false, Ordering::SeqCst);
            ctx.ws_server
                .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: false });
            let _ = stream.write_all(b"off\n");
        }
        "CLIENT:TOGGLE" => {
            let current = ctx.shared_state.client_mode_enabled.load(Ordering::SeqCst);
            let new_val = !current;
            ctx.shared_state
                .client_mode_enabled
                .store(new_val, Ordering::SeqCst);
            ctx.ws_server
                .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: new_val });
            let resp = if new_val { "on\n" } else { "off\n" };
            let _ = stream.write_all(resp.as_bytes());
        }
        _ => {}
    }
    let _ = stream.flush();
}

pub(super) fn handle_tts_command(
    parsed: &ParsedCommand,
    ctx: &DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    let cmd = &parsed.base_cmd;
    if cmd.starts_with("SPEAK:") {
        let json_str = cmd.strip_prefix("SPEAK:").unwrap_or("").trim();
        #[derive(serde::Deserialize)]
        struct SpeakPayload {
            text: String,
            voice: Option<String>,
            volume: Option<f32>,
            adapter: Option<String>,
            #[serde(default)]
            oneshot: bool,
            model: Option<String>,
            options: Option<serde_json::Value>,
        }

        let (text_to_speak, voice_opt, volume_opt, adapter_opt, oneshot, model_opt, options_opt) =
            if let Ok(parsed) = serde_json::from_str::<SpeakPayload>(json_str) {
                (
                    parsed.text,
                    parsed.voice,
                    parsed.volume,
                    parsed.adapter,
                    parsed.oneshot,
                    parsed.model,
                    parsed.options,
                )
            } else {
                (json_str.to_string(), None, None, None, false, None, None)
            };

        let explicit_adapter = adapter_opt
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .is_some();
        let should_route_to_phone = !explicit_adapter
            && ctx.shared_state.route_tts_to_phone.load(Ordering::SeqCst)
            && ctx.shared_state.client_connected.load(Ordering::SeqCst);

        if should_route_to_phone {
            ctx.ws_server
                .broadcast(&ws_server::DaemonOutMessage::TtsPrompt {
                    text: text_to_speak,
                });
            let _ = stream.write_all(b"ok\n");
        } else {
            let req = crate::adapters::pipeline::SpeakRequest {
                text: text_to_speak,
                voice: voice_opt,
                volume: volume_opt,
                adapter: adapter_opt,
                oneshot,
                model: model_opt,
                options: options_opt,
            };
            match ctx.pipeline.speak(req, &ctx.tts_manager) {
                Ok(()) => {
                    let _ = stream.write_all(b"ok\n");
                }
                Err(e) => {
                    let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                }
            }
        }
        let _ = stream.flush();
        return;
    }

    match cmd.as_str() {
        "STOP_TTS" => {
            ctx.pipeline.cancel_tts_current();
            ctx.playback.stop_current();
            let _ = stream.write_all(b"ok\n");
        }
        "TTS_CLEAR_AND_STOP" => {
            ctx.pipeline.cancel_tts_all();
            ctx.playback.queue_free();
            let _ = stream.write_all(b"ok\n");
        }
        "LIST_VOICES" => {
            let catalog_text = get_voice_catalog_formatted();
            let _ = stream.write_all(catalog_text.as_bytes());
        }
        _ => {}
    }
    let _ = stream.flush();
}

pub(super) fn handle_model_command(
    parsed: &ParsedCommand,
    ctx: &mut DaemonContext,
    worker: &WorkerState,
    stream: &mut std::os::unix::net::UnixStream,
) {
    let cmd = &parsed.base_cmd;
    if cmd == "MODEL" {
        let mut available: Vec<_> = ctx.voicy_cfg.models.keys().cloned().collect();
        available.sort();
        let resp = format!(
            "Active STT model: {}\nAvailable models: {}\n",
            ctx.active_model_name,
            available.join(", ")
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        return;
    }

    if cmd.starts_with("MODEL:") {
        let target_name = cmd.strip_prefix("MODEL:").unwrap_or("").trim();
        if let Some(profile) = ctx.voicy_cfg.models.get(target_name).cloned() {
            if let Err(missing) = stt::validate_model_files(&profile) {
                let missing_list = missing.join(", ");
                crate::log_warn!(
                    "[voicy] Model '{}' not found. Missing files: [{}]. Falling back to active model '{}'.",
                    target_name, missing_list, ctx.active_model_name
                );
                let msg = format!(
                    "Model '{}' not found. Missing files: [{}]. Falling back to active model '{}'.\n",
                    target_name, missing_list, ctx.active_model_name
                );
                let _ = stream.write_all(msg.as_bytes());
                let _ = stream.flush();
                return;
            }

            let (resp_tx, resp_rx) = mpsc::channel();
            if let Err(e) = worker.tx.send(SttWorkerTask::ReloadModel {
                model_name: target_name.to_string(),
                model_profile: profile,
                resp_tx,
            }) {
                let msg = format!("Error sending reload task to worker: {}\n", e);
                let _ = stream.write_all(msg.as_bytes());
                let _ = stream.flush();
                return;
            }

            match resp_rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(reloaded_name)) => {
                    ctx.active_model_name = reloaded_name.clone();
                    ctx.voicy_cfg.active_model = reloaded_name.clone();
                    if let Err(e) = ctx.voicy_cfg.save() {
                        crate::log_warn!("[voicy] Warning: Failed to persist config: {}", e);
                    }
                    let msg = format!(
                        "Successfully switched active STT model to '{}'.\n",
                        reloaded_name
                    );
                    let _ = stream.write_all(msg.as_bytes());
                }
                Ok(Err(e)) => {
                    let msg = format!(
                        "Failed to reload model '{}': {}. Falling back to active model '{}'.\n",
                        target_name, e, ctx.active_model_name
                    );
                    crate::log_warn!(
                        "[voicy] Failed to reload model '{}': {}. Falling back to active model '{}'.",
                        target_name, e, ctx.active_model_name
                    );
                    let _ = stream.write_all(msg.as_bytes());
                }
                Err(e) => {
                    let msg = format!("Timeout waiting for model reload: {}\n", e);
                    let _ = stream.write_all(msg.as_bytes());
                }
            }
        } else {
            let msg = format!(
                "Error: Model '{}' not found in config.toml. Falling back to active model '{}'.\n",
                target_name, ctx.active_model_name
            );
            crate::log_warn!(
                "[voicy] Model '{}' not found in config.toml. Falling back to active model '{}'.",
                target_name, ctx.active_model_name
            );
            let _ = stream.write_all(msg.as_bytes());
        }
        let _ = stream.flush();
    }
}

pub(super) fn handle_dataset_command(
    parsed: &ParsedCommand,
    ctx: &mut DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    match parsed.base_cmd.as_str() {
        "DATASET:STATUS" => {
            let d = ctx.dataset_settings.lock().unwrap();
            let resp = format!(
                "Audio Dataset: {} (Dir: {})\nText Dataset:  {} (Log: {})\nMetadata Embed: {}\n",
                if d.audio_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                d.audio_dir.display(),
                if d.text_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                d.log_file
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "none".to_string()),
                if d.embed_transcript {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let _ = stream.write_all(resp.as_bytes());
        }

        "DATASET:AUDIO:ON" => {
            {
                let mut d = ctx.dataset_settings.lock().unwrap();
                d.audio_enabled = true;
            }
            ctx.voicy_cfg.dataset.audio_enabled = true;
            let _ = ctx.voicy_cfg.save();
            let _ = stream.write_all(b"Audio dataset collection enabled.\n");
        }

        "DATASET:AUDIO:OFF" => {
            {
                let mut d = ctx.dataset_settings.lock().unwrap();
                d.audio_enabled = false;
            }
            ctx.voicy_cfg.dataset.audio_enabled = false;
            let _ = ctx.voicy_cfg.save();
            let _ = stream.write_all(b"Audio dataset collection disabled.\n");
        }

        "DATASET:AUDIO:STATUS" => {
            let d = ctx.dataset_settings.lock().unwrap();
            let resp = format!(
                "Audio Dataset: {} (Dir: {})\n",
                if d.audio_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                d.audio_dir.display()
            );
            let _ = stream.write_all(resp.as_bytes());
        }

        "DATASET:TEXT:ON" => {
            {
                let mut d = ctx.dataset_settings.lock().unwrap();
                d.text_enabled = true;
            }
            ctx.voicy_cfg.dataset.text_enabled = true;
            let _ = ctx.voicy_cfg.save();
            let _ = stream.write_all(b"Text dataset collection enabled.\n");
        }

        "DATASET:TEXT:OFF" => {
            {
                let mut d = ctx.dataset_settings.lock().unwrap();
                d.text_enabled = false;
            }
            ctx.voicy_cfg.dataset.text_enabled = false;
            let _ = ctx.voicy_cfg.save();
            let _ = stream.write_all(b"Text dataset collection disabled.\n");
        }

        "DATASET:TEXT:STATUS" => {
            let d = ctx.dataset_settings.lock().unwrap();
            let resp = format!(
                "Text Dataset: {} (Log: {})\n",
                if d.text_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                d.log_file
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "none".to_string())
            );
            let _ = stream.write_all(resp.as_bytes());
        }

        _ => {}
    }
    let _ = stream.flush();
}

// =============================================================================
// Utilities
// =============================================================================

pub(super) fn get_voice_catalog_formatted() -> String {
    let mut out = String::from("Available On-Device Voices:\n");

    let voicy_cfg = config::VoicyConfig::load();
    let asset_paths = [
        std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(&voicy_cfg.share_voices_json_path)),
        Some(PathBuf::from(&voicy_cfg.local_voices_json_path)),
    ];

    let mut loaded = false;
    for path_opt in asset_paths {
        if let Some(path) = path_opt {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(voices) = serde_json::from_str::<Vec<serde_json::Value>>(&content) {
                        for v in voices {
                            let name = v["name"].as_str().unwrap_or("Unknown");
                            let desc = v["description"].as_str().unwrap_or("");
                            out.push_str(&format!("- {}: {}\n", name, desc));
                        }
                        loaded = true;
                        break;
                    }
                }
            }
        }
    }

    if !loaded {
        out.push_str("- Error: Could not load voices.json catalog from assets.\n");
    }

    out
}
