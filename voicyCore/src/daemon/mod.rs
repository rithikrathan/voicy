use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use crate::adapters::interface;
use crate::adapters::pipeline::PipelineRouter;
use crate::comms::ipc;
use crate::comms::remote::ws_server;
use crate::config;
use crate::host::{sink, TargetState};
use crate::stt::audio;
use crate::tts::playback::PlaybackService;

mod commands;
mod handlers;
mod recording;
mod worker;

use commands::{
    handle_adapter_command, handle_calibrate_command, handle_recording_command,
    handle_status_command, handle_target_command, handle_test_command, parse_command,
    ParsedCommand,
};
use handlers::{
    handle_client_command, handle_dataset_command, handle_model_command, handle_stt_command,
    handle_tts_command,
};
use recording::RecordingState;
use worker::{start_stt_worker, SttWorkerTask, WorkerState};

// =============================================================================
// Internal Types
// =============================================================================

#[derive(Clone)]
pub(super) struct DaemonContext {
    pub(super) voicy_cfg: config::VoicyConfig,
    pub(super) dataset_settings: Arc<Mutex<config::DatasetSettings>>,
    pub(super) active_target: Arc<Mutex<Option<String>>>,
    pub(super) shared_state: Arc<ws_server::SharedDaemonState>,
    pub(super) ws_server: ws_server::WsServer,
    pub(super) playback: PlaybackService,
    pub(super) adapter_manager: crate::adapters::manager::AdapterManager,
    pub(super) pipeline: Arc<PipelineRouter>,
}

/// Commands that cannot run directly on the daemon accept loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerCommand {
    Test,
    Speak,
    Adapter,
    Stt,
}

/// Scheduling policy for a daemon client command.
///
/// Inline commands are local control/state operations handled in order on the
/// accept loop; capture/session handlers stay inline because they own
/// `AudioRecorder` and `RecordingState`. Commands that wait on adapters or
/// external processes run on a worker thread. `LOG_STREAM` owns a dedicated
/// thread because it keeps its connection open for subscribed log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchLane {
    Inline,
    Worker(WorkerCommand),
    LogStream,
}

fn classify_command(raw_line: &str, parsed: &ParsedCommand) -> DispatchLane {
    if raw_line.trim() == "LOG_STREAM" {
        return DispatchLane::LogStream;
    }
    if raw_line.starts_with("TEST:") {
        return DispatchLane::Worker(WorkerCommand::Test);
    }

    let base_cmd = parsed.base_cmd.as_str();
    if base_cmd.starts_with("SPEAK:") {
        return DispatchLane::Worker(WorkerCommand::Speak);
    }
    let upper = base_cmd.to_ascii_uppercase();
    if upper.starts_with("ADAPTER:") {
        return DispatchLane::Worker(WorkerCommand::Adapter);
    }
    if upper.starts_with("STT:") {
        return DispatchLane::Worker(WorkerCommand::Stt);
    }
    DispatchLane::Inline
}

fn spawn_log_stream(stream: UnixStream) {
    let rx = crate::utils::logger::subscribe();
    std::thread::spawn(move || {
        let mut stream = stream;
        for message in rx {
            if stream.write_all(message.as_bytes()).is_err()
                || stream.write_all(b"\n").is_err()
                || stream.flush().is_err()
            {
                break;
            }
        }
    });
}

fn run_worker_command(
    command: WorkerCommand,
    raw_line: &str,
    parsed: &ParsedCommand,
    ctx: &DaemonContext,
    stream: &mut UnixStream,
) {
    match command {
        WorkerCommand::Test => handle_test_command(raw_line, &ctx.adapter_manager, stream),
        WorkerCommand::Speak => handle_tts_command(parsed, ctx, stream),
        WorkerCommand::Adapter => handle_adapter_command(parsed, &ctx.adapter_manager, stream),
        WorkerCommand::Stt => handle_stt_command(parsed, ctx, stream),
    }
}

fn spawn_worker_command(
    command: WorkerCommand,
    raw_line: String,
    parsed: ParsedCommand,
    ctx: DaemonContext,
    stream: UnixStream,
) {
    std::thread::spawn(move || {
        let mut stream = stream;
        run_worker_command(command, &raw_line, &parsed, &ctx, &mut stream);
    });
}

// =============================================================================
// Daemon Initialization
// =============================================================================

fn load_daemon_config(custom_model_dir: Option<PathBuf>) -> config::VoicyConfig {
    let voicy_cfg = config::VoicyConfig::load();
    if let Some(dir) = custom_model_dir {
        crate::log_warn!(
            "[voicy] Ignoring --model-dir ({}) in adapter-only mode; configure STT models per adapter in adapters.toml.",
            dir.display()
        );
    }
    voicy_cfg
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
    let voicy_cfg = load_daemon_config(custom_model_dir);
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

    let pipeline_slot: Arc<OnceLock<Arc<PipelineRouter>>> = Arc::new(OnceLock::new());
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
        ws_auth_token: voicy_cfg.ws_auth_token.clone(),
        dataset_audio_dir: voicy_cfg.dataset.audio_dir.clone(),
        pipeline: Arc::clone(&pipeline_slot),
        dataset_commit_lock: Arc::new(Mutex::new(())),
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

    crate::log_info!("[voicy] Initializing audio recorder with arithmetic chunker...");
    let mut recorder = audio::AudioRecorder::new(voicy_cfg.audio.silence_threshold)?;

    // 4. Initialize shared playback service
    let playback = PlaybackService::new();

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
    let pipeline = Arc::new(PipelineRouter::new(
        adapter_manager.clone(),
        playback.clone(),
    ));
    let _ = pipeline_slot.set(Arc::clone(&pipeline));

    let log_file = voicy_cfg.dataset.log_file.clone();
    let _worker_handle = start_stt_worker(
        voicy_cfg.audio.clone(),
        rx,
        Arc::clone(&is_transcribing),
        Arc::clone(&is_typing),
        Arc::clone(&canceled_task_id),
        Arc::clone(&active_target),
        log_file,
        Arc::clone(&dataset_settings),
        Arc::clone(&pipeline),
    );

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
        dataset_settings,
        active_target,
        shared_state,
        ws_server: ws_server_instance,
        playback,
        adapter_manager: adapter_manager.clone(),
        pipeline,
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
        let parsed = parse_command(&line);
        match classify_command(&line, &parsed) {
            DispatchLane::LogStream => {
                spawn_log_stream(stream);
                continue;
            }
            DispatchLane::Worker(command) => {
                spawn_worker_command(command, line, parsed, ctx.clone(), stream);
                continue;
            }
            DispatchLane::Inline => {}
        }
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

        if matches!(base_cmd, "STOP_TTS" | "TTS_CLEAR_AND_STOP" | "LIST_VOICES") {
            handle_tts_command(&parsed, &ctx, &mut stream);
            continue;
        }

        if base_cmd == "MODEL" || base_cmd.starts_with("MODEL:") {
            handle_model_command(&parsed, &mut ctx, &mut stream);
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

    adapter_manager.halt_all();
    sink::force_resume_media();
    let _ = std::fs::remove_file(&voicy_socket_path);
    let _ = std::fs::remove_file(&adapter_socket_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(raw: &str) -> DispatchLane {
        let parsed = parse_command(raw);
        classify_command(raw, &parsed)
    }

    #[test]
    fn blocking_commands_use_worker_lane() {
        assert_eq!(lane("TEST:PING\n"), DispatchLane::Worker(WorkerCommand::Test));
        assert_eq!(
            lane("SPEAK:{\"text\":\"hi\"}\n"),
            DispatchLane::Worker(WorkerCommand::Speak)
        );
        assert_eq!(
            lane("adapter:list\n"),
            DispatchLane::Worker(WorkerCommand::Adapter)
        );
        assert_eq!(
            lane("stt:status\n"),
            DispatchLane::Worker(WorkerCommand::Stt)
        );
    }

    #[test]
    fn local_commands_use_inline_lane() {
        assert_eq!(lane("START:SLOT:2:BTW\n"), DispatchLane::Inline);
        assert_eq!(lane("STATUS_FULL\n"), DispatchLane::Inline);
        assert_eq!(lane("TARGET:set:dev\n"), DispatchLane::Inline);
    }

    #[test]
    fn log_stream_uses_dedicated_lane() {
        assert_eq!(lane("LOG_STREAM\n"), DispatchLane::LogStream);
    }
}
