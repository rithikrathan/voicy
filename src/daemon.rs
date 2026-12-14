use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::comms::ipc::{self, Sockets};
use crate::comms::rain::RainMessage;
use crate::comms::remote::ws_server;
use crate::config;
use crate::host::{output, sink, TargetState};
use crate::stt::{self, audio, preprocess};
use crate::tts;
use crate::utils::sound;

// =============================================================================
// Internal Types
// =============================================================================

enum SttWorkerTask {
    TranscribeChunk {
        samples: Vec<f32>,
        task_id: u64,
    },
    CommitSession {
        is_dictate: bool,
        is_btw: bool,
        target_override: Option<String>,
        task_id: u64,
    },
    ReloadModel {
        model_name: String,
        #[allow(dead_code)]
        model_profile: config::ModelProfile,
        resp_tx: Sender<Result<String, String>>,
    },
}

struct ParsedCommand {
    base_cmd: String,
    slot_opt: Option<u8>,
    is_btw: bool,
    is_dictate: bool,
}

struct RecordingState {
    is_dictate: bool,
    is_btw: bool,
    target_override: Option<String>,
    // <c1:1>
    chunk_forwarder_thread: Option<std::thread::JoinHandle<()>>,
}

// <question:c1> VAD? i thought vad was removed or defered for later?
// <c1:10>
impl RecordingState {
    fn new() -> Self {
        Self {
            is_dictate: false,
            is_btw: false,
            target_override: None,
            chunk_forwarder_thread: None,
        }
    }
}

struct WorkerState {
    tx: Sender<SttWorkerTask>,
    task_counter: Arc<AtomicU64>,
    canceled_task_id: Arc<AtomicU64>,
    is_transcribing: Arc<AtomicBool>,
    is_typing: Arc<AtomicBool>,
}

struct DaemonContext {
    voicy_cfg: config::VoicyConfig,
    active_model_name: String,
    #[allow(dead_code)]
    model_profile: config::ModelProfile,
    dataset_settings: Arc<Mutex<config::DatasetSettings>>,
    active_target: Arc<Mutex<Option<String>>>,
    shared_state: Arc<ws_server::SharedDaemonState>,
    ws_server: ws_server::WsServer,
    tts_manager: Option<Arc<dyn tts::TtsEngine>>,
}

// =============================================================================
// Command Parsing
// =============================================================================

fn parse_command(raw_line: &str) -> ParsedCommand {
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
        is_btw,
        is_dictate,
    }
}

// =============================================================================
// Daemon Initialization
// =============================================================================

fn load_daemon_config(
    custom_model_dir: Option<PathBuf>,
) -> (config::VoicyConfig, String, config::ModelProfile) {
    let voicy_cfg = config::VoicyConfig::load();
    if voicy_cfg.active_model.is_empty() || voicy_cfg.models.is_empty() {
        crate::log_error!(
            "[voicy] Fatal: No STT model configured. Please configure an active model and model profiles in config.toml"
        );
        std::process::exit(1);
    }

    let (model_name, mut model_profile) = match voicy_cfg.get_active_model_profile() {
        Some((name, prof)) => (name, prof),
        None => {
            crate::log_error!(
                "[voicy] Fatal: Active model '{}' is not defined in config.toml.",
                voicy_cfg.active_model
            );
            std::process::exit(1);
        }
    };

    if let Some(dir) = custom_model_dir {
        crate::log_info!(
            "[voicy] Overriding model directory with CLI flag: {}",
            dir.display()
        );
        model_profile.path = dir;
    }

    if let Err(missing) = stt::validate_model_files(&model_profile) {
        crate::log_error!(
            "[voicy] Fatal: Active model '{}' validation failed. Missing files:",
            model_name
        );
        for item in &missing {
            crate::log_error!("  - {}", item);
        }
        std::process::exit(1);
    }

    crate::log_info!("[voicy] Active model selected: '{}'", model_name);
    (voicy_cfg, model_name, model_profile)
}

fn initialize_tts(voicy_cfg: &config::VoicyConfig) -> Option<Arc<dyn tts::TtsEngine>> {
    if voicy_cfg.tts.enabled && voicy_cfg.tts.model_dir.exists() {
        crate::log_info!(
            "[voicy] Initializing local {} TTS engine from {}...",
            voicy_cfg.tts.engine,
            voicy_cfg.tts.model_dir.display()
        );
        match tts::create_engine(&voicy_cfg.tts.engine, &voicy_cfg.tts.model_dir) {
            Ok(mgr) => {
                mgr.set_default_voice(&voicy_cfg.tts.default_voice);
                crate::log_info!(
                    "[voicy] TTS initialized successfully with default voice '{}'!",
                    voicy_cfg.tts.default_voice
                );
                Some(mgr)
            }
            Err(e) => {
                crate::log_warn!("[voicy] Warning: Failed to initialize Phonon TTS: {}", e);
                None
            }
        }
    } else {
        if !voicy_cfg.tts.model_dir.exists() {
            crate::log_info!(
                "[voicy] Phonon TTS model not found at {}. TTS disabled.",
                voicy_cfg.tts.model_dir.display()
            );
        }
        None
    }
}

// =============================================================================
// STT Worker Internals
// =============================================================================

fn transcribe_chunk(
    raw_samples: &[f32],
    audio_settings: &config::AudioSettings,
    task_id: u64,
    stt_engine: &mut Box<dyn stt::SttEngine>,
    is_transcribing: &Arc<AtomicBool>,
    canceled_task_id: &Arc<AtomicU64>,
    session_audio_samples: &mut Vec<f32>,
    session_transcript: &mut Vec<String>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Chunk #{} canceled prior to transcription, skipping.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    let trim_cfg = preprocess::SilenceTrimConfig {
        threshold: audio_settings.silence_threshold,
        frame_ms: audio_settings.frame_ms,
        pad_ms: audio_settings.pad_ms,
        compress_internal: audio_settings.compress_internal,
        max_pause_ms: audio_settings.max_pause_ms,
    };
    let samples = preprocess::process_audio(raw_samples, &trim_cfg);
    if samples.len() < 3200 {
        return;
    }

    session_audio_samples.extend_from_slice(&samples);

    is_transcribing.store(true, Ordering::SeqCst);
    crate::log_info!(
        "[voicy] [worker] Transcribing chunk #{} ({} samples, {:.2}s)...",
        task_id,
        samples.len(),
        samples.len() as f32 / 16000.0
    );

    let transcribe_result = stt_engine.transcribe(&samples);
    is_transcribing.store(false, Ordering::SeqCst);

    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Chunk #{} canceled during transcription, output discarded.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    match transcribe_result {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                crate::log_info!(
                    "[voicy] [worker] Discarded hallucination token: \"{}\"",
                    trimmed
                );
            } else {
                session_transcript.push(trimmed.to_string());
                crate::log_info!("[voicy] [worker] Chunk Result: \"{}\"", trimmed);
            }
        }
        Err(e) => {
            crate::log_error!("[voicy] [worker] Transcription error: {}", e);
        }
    }
}

fn commit_session(
    is_dictate: bool,
    is_btw: bool,
    target_override: Option<String>,
    task_id: u64,
    canceled_task_id: &Arc<AtomicU64>,
    session_transcript: &mut Vec<String>,
    session_audio_samples: &mut Vec<f32>,
    dataset_settings: &Arc<Mutex<config::DatasetSettings>>,
    log_file: Option<PathBuf>,
    active_target: &Arc<Mutex<Option<String>>>,
    is_typing: &Arc<AtomicBool>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Commit task #{} canceled, skipping Enter submission.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    let full_session_text = session_transcript.join(" ");
    let session_samples = std::mem::take(session_audio_samples);
    session_transcript.clear();

    let (audio_enabled, audio_dir, embed_transcript, text_enabled, text_log) = {
        let d = dataset_settings.lock().unwrap();
        (
            d.audio_enabled,
            d.audio_dir.clone(),
            d.embed_transcript,
            d.text_enabled,
            d.log_file.clone(),
        )
    };

    let effective_log: Option<PathBuf> = if text_enabled {
        text_log.or_else(|| log_file.clone())
    } else {
        None
    };

    let effective_target = match target_override.as_deref() {
        Some(t) => Some(t.to_string()),
        None => active_target.lock().ok().and_then(|t| t.clone()),
    };
    let target_str = effective_target.as_deref();

    if !full_session_text.trim().is_empty() {
        let trimmed_session = full_session_text.trim();
        crate::log_info!(
            "[voicy] [worker] Session finished. Broadcasting full transcript ({} chars): \"{}\"",
            trimmed_session.len(),
            trimmed_session
        );

        if audio_enabled && !audio_dir.as_os_str().is_empty() && !session_samples.is_empty() {
            match output::save_audio_sample_with_metadata(
                &session_samples,
                16000,
                trimmed_session,
                &audio_dir,
                embed_transcript,
            ) {
                Ok(saved_path) => {
                    crate::log_info!(
                        "[voicy] [worker] Saved audio dataset sample to: {}",
                        saved_path.display()
                    );
                }
                Err(e) => {
                    crate::log_error!(
                        "[voicy] [worker] Failed to save dataset audio sample: {}",
                        e
                    );
                }
            }
        }

        output::copy_to_clipboard(trimmed_session);

        is_typing.store(true, Ordering::SeqCst);
        output::deliver_text_with_mode(
            trimmed_session,
            is_dictate,
            is_btw,
            true,
            target_str,
            effective_log.as_deref(),
            false,
        );
        is_typing.store(false, Ordering::SeqCst);
    }

    is_typing.store(true, Ordering::SeqCst);
    output::press_enter_key(is_dictate, target_str);
    is_typing.store(false, Ordering::SeqCst);

    sound::play_delivered_sound();
}

fn start_stt_worker(
    #[allow(dead_code)] model_profile: config::ModelProfile,
    audio_settings: config::AudioSettings,
    rx: Receiver<SttWorkerTask>,
    is_transcribing: Arc<AtomicBool>,
    is_typing: Arc<AtomicBool>,
    canceled_task_id: Arc<AtomicU64>,
    active_target: Arc<Mutex<Option<String>>>,
    log_file: Option<PathBuf>,
    dataset_settings: Arc<Mutex<config::DatasetSettings>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        crate::log_info!(
            "[voicy] [worker] Loading Whisper model from {}...",
            model_profile.path.display()
        );
        let mut stt_engine = match stt::create_engine(&model_profile) {
            Ok(engine) => {
                crate::log_info!("[voicy] [worker] STT model loaded successfully!");
                engine
            }
            Err(e) => {
                crate::log_error!("[voicy] [worker] Failed to initialize STT model: {}", e);
                return;
            }
        };

        let mut session_transcript: Vec<String> = Vec::new();
        let mut session_audio_samples: Vec<f32> = Vec::new();

        while let Ok(task) = rx.recv() {
            match task {
                SttWorkerTask::ReloadModel {
                    model_name,
                    model_profile,
                    resp_tx,
                } => {
                    crate::log_info!(
                        "[voicy] [worker] Reloading Whisper model to '{}' from {}...",
                        model_name,
                        model_profile.path.display()
                    );
                    match stt::create_engine(&model_profile) {
                        Ok(engine) => {
                            stt_engine = engine;
                            crate::log_info!(
                                "[voicy] [worker] Whisper model '{}' reloaded successfully!",
                                model_name
                            );
                            let _ = resp_tx.send(Ok(model_name));
                        }
                        Err(e) => {
                            crate::log_error!(
                                "[voicy] [worker] Failed to reload Whisper model '{}': {}",
                                model_name, e
                            );
                            let _ = resp_tx.send(Err(e.to_string()));
                        }
                    }
                }

                SttWorkerTask::TranscribeChunk {
                    samples: raw_samples,
                    task_id,
                } => {
                    transcribe_chunk(
                        &raw_samples,
                        &audio_settings,
                        task_id,
                        &mut stt_engine,
                        &is_transcribing,
                        &canceled_task_id,
                        &mut session_audio_samples,
                        &mut session_transcript,
                    );
                }

                SttWorkerTask::CommitSession {
                    is_dictate,
                    is_btw,
                    target_override,
                    task_id,
                } => {
                    commit_session(
                        is_dictate,
                        is_btw,
                        target_override,
                        task_id,
                        &canceled_task_id,
                        &mut session_transcript,
                        &mut session_audio_samples,
                        &dataset_settings,
                        log_file.clone(),
                        &active_target,
                        &is_typing,
                    );
                }
            }
        }
    })
}

// =============================================================================
// Recording Management
// =============================================================================

fn start_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        let _ = stream.write_all(b"already_recording\n");
        return;
    }

    crate::log_info!(
        "[voicy] Start live dictation recording (dictate={}, btw={}, target={:?})...",
        recording_state.is_dictate, recording_state.is_btw, recording_state.target_override
    );
    if let Some(ref tts) = tts_manager {
        tts.pause_playback();
    }
    sink::pause_media();

    let (chunk_tx, chunk_rx) = mpsc::channel::<Vec<f32>>();
    match recorder.start_streaming(chunk_tx) {
        Ok(_) => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                sound::play_start_sound();
            });

            let tx_worker = worker.tx.clone();
            let tc = Arc::clone(&worker.task_counter);

            // <c1:9>
            recording_state.chunk_forwarder_thread = Some(std::thread::spawn(move || {
                while let Ok(chunk) = chunk_rx.recv() {
                    let tid = tc.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = tx_worker.send(SttWorkerTask::TranscribeChunk {
                        samples: chunk,
                        task_id: tid,
                    });
                }
            }));

            let _ = stream.write_all(b"recording\n");
        }
        Err(e) => {
            sink::resume_media();
            if let Some(ref tts) = tts_manager {
                tts.resume_playback();
            }
            crate::log_error!("[voicy] Failed to start recording: {}", e);
            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
        }
    }
}

fn stop_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        crate::log_info!("[voicy] Stop live dictation. Draining speech pipeline...");
        let _samples = recorder.stop();
        sink::resume_media();
        if let Some(ref tts) = tts_manager {
            tts.resume_playback();
        }

        // <c1:3>
        if let Some(h) = recording_state.chunk_forwarder_thread.take() {
            let _ = h.join();
        }

        let tid = worker.task_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = worker.tx.send(SttWorkerTask::CommitSession {
            is_dictate: recording_state.is_dictate,
            is_btw: recording_state.is_btw,
            target_override: recording_state.target_override.take(),
            task_id: tid,
        });

        let _ = stream.write_all(b"queued\n");
    } else {
        let _ = stream.write_all(b"idle\n");
    }
}

fn cancel_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        recorder.cancel();
        sink::resume_media();
        if let Some(ref tts) = tts_manager {
            tts.resume_playback();
        }
        // <c1:3>
        if let Some(h) = recording_state.chunk_forwarder_thread.take() {
            let _ = h.join();
        }
        let current_tid = worker.task_counter.load(Ordering::SeqCst);
        worker.canceled_task_id.store(current_tid, Ordering::SeqCst);
        crate::log_info!("[voicy] [cancel] Top of stack: Active recording canceled and discarded.");
        let _ = stream.write_all(b"canceled_recording\n");
    } else if worker.is_transcribing.load(Ordering::SeqCst) {
        let current_tid = worker.task_counter.load(Ordering::SeqCst);
        worker.canceled_task_id.store(current_tid, Ordering::SeqCst);
        crate::log_info!(
            "[voicy] [cancel] In-flight transcription task #{} marked canceled and output suppressed.",
            current_tid
        );
        let _ = stream.write_all(b"canceled_transcription\n");
    } else {
        let _ = stream.write_all(b"idle\n");
    }
}

// <question:19> could you explain this function
fn resolve_recording_slot(
    slot_opt: Option<u8>,
    stream: &mut std::os::unix::net::UnixStream,
) -> Option<Option<String>> {
    if let Some(slot) = slot_opt {
        let state = TargetState::load();
        if state.get_slot(slot).is_none() {
            let msg = format!("There are no targets attached to target {}.", slot);
            crate::log_info!("[voicy] {}", msg);
            sound::play_rejected_sound();
            let _ = stream.write_all(format!("error: {}\n", msg).as_bytes());
            let _ = stream.flush();
            return None;
        }
        Some(state.get_slot(slot).cloned())
    } else {
        Some(None)
    }
}

// =============================================================================
// Command Handlers
// =============================================================================

fn handle_target_command(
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
            let mut lock = ctx.active_target.lock().unwrap();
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
        let mut lock = ctx.active_target.lock().unwrap();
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
            let lock = ctx.active_target.lock().unwrap();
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

fn handle_recording_command(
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

            recording_state.is_dictate = parsed.is_dictate;
            recording_state.is_btw = parsed.is_btw;
            start_recording(recorder, recording_state, worker, &ctx.tts_manager, stream);
            let _ = stream.flush();
        }

        "STOP" => {
            stop_recording(recorder, recording_state, worker, &ctx.tts_manager, stream);
            let _ = stream.flush();
        }

        "TOGGLE" => {
            if recorder.is_recording() {
                stop_recording(recorder, recording_state, worker, &ctx.tts_manager, stream);
            } else {
                if let Some(target) = resolve_recording_slot(parsed.slot_opt, stream) {
                    recording_state.target_override = target;
                } else {
                    return;
                }

                recording_state.is_dictate = parsed.is_dictate;
                recording_state.is_btw = parsed.is_btw;
                start_recording(recorder, recording_state, worker, &ctx.tts_manager, stream);
            }
            let _ = stream.flush();
        }

        "CANCEL" => {
            cancel_recording(recorder, recording_state, worker, &ctx.tts_manager, stream);
            let _ = stream.flush();
        }

        _ => {}
    }
}

fn get_daemon_status(
    recorder: &audio::AudioRecorder,
    worker: &WorkerState,
    ctx: &DaemonContext,
) -> &'static str {
    let client_state = if ctx.shared_state.client_mode_enabled.load(Ordering::SeqCst)
        && ctx.shared_state.client_connected.load(Ordering::SeqCst)
    {
        ctx.shared_state
            .client_active_state
            .lock()
            .ok()
            .map(|s| s.clone())
            .unwrap_or_else(|| "idle".to_string())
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
    } else if ctx
        .tts_manager
        .as_ref()
        .map(|t| t.is_speaking())
        .unwrap_or(false)
    {
        "speaking"
    } else {
        "idle"
    }
}

fn handle_status_command(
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
        } else if ctx
            .tts_manager
            .as_ref()
            .map(|t| t.is_speaking())
            .unwrap_or(false)
        {
            "speaking"
        } else {
            "idle"
        };

        let target_lock = ctx.active_target.lock().ok();
        let target_val = target_lock.as_deref().and_then(|t| t.clone());
        let is_speaking = ctx
            .tts_manager
            .as_ref()
            .map(|t| t.is_speaking())
            .unwrap_or(false);
        let current_voice = ctx
            .tts_manager
            .as_ref()
            .map(|t| t.get_current_voice())
            .unwrap_or_else(|| ctx.voicy_cfg.tts.default_voice.clone());

        let target_state = TargetState::load();

        let d = ctx.dataset_settings.lock().unwrap();
        let status_obj = serde_json::json!({
            "state": state,
            "target": target_val,
            "slots": target_state.slots,
            "is_dictate": recording_state.is_dictate,
            "is_btw": recording_state.is_btw,
            "whisper_model": ctx.active_model_name,
            "tts_model": ctx.voicy_cfg.tts.engine,
            "tts_enabled": ctx.tts_manager.is_some(),
            "tts_speaking": is_speaking,
            "voice": current_voice,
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

fn handle_calibrate_command(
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

fn handle_client_command(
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

fn handle_tts_command(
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
        }

        let (text_to_speak, voice_opt, volume_opt) =
            if let Ok(parsed) = serde_json::from_str::<SpeakPayload>(json_str) {
                (parsed.text, parsed.voice, parsed.volume)
            } else {
                (json_str.to_string(), None, None)
            };

        let should_route_to_phone = ctx.shared_state.route_tts_to_phone.load(Ordering::SeqCst)
            && ctx.shared_state.client_connected.load(Ordering::SeqCst);

        if should_route_to_phone {
            ctx.ws_server
                .broadcast(&ws_server::DaemonOutMessage::TtsPrompt {
                    text: text_to_speak,
                });
            let _ = stream.write_all(b"ok\n");
        } else if let Some(ref tts) = ctx.tts_manager {
            tts.enqueue_speech(text_to_speak, voice_opt, volume_opt);
            let _ = stream.write_all(b"ok\n");
        } else {
            let _ = stream.write_all(b"ok\n");
        }
        let _ = stream.flush();
        return;
    }

    match cmd.as_str() {
        "STOP_TTS" => {
            if let Some(ref tts) = ctx.tts_manager {
                tts.stop_current();
            }
            let _ = stream.write_all(b"ok\n");
        }
        "TTS_CLEAR_AND_STOP" => {
            if let Some(ref tts) = ctx.tts_manager {
                tts.queue_free();
            }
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

fn handle_model_command(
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

fn handle_dataset_command(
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

fn get_voice_catalog_formatted() -> String {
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

// =============================================================================
// Main Daemon Entry Point
// =============================================================================

pub fn run_daemon(
    custom_model_dir: Option<PathBuf>,
    socket_path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    // <c1:1>
    crate::log_info!("[voicy] Starting daemon with chunked STT & live dictation router...");

    // 1. Load Configuration, config.toml
    let (voicy_cfg, active_model_name, model_profile) = load_daemon_config(custom_model_dir);
    let dataset_settings = Arc::new(Mutex::new(voicy_cfg.dataset.clone()));

    // 2. Worker Channel & State
    let (tx, rx): (Sender<SttWorkerTask>, Receiver<SttWorkerTask>) = mpsc::channel();
    let is_transcribing = Arc::new(AtomicBool::new(false));
    let is_typing = Arc::new(AtomicBool::new(false));
    let task_counter = Arc::new(AtomicU64::new(0));
    let canceled_task_id = Arc::new(AtomicU64::new(0));

    let worker = WorkerState {
        tx: tx.clone(),
        task_counter: Arc::clone(&task_counter),
        canceled_task_id: Arc::clone(&canceled_task_id),
        is_transcribing: Arc::clone(&is_transcribing),
        is_typing: Arc::clone(&is_typing),
    };

    let initial_target_state = TargetState::load();
    let active_target = Arc::new(Mutex::new(initial_target_state.target));

    let shared_state = Arc::new(ws_server::SharedDaemonState {
        client_mode_enabled: AtomicBool::new(false),
        client_connected: AtomicBool::new(false),
        route_tts_to_phone: AtomicBool::new(false),
        client_active_state: Mutex::new("idle".to_string()),
        input_lock: Mutex::new(()),
        active_target: Arc::clone(&active_target),
        is_typing: Arc::clone(&is_typing),
        log_file: voicy_cfg.dataset.log_file.clone(),
        socket_path: socket_path.clone(),
    });

    let ws_port = voicy_cfg.ws_port;
    let ws_server_instance = ws_server::WsServer::new(Arc::clone(&shared_state));
    if let Err(e) = ws_server_instance.start(ws_port) {
        crate::log_warn!(
            "[voicy] Warning: Failed to start WebSocket server on port {}: {}",
            ws_port, e
        );
    }

    let log_file = voicy_cfg.dataset.log_file.clone();
    let _worker_handle = start_stt_worker(
        model_profile.clone(),
        voicy_cfg.audio.clone(),
        rx,
        Arc::clone(&is_transcribing),
        Arc::clone(&is_typing),
        Arc::clone(&canceled_task_id),
        Arc::clone(&active_target),
        log_file,
        Arc::clone(&dataset_settings),
    );

    crate::log_info!("[voicy] Initializing audio recorder with arithmetic chunker...");
    let mut recorder = audio::AudioRecorder::new(voicy_cfg.audio.silence_threshold)?;

    // 4. Initialize TTS Engine
    let tts_manager = initialize_tts(&voicy_cfg);

    let listener = ipc::connect_or_clean(&socket_path)?;
    crate::log_info!(
        "[voicy] Control socket listening on: {}",
        socket_path.display()
    );

    let sock_for_cleanup = socket_path.clone();
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();

    ctrlc::set_handler(move || {
        crate::log_info!("\n[voicy] Received termination signal. Cleaning up...");
        sink::resume_media();
        let _ = std::fs::remove_file(&sock_for_cleanup);
        r.store(false, Ordering::SeqCst);
        std::process::exit(0);
    })?;

    listener.set_nonblocking(false)?;

    let mut recording_state = RecordingState::new();
    let mut ctx = DaemonContext {
        voicy_cfg,
        active_model_name,
        model_profile,
        dataset_settings,
        active_target,
        shared_state,
        ws_server: ws_server_instance,
        tts_manager,
    };

    for stream in listener.incoming() {
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                crate::log_warn!("[voicy] Incoming connection error: {}", e);
                continue;
            }
        };

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            continue;
        }
        drop(reader);

        if line.trim() == "LOG_STREAM" {
            let rx = crate::utils::logger::subscribe();
            std::thread::spawn(move || {
                for message in rx {
                    if stream.write_all(message.as_bytes()).is_err()
                        || stream.write_all(b"\n").is_err()
                        || stream.flush().is_err()
                    {
                        break;
                    }
                }
            });
            continue;
        }

        let parsed = parse_command(&line);
        let base_cmd = parsed.base_cmd.as_str();

        if base_cmd.starts_with("TARGET") {
            handle_target_command(&parsed, &mut ctx, &mut stream);
            continue;
        }

        if matches!(base_cmd, "START" | "STOP" | "TOGGLE" | "CANCEL") {
            handle_recording_command(
                &parsed,
                &mut recorder,
                &mut recording_state,
                &worker,
                &ctx,
                &mut stream,
            );
            continue;
        }

        if matches!(base_cmd, "STATUS" | "STATUS_FULL") {
            handle_status_command(
                &parsed,
                &recorder,
                &recording_state,
                &worker,
                &ctx,
                &mut stream,
            );
            continue;
        }

        if base_cmd.starts_with("CLIENT:") {
            handle_client_command(&parsed, &ctx, &mut stream);
            continue;
        }

        if base_cmd.starts_with("SPEAK:")
            || matches!(base_cmd, "STOP_TTS" | "TTS_CLEAR_AND_STOP" | "LIST_VOICES")
        {
            handle_tts_command(&parsed, &ctx, &mut stream);
            continue;
        }

        if base_cmd == "MODEL" || base_cmd.starts_with("MODEL:") {
            handle_model_command(&parsed, &mut ctx, &worker, &mut stream);
            continue;
        }

        if base_cmd.starts_with("DATASET:") {
            handle_dataset_command(&parsed, &mut ctx, &mut stream);
            continue;
        }

        if base_cmd == "CALIBRATE" || base_cmd.starts_with("CALIBRATE:") {
            handle_calibrate_command(&parsed, &recorder, &mut ctx, &mut stream);
            continue;
        }

        crate::log_warn!("[voicy] Unknown command received: {}", base_cmd);
        let _ = stream.write_all(b"unknown command\n");
        let _ = stream.flush();
    }

    sink::force_resume_media();
    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}
