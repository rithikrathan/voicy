use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::client::ipc;
use crate::client::local::{broadcaster, output, sink, TargetState};
use crate::client::remote::ws_server;
use crate::client::RAIN::rain::RainBroadcaster;
use crate::config;
use crate::stt::{self, audio, preprocess};
use crate::tts;
use crate::utils::{sound, usage};

const SHARE_VOICES_JSON_PATH: &str = ".local/share/voicy/assets/voices.json";
const LOCAL_VOICES_JSON_PATH: &str = "assets/voices.json";
const WS_PORT: u16 = 9099; // make this configurable

// speech to text worker
enum SttWorkerTask {
    TranscribeChunk {
        samples: Vec<f32>,
        is_dictate: bool,
        is_btw: bool,
        target_override: Option<String>,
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
        model_profile: config::ModelProfile,
        resp_tx: Sender<Result<String, String>>,
    },
}

// speech to text worker thread
fn start_stt_worker(
    model_profile: config::ModelProfile,
    audio_settings: config::AudioSettings,
    rx: Receiver<SttWorkerTask>,
    is_transcribing: Arc<AtomicBool>,
    is_typing: Arc<AtomicBool>,
    canceled_task_id: Arc<AtomicU64>,
    active_target: Arc<Mutex<Option<String>>>,
    broadcaster: broadcaster::EventBroadcaster,
    log_file: Option<PathBuf>,
    dataset_settings: Arc<Mutex<config::DatasetSettings>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        println!(
            "[voicy] [worker] Loading Whisper model from {}...",
            model_profile.path.display()
        );
        let mut stt_engine = match stt::create_engine(&model_profile) {
            Ok(engine) => {
                println!("[voicy] [worker] STT model loaded successfully!");
                engine
            }
            Err(e) => {
                eprintln!("[voicy] [worker] Failed to initialize STT model: {}", e);
                return;
            }
        };

        // transcript for the whole recording session
        let mut session_transcript: Vec<String> = Vec::new();
        // audio of the whole recording session
        let mut session_audio_samples: Vec<f32> = Vec::new();

        while let Ok(task) = rx.recv() {
            match task {
                SttWorkerTask::ReloadModel {
                    model_name,
                    model_profile,
                    resp_tx,
                } => {
                    println!(
                        "[voicy] [worker] Reloading Whisper model to '{}' from {}...",
                        model_name,
                        model_profile.path.display()
                    );
                    match stt::create_engine(&model_profile) {
                        Ok(engine) => {
                            stt_engine = engine;
                            println!(
                                "[voicy] [worker] Whisper model '{}' reloaded successfully!",
                                model_name
                            );
                            let _ = resp_tx.send(Ok(model_name));
                        }
                        Err(e) => {
                            eprintln!(
                                "[voicy] [worker] Failed to reload Whisper model '{}': {}",
                                model_name, e
                            );
                            let _ = resp_tx.send(Err(e.to_string()));
                        }
                    }
                }

                SttWorkerTask::TranscribeChunk {
                    samples: raw_samples,
                    is_dictate,
                    is_btw,
                    target_override,
                    task_id,
                } => {
                    // Cancellation check
                    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
                        println!(
                            "[voicy] [worker] Chunk #{} canceled prior to transcription, skipping.",
                            task_id
                        );
                        session_transcript.clear();
                        session_audio_samples.clear();
                        continue;
                    }

                    // preprocess audio with loaded config settings
                    let trim_cfg = preprocess::SilenceTrimConfig {
                        threshold: audio_settings.silence_threshold,
                        frame_ms: audio_settings.frame_ms,
                        pad_ms: audio_settings.pad_ms,
                        compress_internal: audio_settings.compress_internal,
                        max_pause_ms: audio_settings.max_pause_ms,
                    };
                    let samples = preprocess::process_audio_with_config(&raw_samples, &trim_cfg);
                    if samples.len() < 3200 {
                        continue;
                    }

                    // Accumulate audio samples for dataset collection
                    session_audio_samples.extend_from_slice(&samples);

                    is_transcribing.store(true, Ordering::SeqCst);
                    println!(
                        "[voicy] [worker] Transcribing chunk #{} ({} samples, {:.2}s)...",
                        task_id,
                        samples.len(),
                        samples.len() as f32 / 16000.0
                    );

                    let transcribe_result = stt_engine.transcribe(&samples);
                    is_transcribing.store(false, Ordering::SeqCst);

                    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
                        println!(
                            "[voicy] [worker] Chunk #{} canceled during transcription, output discarded.",
                            task_id
                        );
                        session_transcript.clear();
                        session_audio_samples.clear();
                        continue;
                    }

                    match transcribe_result {
                        Ok(text) => {
                            let trimmed = text.trim();
                            if trimmed.is_empty() {
                                println!(
                                    "[voicy] [worker] Discarded hallucination token: \"{}\"",
                                    trimmed
                                );
                            } else {
                                let is_first = session_transcript.is_empty();
                                session_transcript.push(trimmed.to_string());
                                let formatted_text = format!("{} ", trimmed);
                                println!("[voicy] [worker] Chunk Result: \"{}\"", trimmed);

                                if !is_btw {
                                    let effective_target = match target_override.as_deref() {
                                        Some(t) => Some(t.to_string()),
                                        None => active_target.lock().ok().and_then(|t| t.clone()),
                                    };
                                    let target_str = effective_target.as_deref();

                                    let (text_enabled, text_log) = {
                                        let d = dataset_settings.lock().unwrap();
                                        (d.text_enabled, d.log_file.clone())
                                    };
                                    let effective_log: Option<PathBuf> = if text_enabled {
                                        text_log.or_else(|| log_file.clone())
                                    } else {
                                        None
                                    };

                                    is_typing.store(true, Ordering::SeqCst);
                                    output::deliver_text(
                                        &formatted_text,
                                        is_dictate,
                                        target_str,
                                        effective_log.as_deref(),
                                        is_first,
                                        false,
                                    );
                                    is_typing.store(false, Ordering::SeqCst);
                                }
                            }
                        }
                        Err(e) => {
                            eprintln!("[voicy] [worker] Transcription error: {}", e);
                        }
                    }
                }

                SttWorkerTask::CommitSession {
                    is_dictate,
                    is_btw,
                    target_override,
                    task_id,
                } => {
                    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
                        println!(
                            "[voicy] [worker] Commit task #{} canceled, skipping Enter submission.",
                            task_id
                        );
                        session_transcript.clear();
                        session_audio_samples.clear();
                        continue;
                    }

                    let full_session_text = session_transcript.join(" ");
                    let session_samples = std::mem::take(&mut session_audio_samples);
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
                        println!(
                            "[voicy] [worker] Session finished. Broadcasting full transcript ({} chars): \"{}\"",
                            trimmed_session.len(),
                            trimmed_session
                        );

                        // Save audio dataset sample if audio_enabled
                        if audio_enabled && !audio_dir.as_os_str().is_empty() && !session_samples.is_empty() {
                            match output::save_audio_sample_with_metadata(
                                &session_samples,
                                16000,
                                trimmed_session,
                                &audio_dir,
                                embed_transcript,
                            ) {
                                Ok(saved_path) => {
                                    println!(
                                        "[voicy] [worker] Saved audio dataset sample to: {}",
                                        saved_path.display()
                                    );
                                }
                                Err(e) => {
                                    eprintln!(
                                        "[voicy] [worker] Failed to save dataset audio sample: {}",
                                        e
                                    );
                                }
                            }
                        }

                        // Broadcast full accumulated session to socket
                        broadcaster.broadcast_transcription(trimmed_session);
                        // Copy full accumulated session to clipboard
                        output::copy_to_clipboard(trimmed_session);

                        // If in BTW mode, deliver the formatted /btw message before pressing enter
                        if is_btw {
                            is_typing.store(true, Ordering::SeqCst);
                            output::deliver_text_with_mode(
                                trimmed_session,
                                is_dictate,
                                true,
                                true,
                                target_str,
                                effective_log.as_deref(),
                                false,
                            );
                            is_typing.store(false, Ordering::SeqCst);
                        }
                    }

                    // Press Enter on target window / tmux pane
                    is_typing.store(true, Ordering::SeqCst);
                    output::press_enter_key(is_dictate, target_str);
                    is_typing.store(false, Ordering::SeqCst);

                    // Play delivered sound cue once on session completion
                    sound::play_delivered_sound();
                }
            }
        }
    })
}

pub fn run_daemon(
    custom_model_dir: Option<PathBuf>,
    socket_path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("[voicy] Starting daemon with streaming VAD & live dictation router...");

    // 1. Load Configuration, config.toml
    let mut voicy_cfg = config::VoicyConfig::load();
    if voicy_cfg.active_model.is_empty() || voicy_cfg.models.is_empty() {
        eprintln!(
            "[voicy] Fatal: No STT model configured. Please configure an active model and model profiles in config.toml"
        );
        std::process::exit(1);
    }
    let (model_name, mut model_profile) = match voicy_cfg.get_active_model_profile() {
        Some((name, prof)) => (name, prof),
        None => {
            eprintln!(
                "[voicy] Fatal: Active model '{}' is not defined in config.toml.",
                voicy_cfg.active_model
            );
            std::process::exit(1);
        }
    };
    if let Some(dir) = custom_model_dir {
        println!(
            "[voicy] Overriding model directory with CLI flag: {}",
            dir.display()
        );
        model_profile.path = dir;
    }

    // Startup validation: strictly verify model files and exit immediately if missing
    if let Err(missing) = stt::validate_model_files(&model_profile) {
        eprintln!(
            "[voicy] Fatal: Active model '{}' validation failed. Missing files:",
            model_name
        );
        for item in &missing {
            eprintln!("  - {}", item);
        }
        std::process::exit(1);
    }

    println!("[voicy] Active model selected: '{}'", model_name);
    let mut active_model_name = model_name.clone();
    let dataset_settings = Arc::new(Mutex::new(voicy_cfg.dataset.clone()));

    // 2. Initialize Broadcaster Socket
    let broadcaster_socket = broadcaster::get_events_socket_path();
    let event_broadcaster = broadcaster::EventBroadcaster::new(&broadcaster_socket);
    if let Err(e) = event_broadcaster.start() {
        eprintln!("[voicy] Warning: Failed to start event broadcaster: {}", e);
    }

    // Initialize RAIN dedicated socket
    let rain_broadcaster = Arc::new(RainBroadcaster::new());
    if let Err(e) = rain_broadcaster.start() {
        eprintln!("[voicy] Warning: Failed to start RAIN broadcaster: {}", e);
    }

    // 3. Worker Channel & State
    let (tx, rx): (Sender<SttWorkerTask>, Receiver<SttWorkerTask>) = mpsc::channel();
    let is_transcribing = Arc::new(AtomicBool::new(false));
    let is_typing = Arc::new(AtomicBool::new(false));
    let task_counter = Arc::new(AtomicU64::new(0));
    let canceled_task_id = Arc::new(AtomicU64::new(0));
    // Targets persist in XDG_RUNTIME_DIR across daemon restarts, but clear on PC reboot (tmpfs)
    let initial_target_state = TargetState::load();
    let active_target = Arc::new(Mutex::new(initial_target_state.target));

    let shared_state = Arc::new(ws_server::SharedDaemonState {
        // I wnat this to be false, but make default value for this configurable,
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

    let ws_server_instance = ws_server::WsServer::new(Arc::clone(&shared_state));
    if let Err(e) = ws_server_instance.start(WS_PORT) {
        eprintln!(
            "[voicy] Warning: Failed to start WebSocket server on port {}: {}",
            WS_PORT, e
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
        event_broadcaster.clone(),
        log_file,
        Arc::clone(&dataset_settings),
    );

    println!("[voicy] Initializing audio recorder with arithmetic chunker...");
    let mut recorder = audio::AudioRecorder::new(voicy_cfg.audio.silence_threshold)?;

    // 4. Initialize TTS Engine (if enabled)
    let tts_manager: Option<Arc<dyn tts::TtsEngine>> =
        if voicy_cfg.tts.enabled && voicy_cfg.tts.model_dir.exists() {
            println!(
                "[voicy] Initializing local {} TTS engine from {}...",
                voicy_cfg.tts.engine,
                voicy_cfg.tts.model_dir.display()
            );
            match tts::create_engine(&voicy_cfg.tts.engine, &voicy_cfg.tts.model_dir) {
                Ok(mgr) => {
                    mgr.set_default_voice(&voicy_cfg.tts.default_voice);
                    println!(
                        "[voicy] TTS initialized successfully with default voice '{}'!",
                        voicy_cfg.tts.default_voice
                    );
                    Some(mgr)
                }
                Err(e) => {
                    eprintln!("[voicy] Warning: Failed to initialize Phonon TTS: {}", e);
                    None
                }
            }
        } else {
            if !voicy_cfg.tts.model_dir.exists() {
                println!(
                    "[voicy] Phonon TTS model not found at {}. TTS disabled.",
                    voicy_cfg.tts.model_dir.display()
                );
            }
            None
        };

    let listener = ipc::connect_or_clean(&socket_path)?;
    println!(
        "[voicy] Control socket listening on: {}",
        socket_path.display()
    );

    let sock_for_cleanup = socket_path.clone();
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();

    ctrlc::set_handler(move || {
        println!("\n[voicy] Received termination signal. Cleaning up...");
        sink::resume_media();
        let _ = std::fs::remove_file(&sock_for_cleanup);
        r.store(false, Ordering::SeqCst);
        std::process::exit(0);
    })?;

    listener.set_nonblocking(false)?;

    let mut active_recording_is_dictate = false;
    let mut active_recording_is_btw = false;
    let mut active_recording_target: Option<String> = None;
    let mut vad_forwarder_thread: Option<std::thread::JoinHandle<()>> = None;

    for stream in listener.incoming() {
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[voicy] Incoming connection error: {}", e);
                continue;
            }
        };

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            continue;
        }

        let command = line.trim();
        let mut slot_opt: Option<u8> = None;
        let mut clean_cmd = command.to_string();

        if let Some(pos) = clean_cmd.rfind(":SLOT:") {
            let slot_str = &clean_cmd[pos + 6..];
            if let Ok(s) = slot_str.parse::<u8>() {
                slot_opt = Some(s);
            }
            clean_cmd.truncate(pos);
        }

        let is_btw_cmd = clean_cmd.ends_with(":BTW");
        if is_btw_cmd {
            clean_cmd.truncate(clean_cmd.len() - 4);
        }
        let is_dictate_cmd = clean_cmd.ends_with(":DICTATE");
        if is_dictate_cmd {
            clean_cmd.truncate(clean_cmd.len() - 8);
        }
        let base_cmd = clean_cmd.as_str();

        if base_cmd == "TARGET:RAIN" {
            println!("[voicy] [RAIN] Rain target signal received! Sending greeting across RAIN socket.");
            rain_broadcaster.send_greeting();
            let _ = stream.write_all(b"{\"hala rain!\"}\n");
            let _ = stream.flush();
            continue;
        }

        if base_cmd == "TARGET:CLR_ALL" {
            let mut state = TargetState::load();
            state.clear_all();
            {
                let mut lock = active_target.lock().unwrap();
                *lock = None;
            }
            ws_server_instance.broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                target: None,
                is_btw: false,
            });
            println!("[voicy] All targets cleared (primary and slots). Defaulting to dictation fallback.");
            let _ = stream.write_all(
                b"All targets cleared (primary and slots). Defaulting to dictation fallback.\n",
            );
            let _ = stream.flush();
            continue;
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
            continue;
        }

        if base_cmd.starts_with("TARGET") {
            let mut state = TargetState::load();
            let mut parts = base_cmd.splitn(2, ':');
            let _ = parts.next();
            if let Some(new_target) = parts.next() {
                let trimmed = new_target.trim();
                let mut lock = active_target.lock().unwrap();
                if let Some(slot) = slot_opt {
                    if trimmed == "none" || trimmed.is_empty() {
                        state.set_slot(slot, None);
                        let _ =
                            stream.write_all(format!("Target slot {} cleared.\n", slot).as_bytes());
                    } else {
                        state.set_slot(slot, Some(trimmed));
                        let _ = stream.write_all(
                            format!("Target slot {} set to: '{}'\n", slot, trimmed).as_bytes(),
                        );
                    }
                } else {
                    if trimmed == "none" || trimmed.is_empty() {
                        *lock = None;
                        state.set_primary(None);
                        println!(
                            "[voicy] Active target cleared (null). Defaulting to dictation fallback."
                        );
                        ws_server_instance.broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                            target: None,
                            is_btw: false,
                        });
                        let _ = stream.write_all(
                            b"Target cleared (null). Defaulting to dictation fallback.\n",
                        );
                    } else {
                        *lock = Some(trimmed.to_string());
                        state.set_primary(Some(trimmed));
                        println!("[voicy] Active target set to: '{}'", trimmed);
                        ws_server_instance.broadcast(&ws_server::DaemonOutMessage::StatusUpdate {
                            target: Some(trimmed.to_string()),
                            is_btw: false,
                        });
                        let _ = stream
                            .write_all(format!("Active target set to: '{}'\n", trimmed).as_bytes());
                    }
                }
            } else {
                if let Some(slot) = slot_opt {
                    match state.get_slot(slot) {
                        Some(t) => {
                            let _ = stream
                                .write_all(format!("Target slot {}: {}\n", slot, t).as_bytes());
                        }
                        None => {
                            let _ = stream
                                .write_all(format!("Target slot {}: none\n", slot).as_bytes());
                        }
                    }
                } else {
                    let lock = active_target.lock().unwrap();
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
            continue;
        }

        match base_cmd {
            "START" => {
                if let Some(slot) = slot_opt {
                    let state = TargetState::load();
                    if state.get_slot(slot).is_none() {
                        let msg = format!("There are no targets attached to target {}.", slot);
                        println!("[voicy] {}", msg);
                        sound::play_rejected_sound();
                        let _ = stream.write_all(format!("error: {}\n", msg).as_bytes());
                        let _ = stream.flush();
                        continue;
                    }
                    active_recording_target = state.get_slot(slot).cloned();
                } else {
                    active_recording_target = None;
                }

                if recorder.is_recording() {
                    let _ = stream.write_all(b"already_recording\n");
                } else {
                    active_recording_is_dictate = is_dictate_cmd;
                    active_recording_is_btw = is_btw_cmd;
                    println!(
                        "[voicy] Start live dictation recording (dictate={}, btw={}, target={:?})...",
                        active_recording_is_dictate, active_recording_is_btw, active_recording_target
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

                            let tx_worker = tx.clone();
                            let tc = Arc::clone(&task_counter);
                            let dictate_mode = active_recording_is_dictate;
                            let btw_mode = active_recording_is_btw;
                            let target_override = active_recording_target.clone();

                            vad_forwarder_thread = Some(std::thread::spawn(move || {
                                while let Ok(chunk) = chunk_rx.recv() {
                                    let tid = tc.fetch_add(1, Ordering::SeqCst) + 1;
                                    let _ = tx_worker.send(SttWorkerTask::TranscribeChunk {
                                        samples: chunk,
                                        is_dictate: dictate_mode,
                                        is_btw: btw_mode,
                                        target_override: target_override.clone(),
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
                            eprintln!("[voicy] Failed to start recording: {}", e);
                            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                        }
                    }
                }
                let _ = stream.flush();
            }

            "STOP" => {
                if recorder.is_recording() {
                    println!("[voicy] Stop live dictation. Draining speech pipeline...");
                    let _samples = recorder.stop();
                    sink::resume_media();
                    if let Some(ref tts) = tts_manager {
                        tts.resume_playback();
                    }

                    if let Some(h) = vad_forwarder_thread.take() {
                        let _ = h.join();
                    }

                    // Enqueue final commit task
                    let tid = task_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = tx.send(SttWorkerTask::CommitSession {
                        is_dictate: active_recording_is_dictate,
                        is_btw: active_recording_is_btw,
                        target_override: active_recording_target.take(),
                        task_id: tid,
                    });

                    let _ = stream.write_all(b"queued\n");
                    let _ = stream.flush();
                } else {
                    let _ = stream.write_all(b"idle\n");
                    let _ = stream.flush();
                }
            }

            "TOGGLE" => {
                if recorder.is_recording() {
                    println!("[voicy] Stop live dictation (toggle). Draining speech pipeline...");
                    let _samples = recorder.stop();
                    sink::resume_media();
                    if let Some(ref tts) = tts_manager {
                        tts.resume_playback();
                    }

                    if let Some(h) = vad_forwarder_thread.take() {
                        let _ = h.join();
                    }

                    let tid = task_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = tx.send(SttWorkerTask::CommitSession {
                        is_dictate: active_recording_is_dictate,
                        is_btw: active_recording_is_btw,
                        target_override: active_recording_target.take(),
                        task_id: tid,
                    });

                    let _ = stream.write_all(b"queued\n");
                    let _ = stream.flush();
                } else {
                    if let Some(slot) = slot_opt {
                        let state = TargetState::load();
                        if state.get_slot(slot).is_none() {
                            let msg = format!("There are no targets attached to target {}.", slot);
                            println!("[voicy] {}", msg);
                            sound::play_rejected_sound();
                            let _ = stream.write_all(format!("error: {}\n", msg).as_bytes());
                            let _ = stream.flush();
                            continue;
                        }
                        active_recording_target = state.get_slot(slot).cloned();
                    } else {
                        active_recording_target = None;
                    }

                    active_recording_is_dictate = is_dictate_cmd;
                    active_recording_is_btw = is_btw_cmd;
                    println!(
                        "[voicy] Start live dictation (toggle, dictate={}, btw={}, target={:?}).",
                        active_recording_is_dictate,
                        active_recording_is_btw,
                        active_recording_target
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

                            let tx_worker = tx.clone();
                            let tc = Arc::clone(&task_counter);
                            let dictate_mode = active_recording_is_dictate;
                            let btw_mode = active_recording_is_btw;
                            let target_override = active_recording_target.clone();

                            vad_forwarder_thread = Some(std::thread::spawn(move || {
                                while let Ok(chunk) = chunk_rx.recv() {
                                    let tid = tc.fetch_add(1, Ordering::SeqCst) + 1;
                                    let _ = tx_worker.send(SttWorkerTask::TranscribeChunk {
                                        samples: chunk,
                                        is_dictate: dictate_mode,
                                        is_btw: btw_mode,
                                        target_override: target_override.clone(),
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
                            eprintln!("[voicy] Failed to start recording: {}", e);
                            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                        }
                    }
                    let _ = stream.flush();
                }
            }

            "CANCEL" => {
                if recorder.is_recording() {
                    recorder.cancel();
                    sink::resume_media();
                    if let Some(ref tts) = tts_manager {
                        tts.resume_playback();
                    }
                    if let Some(h) = vad_forwarder_thread.take() {
                        let _ = h.join();
                    }
                    let current_tid = task_counter.load(Ordering::SeqCst);
                    canceled_task_id.store(current_tid, Ordering::SeqCst);
                    println!(
                        "[voicy] [cancel] Top of stack: Active recording canceled and discarded."
                    );
                    let _ = stream.write_all(b"canceled_recording\n");
                } else if is_transcribing.load(Ordering::SeqCst) {
                    let current_tid = task_counter.load(Ordering::SeqCst);
                    canceled_task_id.store(current_tid, Ordering::SeqCst);
                    println!(
                        "[voicy] [cancel] In-flight transcription task #{} marked canceled and output suppressed.",
                        current_tid
                    );
                    let _ = stream.write_all(b"canceled_transcription\n");
                } else {
                    let _ = stream.write_all(b"idle\n");
                }
                let _ = stream.flush();
            }

            "STATUS" => {
                let client_state = if shared_state.client_mode_enabled.load(Ordering::SeqCst)
                    && shared_state.client_connected.load(Ordering::SeqCst)
                {
                    shared_state
                        .client_active_state
                        .lock()
                        .ok()
                        .map(|s| s.clone())
                        .unwrap_or_else(|| "idle".to_string())
                } else {
                    "idle".to_string()
                };

                let state = if recorder.is_recording() {
                    "recording"
                } else if client_state == "listening" {
                    "client_listening"
                } else if is_transcribing.load(Ordering::SeqCst) {
                    "transcribing"
                } else if client_state == "transmitting" {
                    "client_transmitting"
                } else if is_typing.load(Ordering::SeqCst) {
                    "typing"
                } else if tts_manager
                    .as_ref()
                    .map(|t| t.is_speaking())
                    .unwrap_or(false)
                {
                    "speaking"
                } else {
                    "idle"
                };
                let _ = stream.write_all(format!("{}\n", state).as_bytes());
                let _ = stream.flush();
            }

            "CLIENT:STATUS" => {
                let is_on = shared_state.client_mode_enabled.load(Ordering::SeqCst);
                let _ = stream.write_all(format!("{}\n", is_on).as_bytes());
                let _ = stream.flush();
            }

            "CLIENT:ON" => {
                shared_state
                    .client_mode_enabled
                    .store(true, Ordering::SeqCst);
                ws_server_instance
                    .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: true });
                let _ = stream.write_all(b"on\n");
                let _ = stream.flush();
            }

            "CLIENT:OFF" => {
                shared_state
                    .client_mode_enabled
                    .store(false, Ordering::SeqCst);
                ws_server_instance
                    .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: false });
                let _ = stream.write_all(b"off\n");
                let _ = stream.flush();
            }

            "CLIENT:TOGGLE" => {
                let current = shared_state.client_mode_enabled.load(Ordering::SeqCst);
                let new_val = !current;
                shared_state
                    .client_mode_enabled
                    .store(new_val, Ordering::SeqCst);
                ws_server_instance
                    .broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: new_val });
                let resp = if new_val { "on\n" } else { "off\n" };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }

            "STATUS_FULL" => {
                let state = if recorder.is_recording() {
                    "recording"
                } else if is_transcribing.load(Ordering::SeqCst) {
                    "transcribing"
                } else if is_typing.load(Ordering::SeqCst) {
                    "typing"
                } else if tts_manager
                    .as_ref()
                    .map(|t| t.is_speaking())
                    .unwrap_or(false)
                {
                    "speaking"
                } else {
                    "idle"
                };

                let target_lock = active_target.lock().ok();
                let target_val = target_lock.as_deref().and_then(|t| t.clone());
                let is_speaking = tts_manager
                    .as_ref()
                    .map(|t| t.is_speaking())
                    .unwrap_or(false);
                let current_voice = tts_manager
                    .as_ref()
                    .map(|t| t.get_current_voice())
                    .unwrap_or_else(|| voicy_cfg.tts.default_voice.clone());

                let target_state = TargetState::load();
                let memory_usage =
                    usage::get_usage_summary(&model_profile.path, &voicy_cfg.tts.model_dir);

                let d = dataset_settings.lock().unwrap();
                let status_obj = serde_json::json!({
                    "state": state,
                    "target": target_val,
                    "slots": target_state.slots,
                    "is_dictate": active_recording_is_dictate,
                    "is_btw": active_recording_is_btw,
                    "whisper_model": active_model_name,
                    "tts_model": voicy_cfg.tts.engine,
                    "tts_enabled": tts_manager.is_some(),
                    "tts_speaking": is_speaking,
                    "voice": current_voice,
                    "memory": memory_usage,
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

            cmd if cmd.starts_with("SPEAK:") => {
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

                let should_route_to_phone = shared_state.route_tts_to_phone.load(Ordering::SeqCst)
                    && shared_state.client_connected.load(Ordering::SeqCst);

                if should_route_to_phone {
                    // Send directly to connected mobile client; skip enqueuing desktop TTS model
                    ws_server_instance.broadcast(&ws_server::DaemonOutMessage::TtsPrompt {
                        text: text_to_speak,
                    });
                    let _ = stream.write_all(b"ok\n");
                } else {
                    if let Some(ref tts) = tts_manager {
                        tts.enqueue_speech(text_to_speak, voice_opt, volume_opt);
                        let _ = stream.write_all(b"ok\n");
                    } else {
                        let _ = stream.write_all(b"ok\n");
                    }
                }
                let _ = stream.flush();
            }

            "STOP_TTS" => {
                if let Some(ref tts) = tts_manager {
                    tts.stop_current();
                    let _ = stream.write_all(b"ok\n");
                } else {
                    let _ = stream.write_all(b"ok\n");
                }
                let _ = stream.flush();
            }

            "TTS_CLEAR_AND_STOP" => {
                if let Some(ref tts) = tts_manager {
                    tts.clear_and_stop();
                    let _ = stream.write_all(b"ok\n");
                } else {
                    let _ = stream.write_all(b"ok\n");
                }
                let _ = stream.flush();
            }

            "LIST_VOICES" => {
                let catalog_text = get_voice_catalog_formatted();
                let _ = stream.write_all(catalog_text.as_bytes());
                let _ = stream.flush();
            }

            "MODEL" => {
                let mut available: Vec<_> = voicy_cfg.models.keys().cloned().collect();
                available.sort();
                let resp = format!(
                    "Active STT model: {}\nAvailable models: {}\n",
                    active_model_name,
                    available.join(", ")
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }

            cmd if cmd.starts_with("MODEL:") => {
                let target_name = cmd.strip_prefix("MODEL:").unwrap_or("").trim();
                if let Some(profile) = voicy_cfg.models.get(target_name).cloned() {
                    // Hot-swap validation: if files are missing, fall back to previous model and report error
                    if let Err(missing) = stt::validate_model_files(&profile) {
                        let missing_list = missing.join(", ");
                        eprintln!(
                            "[voicy] Model '{}' not found. Missing files: [{}]. Falling back to active model '{}'.",
                            target_name, missing_list, active_model_name
                        );
                        let msg = format!(
                            "Model '{}' not found. Missing files: [{}]. Falling back to active model '{}'.\n",
                            target_name, missing_list, active_model_name
                        );
                        let _ = stream.write_all(msg.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }

                    let (resp_tx, resp_rx) = mpsc::channel();
                    if let Err(e) = tx.send(SttWorkerTask::ReloadModel {
                        model_name: target_name.to_string(),
                        model_profile: profile,
                        resp_tx,
                    }) {
                        let msg = format!("Error sending reload task to worker: {}\n", e);
                        let _ = stream.write_all(msg.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }

                    match resp_rx.recv_timeout(Duration::from_secs(30)) {
                        Ok(Ok(reloaded_name)) => {
                            active_model_name = reloaded_name.clone();
                            voicy_cfg.active_model = reloaded_name.clone();
                            if let Err(e) = voicy_cfg.save() {
                                eprintln!("[voicy] Warning: Failed to persist config: {}", e);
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
                                target_name, e, active_model_name
                            );
                            eprintln!(
                                "[voicy] Failed to reload model '{}': {}. Falling back to active model '{}'.",
                                target_name, e, active_model_name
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
                        target_name, active_model_name
                    );
                    eprintln!(
                        "[voicy] Model '{}' not found in config.toml. Falling back to active model '{}'.",
                        target_name, active_model_name
                    );
                    let _ = stream.write_all(msg.as_bytes());
                }
                let _ = stream.flush();
            }

            "DATASET:STATUS" => {
                let d = dataset_settings.lock().unwrap();
                let resp = format!(
                    "Audio Dataset: {} (Dir: {})\nText Dataset:  {} (Log: {})\nMetadata Embed: {}\n",
                    if d.audio_enabled { "enabled" } else { "disabled" },
                    d.audio_dir.display(),
                    if d.text_enabled { "enabled" } else { "disabled" },
                    d.log_file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".to_string()),
                    if d.embed_transcript { "enabled" } else { "disabled" }
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }

            "DATASET:AUDIO:ON" => {
                {
                    let mut d = dataset_settings.lock().unwrap();
                    d.audio_enabled = true;
                }
                voicy_cfg.dataset.audio_enabled = true;
                let _ = voicy_cfg.save();
                let _ = stream.write_all(b"Audio dataset collection enabled.\n");
                let _ = stream.flush();
            }

            "DATASET:AUDIO:OFF" => {
                {
                    let mut d = dataset_settings.lock().unwrap();
                    d.audio_enabled = false;
                }
                voicy_cfg.dataset.audio_enabled = false;
                let _ = voicy_cfg.save();
                let _ = stream.write_all(b"Audio dataset collection disabled.\n");
                let _ = stream.flush();
            }

            "DATASET:AUDIO:STATUS" => {
                let d = dataset_settings.lock().unwrap();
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
                let _ = stream.flush();
            }

            "DATASET:TEXT:ON" => {
                {
                    let mut d = dataset_settings.lock().unwrap();
                    d.text_enabled = true;
                }
                voicy_cfg.dataset.text_enabled = true;
                let _ = voicy_cfg.save();
                let _ = stream.write_all(b"Text dataset collection enabled.\n");
                let _ = stream.flush();
            }

            "DATASET:TEXT:OFF" => {
                {
                    let mut d = dataset_settings.lock().unwrap();
                    d.text_enabled = false;
                }
                voicy_cfg.dataset.text_enabled = false;
                let _ = voicy_cfg.save();
                let _ = stream.write_all(b"Text dataset collection disabled.\n");
                let _ = stream.flush();
            }

            "DATASET:TEXT:STATUS" => {
                let d = dataset_settings.lock().unwrap();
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
                let _ = stream.flush();
            }

            other => {
                eprintln!("[voicy] Unknown command received: {}", other);
                let _ = stream.write_all(b"unknown command\n");
                let _ = stream.flush();
            }
        }
    }

    sink::force_resume_media();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&broadcaster_socket);
    Ok(())
}

// embed this in the binary instead of searching?
fn get_voice_catalog_formatted() -> String {
    let mut out = String::from("Available On-Device Voices:\n");

    let asset_paths = [
        std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(SHARE_VOICES_JSON_PATH)),
        Some(PathBuf::from(LOCAL_VOICES_JSON_PATH)),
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
