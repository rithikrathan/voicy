use std::io::Write;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::adapters::interface;
use crate::comms::ipc::{self, Sockets};
use crate::comms::rain::RainMessage;
use crate::comms::remote::ws_server;
use crate::config;
use crate::host::TargetState;
use crate::mode::RecordingMode;
use crate::stt::audio;
use crate::utils::mutex::MutexExt;

use super::recording::{
    cancel_recording, resolve_recording_slot, start_recording, stop_recording, RecordingState,
};
use super::worker::WorkerState;
use super::DaemonContext;

// =============================================================================
// Command Parsing
// =============================================================================

#[derive(Clone)]
pub(super) struct ParsedCommand {
    pub(super) base_cmd: String,
    pub(super) slot_opt: Option<u8>,
    pub(super) mode: RecordingMode,
}

pub(super) fn parse_command(raw_line: &str) -> ParsedCommand {
    let mut clean_cmd = raw_line.trim().to_string();
    let mut slot_opt = None;

    if let Some(pos) = clean_cmd.rfind(":SLOT:") {
        let slot_str = &clean_cmd[pos + 6..];
        if let Ok(s) = slot_str.parse::<u8>() {
            slot_opt = Some(s);
        }
        clean_cmd.truncate(pos);
    }

    let is_btw = clean_cmd.ends_with(":BTW");
    if is_btw {
        clean_cmd.truncate(clean_cmd.len() - 4);
    }

    let is_dictate = clean_cmd.ends_with(":DICTATE");
    if is_dictate {
        clean_cmd.truncate(clean_cmd.len() - 8);
    }

    ParsedCommand {
        base_cmd: clean_cmd,
        slot_opt,
        mode: RecordingMode::from_flags(is_dictate, is_btw),
    }
}

// =============================================================================
// Command Handlers
// =============================================================================

pub(super) fn handle_target_command(
    parsed: &ParsedCommand,
    ctx: &mut DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    let base_cmd = &parsed.base_cmd;

    if base_cmd == "TARGET:RAIN" {
        crate::log_info!(
            "[voicy] [RAIN] Rain target signal received! Sending greeting across RAIN socket."
        );
        let payload = RainMessage::greeting();
        if let Err(e) = ipc::send_command(Sockets::Rain, &payload) {
            crate::log_info!(
                "[voicy] [RAIN] Notice: Could not deliver greeting to RAIN socket: {}",
                e
            );
        }
        let _ = stream.write_all(b"{\"hala rain!\"}\n");
        let _ = stream.flush();
        return;
    }

    if base_cmd == "TARGET:CLR_ALL" {
        let mut state = TargetState::load();
        state.clear_all();
        {
            let mut lock = ctx.active_target.lock_recover();
            *lock = None;
        }
        ctx.ws_server
            .broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                target: None,
                is_btw: false,
                target_name: None,
            });
        crate::log_info!(
            "[voicy] All targets cleared (primary and slots). Defaulting to dictation fallback."
        );
        let _ = stream.write_all(
            b"All targets cleared (primary and slots). Defaulting to dictation fallback.\n",
        );
        let _ = stream.flush();
        return;
    }

    if base_cmd == "TARGET:CLR_PRIMARY" {
        let mut state = TargetState::load();
        state.clear_primary();
        {
            let mut lock = ctx.active_target.lock_recover();
            *lock = None;
        }
        ctx.ws_server
            .broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                target: None,
                is_btw: false,
                target_name: None,
            });
        crate::log_info!("[voicy] Primary target cleared. Defaulting to dictation fallback.");
        let _ = stream.write_all(b"Target cleared (null). Defaulting to dictation fallback.\n");
        let _ = stream.flush();
        return;
    }

    if base_cmd == "TARGET:CLR_SLOT" {
        if let Some(slot) = parsed.slot_opt {
            let mut state = TargetState::load();
            state.clear_slot(slot);
            crate::log_info!("[voicy] Target slot {} cleared.", slot);
            let _ = stream.write_all(format!("Target slot {} cleared.\n", slot).as_bytes());
        } else {
            let _ = stream.write_all(b"Error: Missing slot number for TARGET:CLR_SLOT.\n");
        }
        let _ = stream.flush();
        return;
    }

    if base_cmd == "TARGET:LIST" {
        let state = TargetState::load();
        let mut lines = Vec::new();
        match &state.target {
            Some(t) => lines.push(format!("Primary: {}", t)),
            None => lines.push("Primary: none (dictation fallback)".to_string()),
        }
        if state.slots.is_empty() {
            lines.push("Slots: none".to_string());
        } else {
            let mut slots: Vec<_> = state.slots.iter().collect();
            slots.sort_by_key(|(slot, _)| **slot);
            for (slot, target) in slots {
                lines.push(format!("Slot {}: {}", slot, target));
            }
        }
        let _ = stream.write_all(lines.join("\n").as_bytes());
        let _ = stream.write_all(b"\n");
        let _ = stream.flush();
        return;
    }

    let mut state = TargetState::load();
    let mut parts = base_cmd.splitn(2, ':');
    let _ = parts.next();
    if let Some(new_target) = parts.next() {
        let trimmed = new_target.trim();
        let mut lock = ctx.active_target.lock_recover();
        if let Some(slot) = parsed.slot_opt {
            if trimmed == "none" || trimmed.is_empty() {
                state.set_slot(slot, None);
                let _ = stream.write_all(format!("Target slot {} cleared.\n", slot).as_bytes());
            } else {
                state.set_slot(slot, Some(trimmed));
                let _ = stream
                    .write_all(format!("Target slot {} set to: '{}'\n", slot, trimmed).as_bytes());
            }
        } else {
            if trimmed == "none" || trimmed.is_empty() {
                *lock = None;
                state.set_primary(None);
                crate::log_info!("[voicy] Active target cleared (null). Defaulting to dictation fallback.");
                ctx.ws_server
                    .broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                        target: None,
                        is_btw: false,
                        target_name: None,
                    });
                let _ =
                    stream.write_all(b"Target cleared (null). Defaulting to dictation fallback.\n");
            } else {
                *lock = Some(trimmed.to_string());
                state.set_primary(Some(trimmed));
                crate::log_info!("[voicy] Active target set to: '{}'", trimmed);
                let target_name = ws_server::resolve_pane_names().get(trimmed).cloned();
                ctx.ws_server
                    .broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                        target: Some(trimmed.to_string()),
                        is_btw: false,
                        target_name,
                    });
                let _ =
                    stream.write_all(format!("Active target set to: '{}'\n", trimmed).as_bytes());
            }
        }
    } else {
        if let Some(slot) = parsed.slot_opt {
            match state.get_slot(slot) {
                Some(t) => {
                    let _ = stream.write_all(format!("Target slot {}: {}\n", slot, t).as_bytes());
                }
                None => {
                    let _ = stream.write_all(format!("Target slot {}: none\n", slot).as_bytes());
                }
            }
        } else {
            let lock = ctx.active_target.lock_recover();
            match lock.as_deref() {
                Some(t) => {
                    let _ = stream.write_all(format!("Target: {}\n", t).as_bytes());
                }
                None => {
                    let _ = stream.write_all(b"Target: null (dictation fallback)\n");
                }
            }
        }
    }
    let _ = stream.flush();
}

pub(super) fn handle_recording_command(
    parsed: &ParsedCommand,
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    ctx: &DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    match parsed.base_cmd.as_str() {
        "START" => {
            if let Some(target) = resolve_recording_slot(parsed.slot_opt, stream) {
                recording_state.target_override = target;
            } else {
                return;
            }

            recording_state.mode = parsed.mode;
            start_recording(recorder, recording_state, worker, &ctx.playback, &ctx.pipeline, stream);
            let _ = stream.flush();
        }

        "STOP" => {
            stop_recording(recorder, recording_state, worker, &ctx.playback, stream);
            let _ = stream.flush();
        }

        "TOGGLE" => {
            if recorder.is_recording() {
                stop_recording(recorder, recording_state, worker, &ctx.playback, stream);
            } else {
                if let Some(target) = resolve_recording_slot(parsed.slot_opt, stream) {
                    recording_state.target_override = target;
                } else {
                    return;
                }

                recording_state.mode = parsed.mode;
                start_recording(recorder, recording_state, worker, &ctx.playback, &ctx.pipeline, stream);
            }
            let _ = stream.flush();
        }

        "CANCEL" => {
            cancel_recording(
                recorder,
                recording_state,
                worker,
                &ctx.playback,
                &ctx.pipeline,
                stream,
            );
            let _ = stream.flush();
        }

        _ => {}
    }
}

pub(super) fn get_daemon_status(
    recorder: &audio::AudioRecorder,
    worker: &WorkerState,
    ctx: &DaemonContext,
) -> &'static str {
    let client_state = if ctx.shared_state.client_mode_enabled.load(Ordering::SeqCst)
        && ctx.shared_state.client_connected.load(Ordering::SeqCst)
    {
        ctx.shared_state.client_active_state.lock_recover().clone()
    } else {
        "idle".to_string()
    };

    if recorder.is_recording() {
        "recording"
    } else if client_state == "listening" {
        "client_listening"
    } else if worker.is_transcribing.load(Ordering::SeqCst) {
        "transcribing"
    } else if client_state == "transmitting" {
        "client_transmitting"
    } else if worker.is_typing.load(Ordering::SeqCst) {
        "typing"
    } else if ctx.playback.is_speaking() {
        "speaking"
    } else {
        "idle"
    }
}

pub(super) fn handle_status_command(
    parsed: &ParsedCommand,
    recorder: &audio::AudioRecorder,
    recording_state: &RecordingState,
    worker: &WorkerState,
    ctx: &DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if parsed.base_cmd == "STATUS" {
        let state = get_daemon_status(recorder, worker, ctx);
        let _ = stream.write_all(format!("{}\n", state).as_bytes());
        let _ = stream.flush();
        return;
    }

    if parsed.base_cmd == "STATUS_FULL" {
        let state = if recorder.is_recording() {
            "recording"
        } else if worker.is_transcribing.load(Ordering::SeqCst) {
            "transcribing"
        } else if worker.is_typing.load(Ordering::SeqCst) {
            "typing"
        } else if ctx.playback.is_speaking() {
            "speaking"
        } else {
            "idle"
        };

        let target_val = ctx.active_target.lock_recover().clone();
        let is_speaking = ctx.playback.is_speaking();
        let primary_stt = ctx
            .adapter_manager
            .primary_id_for_stage(voicy_protocol::AdapterStage::STT);
        let primary_tts = ctx
            .adapter_manager
            .primary_id_for_stage(voicy_protocol::AdapterStage::TTS);

        let target_state = TargetState::load();

        let d = ctx.dataset_settings.lock_recover();
        let status_obj = serde_json::json!({
            "state": state,
            "target": target_val,
            "slots": target_state.slots,
            "is_dictate": recording_state.mode.is_dictate(),
            "is_btw": recording_state.mode.is_btw(),
            "whisper_model": primary_stt.as_deref().unwrap_or("none"),
            "tts_model": primary_tts.as_deref().unwrap_or("none"),
            "tts_enabled": primary_tts.is_some(),
            "tts_speaking": is_speaking,
            "voice": ctx.voicy_cfg.tts.default_voice,
            "dataset": {
                "audio_enabled": d.audio_enabled,
                "audio_dir": d.audio_dir,
                "embed_transcript": d.embed_transcript,
                "text_enabled": d.text_enabled,
                "log_file": d.log_file,
            }
        });

        let _ = stream.write_all(format!("{}\n", status_obj).as_bytes());
        let _ = stream.flush();
    }
}

pub(super) fn handle_calibrate_command(
    parsed: &ParsedCommand,
    recorder: &audio::AudioRecorder,
    ctx: &mut DaemonContext,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        let _ = stream.write_all(b"error: cannot calibrate while recording\n");
        let _ = stream.flush();
        return;
    }

    let duration_ms = parsed
        .base_cmd
        .strip_prefix("CALIBRATE:")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(500)
        .clamp(100, 10_000);

    let response = match audio::calibrate_ambient_threshold(duration_ms) {
        Ok(threshold) => {
            recorder.set_silence_threshold(threshold);
            ctx.voicy_cfg.audio.silence_threshold = threshold;

            let mut persisted = config::VoicyConfig::load();
            persisted.audio.silence_threshold = threshold;
            if let Err(e) = persisted.save() {
                crate::log_warn!(
                    "[voicy] [calibrate] Failed to persist silence threshold: {}",
                    e
                );
            }

            crate::log_info!(
                "[voicy] [calibrate] Silence threshold set to {}",
                threshold
            );
            format!("calibrated:{}\n", threshold)
        }
        Err(e) => {
            crate::log_error!("[voicy] [calibrate] Calibration failed: {}", e);
            format!("error: calibration failed: {}\n", e)
        }
    };

    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

pub(super) fn handle_test_command(
    line: &str,
    adapter_manager: &interface::AdapterManager,
    stream: &mut std::os::unix::net::UnixStream,
) {
    let test_cmd = line.strip_prefix("TEST:").unwrap_or(line).trim();
    if test_cmd == "PING" {
        crate::log_info!("[voicy] Received TEST:PING command.");
        let reply = match adapter_manager.primary_id_for_stage(interface::AdapterStage::Test) {
            Some(id) => match adapter_manager.ping_id(&id, Duration::from_secs(30)) {
                Ok(name) => format!("pong: {}\n", name),
                Err(e) => format!("error: {}\n", e),
            },
            None => "error: no primary adapter registered for stage Test\n".to_string(),
        };
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    } else if let Some(raw_name) = test_cmd.strip_prefix("PING:") {
        let name = raw_name.trim();
        crate::log_info!("[voicy] Received TEST:PING:{} command.", name);
        let reply = if name.is_empty() {
            "error: missing adapter name\n".to_string()
        } else {
            match adapter_manager.ensure_running(name, interface::SpawnMode::Auxiliary) {
                Ok(id) => match adapter_manager.ping_id(&id, Duration::from_secs(30)) {
                    Ok(pong_name) => format!("pong: {}\n", pong_name),
                    Err(e) => format!("error: {}\n", e),
                },
                Err(e) => format!("error: {}\n", e),
            }
        };
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    } else if test_cmd == "CLOSE" {
        crate::log_info!("[voicy] Received TEST:CLOSE command.");
        let _ = stream.write_all(b"closing\n");
        let _ = stream.flush();
    } else {
        crate::log_warn!("[voicy] Unknown TEST command received: {}", test_cmd);
        let _ = stream.write_all(b"you good bro?\n");
    }
}

pub(super) fn handle_adapter_command(
    parsed: &ParsedCommand,
    adapter_manager: &interface::AdapterManager,
    stream: &mut std::os::unix::net::UnixStream,
) {
    let parts: Vec<&str> = parsed.base_cmd.split(':').collect();
    let action = parts
        .get(2)
        .copied()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();

    if parts.len() == 2 && parts[1].trim().eq_ignore_ascii_case("LIST") {
        let mut out = String::new();
        out.push_str("registered:\n");
        for entry in adapter_manager.list_registered() {
            out.push_str(&format!(
                "  {} stage={:?} enabled={} primary={} bin={}\n",
                entry.name,
                entry.stage,
                entry.enabled,
                entry.is_primary,
                entry.bin_path.display()
            ));
        }
        out.push_str("active:\n");
        for (id, stage, state, primary, mode) in adapter_manager.list_active() {
            out.push_str(&format!(
                "  {} stage={:?} state={:?} primary={} mode={:?}\n",
                id, stage, state, primary, mode
            ));
        }
        let _ = stream.write_all(out.as_bytes());
    } else if action == "START" {
        let name = parts.get(1).copied().unwrap_or("").trim();
        if name.is_empty() {
            crate::log_warn!("[voicy] ADAPTER:START received without an adapter name");
            let _ = stream.write_all(b"error: missing adapter name\n");
        } else {
            let mode_arg = parts
                .get(3)
                .copied()
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            let mode = match mode_arg.as_str() {
                "" | "AUXILIARY" => Some(interface::SpawnMode::Auxiliary),
                "ONESHOT" => Some(interface::SpawnMode::OneShot),
                _ => None,
            };
            match mode {
                Some(mode) => match adapter_manager.spawn_by_name(name, mode) {
                    Ok(_) => {
                        crate::log_info!("[voicy] Adapter '{}' started ({:?})", name, mode);
                        let _ = stream.write_all(b"ok\n");
                    }
                    Err(e) => {
                        crate::log_error!("[voicy] Failed to start adapter '{}': {}", name, e);
                        let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                    }
                },
                None => {
                    crate::log_warn!(
                        "[voicy] ADAPTER:START unknown spawn mode '{}' for '{}'",
                        mode_arg, name
                    );
                    let _ = stream.write_all(b"error: unknown spawn mode\n");
                }
            }
        }
    } else if action == "STOP" {
        let name = parts.get(1).copied().unwrap_or("").trim();
        if name.is_empty() {
            crate::log_warn!("[voicy] ADAPTER:STOP received without an adapter name");
            let _ = stream.write_all(b"error: missing adapter name\n");
        } else {
            match adapter_manager.halt_adapter(name) {
                Ok(_) => {
                    crate::log_info!("[voicy] Adapter '{}' stopped", name);
                    let _ = stream.write_all(b"ok\n");
                }
                Err(e) => {
                    crate::log_error!("[voicy] Failed to stop adapter '{}': {}", name, e);
                    let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                }
            }
        }
    } else if parts.len() == 2 && parts[1].trim().eq_ignore_ascii_case("RELOAD_CONFIG") {
        let cfg = crate::adapters::adapter_config::AdaptersConfig::load();
        let count = cfg.adapters.len();
        adapter_manager.replace_entries(cfg.adapters);
        crate::log_info!("[voicy] ADAPTER:RELOAD_CONFIG loaded {} adapter entries", count);
        let _ = stream.write_all(b"ok\n");
    } else if action == "RELOAD" {
        let name = parts.get(1).copied().unwrap_or("").trim();
        if name.is_empty() {
            crate::log_warn!("[voicy] ADAPTER:RELOAD received without an adapter name");
            let _ = stream.write_all(b"error: missing adapter name\n");
        } else {
            let cfg = crate::adapters::adapter_config::AdaptersConfig::load();
            let spec = match cfg.find_by_name(name) {
                Some(entry) if entry.enabled => Some(entry.to_spec()),
                Some(_) => {
                    crate::log_warn!(
                        "[voicy] Adapter '{}' is disabled in adapters.toml; skipping reload",
                        name
                    );
                    let _ = stream.write_all(b"error: adapter is disabled\n");
                    None
                }
                None => {
                    crate::log_warn!(
                        "[voicy] Adapter '{}' not found in adapters.toml; skipping reload",
                        name
                    );
                    let _ = stream.write_all(b"error: adapter not found in config\n");
                    None
                }
            };
            if let Some(spec) = spec {
                adapter_manager.replace_entries(cfg.adapters);
                match adapter_manager.reload_adapter_with_spec(name, spec) {
                    Ok(_) => {
                        crate::log_info!("[voicy] Adapter '{}' reloaded successfully", name);
                        let _ = stream.write_all(b"ok\n");
                    }
                    Err(e) => {
                        crate::log_error!("[voicy] Failed to reload adapter '{}': {}", name, e);
                        let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                    }
                }
            }
        }
    } else {
        crate::log_warn!(
            "[voicy] Unknown ADAPTER action received: {}",
            parsed.base_cmd
        );
        let _ = stream.write_all(b"unknown command\n");
    }
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_command_extracts_recording_mode_and_slot() {
        let parsed = parse_command("START:BTW:SLOT:2\n");
        assert_eq!(parsed.base_cmd, "START");
        assert_eq!(parsed.slot_opt, Some(2));
        assert_eq!(parsed.mode, RecordingMode::Btw);

        let parsed = parse_command("TOGGLE:DICTATE\n");
        assert_eq!(parsed.base_cmd, "TOGGLE");
        assert_eq!(parsed.slot_opt, None);
        assert_eq!(parsed.mode, RecordingMode::Dictate);

        let parsed = parse_command("STATUS\n");
        assert_eq!(parsed.base_cmd, "STATUS");
        assert_eq!(parsed.mode, RecordingMode::Targeted);
    }

    #[test]
    fn parse_command_preserves_legacy_both_flags_order() {
        let parsed = parse_command("START:DICTATE:BTW\n");
        assert_eq!(parsed.base_cmd, "START");
        assert_eq!(parsed.mode, RecordingMode::DictateBtw);
    }
}
