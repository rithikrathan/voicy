use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::adapters::interface;
use crate::comms::ipc;
use crate::comms::remote::ws_server;
use crate::config;
use crate::host::{sink, TargetState};
use crate::stt::{self, audio};
use crate::tts;

mod commands;
mod handlers;
mod recording;
mod worker;

use commands::{
    handle_calibrate_command, handle_recording_command, handle_status_command,
    handle_target_command, parse_command,
};
use handlers::{
    handle_client_command, handle_dataset_command, handle_model_command, handle_tts_command,
};
use recording::RecordingState;
use worker::{start_stt_worker, SttWorkerTask, WorkerState};

// =============================================================================
// Internal Types
// =============================================================================

pub(super) struct DaemonContext {
    pub(super) voicy_cfg: config::VoicyConfig,
    pub(super) active_model_name: String,
    #[allow(dead_code)]
    pub(super) model_profile: config::ModelProfile,
    pub(super) dataset_settings: Arc<Mutex<config::DatasetSettings>>,
    pub(super) active_target: Arc<Mutex<Option<String>>>,
    pub(super) shared_state: Arc<ws_server::SharedDaemonState>,
    pub(super) ws_server: ws_server::WsServer,
    pub(super) tts_manager: Option<Arc<dyn tts::TtsEngine>>,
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
// Main Daemon Entry Point
// =============================================================================

pub fn run_daemon(
    custom_model_dir: Option<PathBuf>,
    voicy_socket_path: PathBuf,
    adapter_socket_path: PathBuf,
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
        socket_path: voicy_socket_path.clone(),
    });

    let ws_port = voicy_cfg.ws_port;
    let ws_server_instance = ws_server::WsServer::new(Arc::clone(&shared_state));
    if let Err(e) = ws_server_instance.start(ws_port) {
        crate::log_warn!(
            "[voicy] Warning: Failed to start WebSocket server on port {}: {}",
            ws_port,
            e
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

    // start adapters and control sockets
    let voicy_socket_listener = ipc::connect_or_clean(&voicy_socket_path)?;
    let adapter_socket_listener = ipc::connect_or_clean(&adapter_socket_path)?;

    crate::log_info!(
        "[voicy] Control socket listening on: {}",
        voicy_socket_path.display()
    );

    crate::log_info!(
        "[voicy] Adapter socket listening on: {}",
        adapter_socket_path.display()
    );

    let adapter_manager = interface::AdapterManager::new(adapter_socket_listener);
    adapter_manager.start_idle_watchdog();
    let adapters_cfg = crate::adapters::adapter_config::AdaptersConfig::load();
    adapter_manager.register_entries(adapters_cfg.adapters);
    adapter_manager.spawn_primaries();

    let voicy_sock_for_cleanup = voicy_socket_path.clone();
    let adapter_sock_for_cleanup = adapter_socket_path.clone();
    let adapter_manager_for_cleanup = adapter_manager.clone();
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();

    //INFO: CLEANUP IS THERE A WAY TO MAKE THE CLEANUP SCRITP A FILE
    ctrlc::set_handler(move || {
        crate::log_info!("\n[voicy] Received termination signal. Cleaning up...");
        adapter_manager_for_cleanup.halt_all();
        sink::resume_media();
        let _ = std::fs::remove_file(&voicy_sock_for_cleanup);
        let _ = std::fs::remove_file(&adapter_sock_for_cleanup);
        r.store(false, Ordering::SeqCst);
        std::process::exit(0);
    })?;

    voicy_socket_listener.set_nonblocking(false)?;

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

    // voicy socket listenning and handline
    for stream in voicy_socket_listener.incoming() {
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                crate::log_warn!("[voicy] Incoming voicy socket connection error: {}", e);
                continue;
            }
        };

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            continue;
        }

        // <question:20> this is a test
        if line.starts_with("TEST:") {
            let test_cmd = line.trim_start_matches("TEST:").trim();
            if test_cmd == "PING" {
                println!("[voicy] Received TEST:PING command.");
                let reply = match adapter_manager
                    .primary_id_for_stage(interface::AdapterStage::Test)
                {
                    Some(id) => match adapter_manager.ping_id(&id, Duration::from_secs(10)) {
                        Ok(name) => format!("pong: {}\n", name),
                        Err(e) => format!("error: {}\n", e),
                    },
                    None => "error: no primary adapter registered for stage Test\n".to_string(),
                };
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            } else if let Some(raw_name) = test_cmd.strip_prefix("PING:") {
                let name = raw_name.trim();
                println!("[voicy] Received TEST:PING:{} command.", name);
                let reply = if name.is_empty() {
                    "error: missing adapter name\n".to_string()
                } else {
                    match adapter_manager.ensure_running(name, interface::SpawnMode::Auxiliary) {
                        Ok(id) => match adapter_manager.ping_id(&id, Duration::from_secs(10)) {
                            Ok(pong_name) => format!("pong: {}\n", pong_name),
                            Err(e) => format!("error: {}\n", e),
                        },
                        Err(e) => format!("error: {}\n", e),
                    }
                };
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            } else {
                println!("[voicy] Unknown TEST command received: {}", test_cmd);
                let _ = stream.write_all(b"you good bro?\n");
            }
            continue;
        }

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

        // ADAPTER:* - inspect and control adapters through the manager
        if base_cmd.to_ascii_uppercase().starts_with("ADAPTER:") {
            let parts: Vec<&str> = base_cmd.split(':').collect();
            let action = parts.get(2).copied().unwrap_or("").trim().to_ascii_uppercase();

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
                    println!("[voicy] ADAPTER:START received without an adapter name");
                    let _ = stream.write_all(b"error: missing adapter name\n");
                } else {
                    let mode_arg = parts
                        .get(3)
                        .copied()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_uppercase();
                    match mode_arg.as_str() {
                        "" | "AUXILIARY" => {
                            let mode = interface::SpawnMode::Auxiliary;
                            match adapter_manager.spawn_by_name(name, mode) {
                                Ok(_) => {
                                    println!("[voicy] Adapter '{}' started ({:?})", name, mode);
                                    let _ = stream.write_all(b"ok\n");
                                }
                                Err(e) => {
                                    println!("[voicy] Failed to start adapter '{}': {}", name, e);
                                    let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                                }
                            }
                        }
                        "ONESHOT" => {
                            let mode = interface::SpawnMode::OneShot;
                            match adapter_manager.spawn_by_name(name, mode) {
                                Ok(_) => {
                                    println!("[voicy] Adapter '{}' started ({:?})", name, mode);
                                    let _ = stream.write_all(b"ok\n");
                                }
                                Err(e) => {
                                    println!("[voicy] Failed to start adapter '{}': {}", name, e);
                                    let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                                }
                            }
                        }
                        _ => {
                            println!(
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
                    println!("[voicy] ADAPTER:STOP received without an adapter name");
                    let _ = stream.write_all(b"error: missing adapter name\n");
                } else {
                    match adapter_manager.halt_adapter(name) {
                        Ok(_) => {
                            println!("[voicy] Adapter '{}' stopped", name);
                            let _ = stream.write_all(b"ok\n");
                        }
                        Err(e) => {
                            println!("[voicy] Failed to stop adapter '{}': {}", name, e);
                            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                        }
                    }
                }
            } else if action == "RELOAD" {
                let name = parts.get(1).copied().unwrap_or("").trim();
                if name.is_empty() {
                    println!("[voicy] ADAPTER:RELOAD received without an adapter name");
                    let _ = stream.write_all(b"error: missing adapter name\n");
                } else {
                    match adapter_manager.reload_adapter(name) {
                        Ok(_) => {
                            println!("[voicy] Adapter '{}' reloaded successfully", name);
                            let _ = stream.write_all(b"ok\n");
                        }
                        Err(e) => {
                            println!("[voicy] Failed to reload adapter '{}': {}", name, e);
                            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                        }
                    }
                }
            } else {
                println!("[voicy] Unknown ADAPTER action received: {}", base_cmd);
                let _ = stream.write_all(b"unknown command\n");
            }
            let _ = stream.flush();
            continue;
        }

        crate::log_warn!("[voicy] Unknown command received: {}", base_cmd);
        let _ = stream.write_all(b"unknown command\n");
        let _ = stream.flush();
    }

    adapter_manager.halt_all();
    sink::force_resume_media();
    let _ = std::fs::remove_file(&voicy_socket_path);
    let _ = std::fs::remove_file(&adapter_socket_path);
    Ok(())
}
