mod audio;
mod audio_preprocessor;
mod broadcaster;
mod config;
mod ipc;
mod output;
mod post_processor;
mod sink;
mod sound;
mod tmux;
mod tts;
mod whisper;
mod ws_server;

use clap::{Parser, Subcommand};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "voicy")]
#[command(author = "Rithik")]
#[command(version = "0.2.0")]
#[command(
    about = "Ultra-fast voice-to-text daemon, dynamic tmux router, and dictation engine in pure Rust",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the background daemon
    Daemon {
        /// Optional path to whisper model directory (overrides config.toml)
        #[arg(short, long)]
        model_dir: Option<PathBuf>,
    },
    /// Push-to-talk: start recording (safe & idempotent, ignores repeats)
    Start {
        /// Pure desktop dictation mode (types into active Wayland window)
        #[arg(long)]
        dictate: bool,
        /// Prepend /btw with agent instruction context
        #[arg(short, long)]
        btw: bool,
        /// Target slot number (1-10)
        #[arg(short, long)]
        slot: Option<u8>,
    },
    /// Push-to-talk: stop recording, transcribe, and deliver text
    Stop,
    /// Toggle recording: starts if idle, stops and delivers if recording
    Toggle {
        /// Pure desktop dictation mode (types into active Wayland window)
        #[arg(long)]
        dictate: bool,
        /// Prepend /btw with agent instruction context
        #[arg(short, long)]
        btw: bool,
        /// Target slot number (1-10)
        #[arg(short, long)]
        slot: Option<u8>,
    },
    /// Cancel the topmost active task (LIFO: active recording first, or in-flight transcription)
    Cancel,
    /// Inspect or set tmux target panes ('here', 'clear', 'null', '<target>', 'clra', or 'list'), with optional slot (1-10) or special targets
    Target {
        /// Target destination e.g. 'here', 'clear', 'null', 'none', 'clra', 'list', or 'session:window.pane'
        destination: Option<String>,
        /// Optional target slot (1-10). If omitted, sets or queries primary target.
        slot: Option<u8>,
        /// Special rain target trigger
        #[arg(long)]
        rain: bool,
    },
    /// Query daemon status
    Status {
        /// Print one-line raw status (idle, recording, transcribing, typing, speaking)
        #[arg(short, long)]
        short: bool,
        /// Output status formatted as JSON
        #[arg(long)]
        json: bool,
    },
    /// Stream live JSON status updates for ashell / waybar widgets
    Watch,
    /// Text-to-speech control and synthesis
    Tts {
        /// Text to speak (or omit when using --stop / --queue-free)
        #[arg(value_name = "TEXT")]
        text: Option<String>,
        /// Stop ongoing TTS playback immediately
        #[arg(long)]
        stop: bool,
        /// Stop playback and clear all pending queued speech jobs
        #[arg(long = "queue-free")]
        queue_free: bool,
        /// Optional voice name (e.g. Alfie, Edwin, Freya, etc.)
        #[arg(short, long)]
        voice: Option<String>,
        /// Playback volume (0.0 to 1.0)
        #[arg(long)]
        volume: Option<f32>,
    },
    /// Speak text using local on-device TTS (Phonon) - alias for voicy tts <text>
    Speak {
        /// Text to speak
        text: String,
        /// Optional voice name (e.g. Alfie, Edwin, Freya, etc.)
        #[arg(short, long)]
        voice: Option<String>,
        /// Playback volume (0.0 to 1.0)
        #[arg(long)]
        volume: Option<f32>,
    },
    /// Stop ongoing TTS speech immediately
    StopTts,
    /// List all available on-device TTS voices with descriptions
    ListVoices,
    /// Manage mobile voicyClient connection and mode (on, off, toggle, status)
    Client {
        /// Optional sub-action: 'on', 'off', 'toggle', or 'status'
        action: Option<String>,
    },
    /// Manage dataset collection (audio and text logging)
    Dataset {
        /// Sub-target: 'audio', 'text', or 'status'
        target: Option<String>,
        /// Action: 'on', 'off', or 'status'
        action: Option<String>,
    },
    /// Switch or query active STT Whisper model
    Model {
        /// Name of the model to activate (e.g. 'distil-small.en', 'small.en', or omit to query)
        name: Option<String>,
    },
}

enum WorkerTask {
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let socket_path = config::get_socket_path();

    match cli.command {
        Commands::Daemon { model_dir } => {
            run_daemon(model_dir, socket_path)?;
        }
        Commands::Start { dictate, btw, slot } => {
            let mut parts = vec!["START"];
            if btw {
                parts.push("BTW");
            } else if dictate {
                parts.push("DICTATE");
            }
            let slot_str = slot.map(|s| format!("SLOT:{}", s));
            let mut cmd = parts.join(":");
            if let Some(ref s) = slot_str {
                cmd = format!("{}:{}", cmd, s);
            }
            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if r == "recording" {
                        println!("Recording started.");
                    } else if r == "already_recording" {
                        // Idempotent
                    } else {
                        println!("{}", r);
                    }
                }
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::Stop => match ipc::send_command(&socket_path, "STOP") {
            Ok(resp) => {
                let r = resp.trim();
                if r == "queued" {
                    println!("Recording stopped. Transcribing...");
                } else if r == "idle" {
                    // Safe no-op
                } else {
                    println!("{}", r);
                }
            }
            Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
        },
        Commands::Toggle { dictate, btw, slot } => {
            let mut parts = vec!["TOGGLE"];
            if btw {
                parts.push("BTW");
            } else if dictate {
                parts.push("DICTATE");
            }
            let slot_str = slot.map(|s| format!("SLOT:{}", s));
            let mut cmd = parts.join(":");
            if let Some(ref s) = slot_str {
                cmd = format!("{}:{}", cmd, s);
            }
            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if r == "recording" {
                        println!("Recording started...");
                    } else if r == "queued" {
                        println!("Recording stopped. Transcribing...");
                    } else {
                        println!("{}", r);
                    }
                }
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::Cancel => match ipc::send_command(&socket_path, "CANCEL") {
            Ok(resp) => {
                let r = resp.trim();
                if r == "canceled_recording" {
                    println!("Recording canceled.");
                } else if r == "canceled_transcription" {
                    println!("In-flight transcription canceled.");
                } else if r == "idle" {
                    println!("Voicy is currently idle.");
                } else {
                    println!("{}", r);
                }
            }
            Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
        },
        Commands::Target {
            mut destination,
            mut slot,
            rain,
        } => {
            if rain {
                match ipc::send_command(&socket_path, "TARGET:RAIN") {
                    Ok(resp) => print!("{}", resp),
                    Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
                }
                return Ok(());
            }

            // Convenience shortcut: `voicy target <number>` -> sets current pane `here` to `<number>`
            if slot.is_none() {
                if let Some(ref dest) = destination {
                    let trimmed = dest.trim();
                    if let Ok(num) = trimmed.parse::<u8>() {
                        if num <= 10 {
                            destination = Some("here".to_string());
                            slot = Some(num);
                        }
                    }
                }
            }

            if let Some(ref dest) = destination {
                let trimmed = dest.trim();
                let special = if trimmed.eq_ignore_ascii_case("clra") {
                    Some("TARGET:CLR_ALL")
                } else if trimmed.eq_ignore_ascii_case("list") {
                    Some("TARGET:LIST")
                } else {
                    None
                };
                if let Some(cmd) = special {
                    match ipc::send_command(&socket_path, cmd) {
                        Ok(resp) => print!("{}", resp),
                        Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
                    }
                    return Ok(());
                }
            }

            let cmd = match destination {
                Some(ref dest) => {
                    let trimmed = dest.trim();
                    let resolved = if trimmed.eq_ignore_ascii_case("here") {
                        if let Some(pane_id) = tmux::get_env_tmux_pane() {
                            pane_id
                        } else if let Some(pane_id) = tmux::get_active_client_pane() {
                            pane_id
                        } else {
                            eprintln!("Error: Cannot resolve current tmux pane (not in tmux?)");
                            return Ok(());
                        }
                    } else if trimmed.eq_ignore_ascii_case("clear")
                        || trimmed.eq_ignore_ascii_case("null")
                        || trimmed.eq_ignore_ascii_case("none")
                    {
                        "none".to_string()
                    } else if let Some(pane_id) = tmux::resolve_target_to_pane_id(trimmed) {
                        pane_id
                    } else {
                        trimmed.to_string()
                    };

                    match slot {
                        Some(s) => format!("TARGET:{}:SLOT:{}", resolved, s),
                        None => format!("TARGET:{}", resolved),
                    }
                }
                None => match slot {
                    Some(s) => format!("TARGET:SLOT:{}", s),
                    None => "TARGET".to_string(),
                },
            };

            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => print!("{}", resp),
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::Status { short, json } => {
            let cmd = if short { "STATUS" } else { "STATUS_FULL" };
            match ipc::send_command(&socket_path, cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if short {
                        println!("{}", r);
                    } else if json {
                        println!("{}", r);
                    } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(r) {
                        let state = val["state"].as_str().unwrap_or("unknown");
                        let target = val["target"].as_str().unwrap_or("none (dictation fallback)");
                        let is_btw = val["is_btw"].as_bool().unwrap_or(false);
                        let is_dictate = val["is_dictate"].as_bool().unwrap_or(false);
                        let whisper_model = val["whisper_model"].as_str().unwrap_or("default");
                        let tts_enabled = val["tts_enabled"].as_bool().unwrap_or(false);
                        let tts_speaking = val["tts_speaking"].as_bool().unwrap_or(false);
                        let default_voice = val["default_voice"].as_str().unwrap_or("Alba");

                        let mode_str = if is_btw {
                            "Agent Mode (/btw enabled)"
                        } else if is_dictate {
                            "Desktop Dictation"
                        } else {
                            "Standard Targeted"
                        };

                        println!("Voicy Status:");
                        println!("  State:         {}", state);
                        println!("  Target:        {}", target);
                        println!("  Active Mode:   {}", mode_str);
                        println!("  Whisper Model: {}", whisper_model);
                        println!(
                            "  TTS Engine:    {} (speaking: {}, default voice: {})",
                            if tts_enabled { "active" } else { "disabled" },
                            tts_speaking,
                            default_voice
                        );
                    } else {
                        println!("{}", r);
                    }
                }
                Err(e) => eprintln!("Error: voicy daemon is not running ({})", e),
            }
        }
        Commands::Watch => {
            watch_daemon_status(&socket_path)?;
        }
        Commands::Tts {
            text,
            stop,
            queue_free,
            voice,
            volume,
        } => {
            if queue_free {
                match ipc::send_command(&socket_path, "TTS_CLEAR_AND_STOP") {
                    Ok(resp) => {
                        let r = resp.trim();
                        if r != "ok" {
                            println!("{}", r);
                        }
                    }
                    Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
                }
            } else if stop {
                match ipc::send_command(&socket_path, "STOP_TTS") {
                    Ok(resp) => {
                        let r = resp.trim();
                        if r != "ok" {
                            println!("{}", r);
                        }
                    }
                    Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
                }
            } else if let Some(t) = text {
                let payload = serde_json::json!({
                    "text": t,
                    "voice": voice,
                    "volume": volume,
                });
                let cmd = format!("SPEAK:{}", payload);
                match ipc::send_command(&socket_path, &cmd) {
                    Ok(resp) => {
                        let r = resp.trim();
                        if r != "ok" {
                            println!("{}", r);
                        }
                    }
                    Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
                }
            } else {
                eprintln!("Error: Please provide text to speak, or use --stop or --queue-free");
            }
        }
        Commands::Speak {
            text,
            voice,
            volume,
        } => {
            let payload = serde_json::json!({
                "text": text,
                "voice": voice,
                "volume": volume,
            });
            let cmd = format!("SPEAK:{}", payload);
            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if r != "ok" {
                        println!("{}", r);
                    }
                }
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::StopTts => match ipc::send_command(&socket_path, "STOP_TTS") {
            Ok(resp) => {
                let r = resp.trim();
                if r != "ok" {
                    println!("{}", r);
                }
            }
            Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
        },
        Commands::ListVoices => match ipc::send_command(&socket_path, "LIST_VOICES") {
            Ok(resp) => {
                println!("{}", resp.trim());
            }
            Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
        },
        Commands::Client { action } => {
            let sub = action.as_deref().unwrap_or("toggle").to_lowercase();
            let cmd = match sub.as_str() {
                "on" => "CLIENT:ON",
                "off" => "CLIENT:OFF",
                "status" => "CLIENT:STATUS",
                "toggle" => "CLIENT:TOGGLE",
                other => {
                    eprintln!("Unknown client action: '{}'. Usage: voicy client [on|off|toggle|status]", other);
                    return Ok(());
                }
            };

            match ipc::send_command(&socket_path, cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if sub == "status" {
                        println!("{}", r);
                    } else {
                        println!("Client mode: {}", r);
                    }
                }
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::Dataset { target, action } => {
            let cmd = match (target.as_deref(), action.as_deref()) {
                (Some("audio"), Some("on")) => "DATASET:AUDIO:ON".to_string(),
                (Some("audio"), Some("off")) => "DATASET:AUDIO:OFF".to_string(),
                (Some("audio"), Some("status") | None) => "DATASET:AUDIO:STATUS".to_string(),
                (Some("text"), Some("on")) => "DATASET:TEXT:ON".to_string(),
                (Some("text"), Some("off")) => "DATASET:TEXT:OFF".to_string(),
                (Some("text"), Some("status") | None) => "DATASET:TEXT:STATUS".to_string(),
                (Some("status"), _) | (None, _) => "DATASET:STATUS".to_string(),
                (Some(other), _) => {
                    eprintln!("Unknown dataset target: '{}'. Usage: voicy dataset [audio|text|status] [on|off]", other);
                    return Ok(());
                }
            };

            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => print!("{}", resp),
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
        Commands::Model { name } => {
            let cmd = match name {
                Some(ref n) => format!("MODEL:{}", n.trim()),
                None => "MODEL".to_string(),
            };
            match ipc::send_command(&socket_path, &cmd) {
                Ok(resp) => print!("{}", resp),
                Err(e) => eprintln!("Error communicating with voicy daemon: {}", e),
            }
        }
    }

    Ok(())
}

fn watch_daemon_status(socket_path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut last_state = String::new();

    loop {
        let current_state = match ipc::send_command(socket_path, "STATUS") {
            Ok(s) => s.trim().to_string(),
            Err(_) => "offline".to_string(),
        };

        if current_state != last_state {
            match current_state.as_str() {
                "recording" => {
                    println!("{{\"text\": \" Listening...\", \"alt\": \"recording\", \"class\": \"recording\"}}");
                }
                "client_listening" => {
                    println!("{{\"text\": \" Client: Listening...\", \"alt\": \"client_listening\", \"class\": \"recording\"}}");
                }
                "transcribing" => {
                    println!("{{\"text\": \" Transcribing...\", \"alt\": \"transcribing\", \"class\": \"transcribing\"}}");
                }
                "client_transmitting" => {
                    println!("{{\"text\": \" Client: Transmitting...\", \"alt\": \"client_transmitting\", \"class\": \"transcribing\"}}");
                }
                "typing" => {
                    println!(
                        "{{\"text\": \" Typing...\", \"alt\": \"typing\", \"class\": \"typing\"}}"
                    );
                }
                "speaking" => {
                    println!(
                        "{{\"text\": \" Speaking...\", \"alt\": \"speaking\", \"class\": \"speaking\"}}"
                    );
                }
                _ => {
                    println!("{{\"text\": \" Voicy\", \"alt\": \"idle\", \"class\": \"idle\"}}");
                }
            }
            let _ = std::io::stdout().flush();
            last_state = current_state;
        }

        std::thread::sleep(Duration::from_millis(100));
    }
}

fn start_worker_thread(
    model_profile: config::ModelProfile,
    rx: Receiver<WorkerTask>,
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
        let mut whisper_engine = match whisper::WhisperEngine::from_profile(&model_profile) {
            Ok(engine) => {
                println!("[voicy] [worker] Whisper model loaded successfully!");
                engine
            }
            Err(e) => {
                eprintln!("[voicy] [worker] Failed to initialize Whisper model: {}", e);
                return;
            }
        };

        let mut session_transcript: Vec<String> = Vec::new();
        let mut session_audio_samples: Vec<f32> = Vec::new();

        while let Ok(task) = rx.recv() {
            match task {
                WorkerTask::ReloadModel {
                    model_name,
                    model_profile,
                    resp_tx,
                } => {
                    println!(
                        "[voicy] [worker] Reloading Whisper model to '{}' from {}...",
                        model_name,
                        model_profile.path.display()
                    );
                    match whisper::WhisperEngine::from_profile(&model_profile) {
                        Ok(engine) => {
                            whisper_engine = engine;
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

                WorkerTask::TranscribeChunk {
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

                    let samples = audio_preprocessor::process_audio(&raw_samples);
                    if samples.len() < 3200 {
                        continue;
                    }

                    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
                    let rms = (sum_sq / samples.len() as f32).sqrt();
                    if rms < 0.003 {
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

                    let transcribe_result = whisper_engine.transcribe(&samples);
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
                                        (d.text_enabled, d.text_log_file.clone())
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

                WorkerTask::CommitSession {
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
                            d.text_log_file.clone(),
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
                        if audio_enabled && !session_samples.is_empty() {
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

fn run_daemon(
    custom_model_dir: Option<PathBuf>,
    socket_path: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("[voicy] Starting daemon with streaming VAD & live dictation router...");

    // 1. Load Configuration
    let mut voicy_cfg = config::VoicyConfig::load();
    let (model_name, mut model_profile) = voicy_cfg.get_active_model_profile();
    if let Some(dir) = custom_model_dir {
        println!(
            "[voicy] Overriding model directory with CLI flag: {}",
            dir.display()
        );
        model_profile.path = dir;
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

    // 3. Worker Channel & State
    let (tx, rx): (Sender<WorkerTask>, Receiver<WorkerTask>) = mpsc::channel();
    let is_transcribing = Arc::new(AtomicBool::new(false));
    let is_typing = Arc::new(AtomicBool::new(false));
    let task_counter = Arc::new(AtomicU64::new(0));
    let canceled_task_id = Arc::new(AtomicU64::new(0));
    let initial_target_state = config::TargetState::load();
    let active_target = Arc::new(Mutex::new(initial_target_state.target));

    let shared_state = Arc::new(ws_server::SharedDaemonState {
        client_mode_enabled: AtomicBool::new(true),
        client_connected: AtomicBool::new(false),
        route_tts_to_phone: AtomicBool::new(false),
        client_active_state: Mutex::new("idle".to_string()),
        input_lock: Mutex::new(()),
        active_target: Arc::clone(&active_target),
        is_typing: Arc::clone(&is_typing),
        log_file: voicy_cfg.output.log_file.clone(),
    });

    let ws_server_instance = ws_server::WsServer::new(Arc::clone(&shared_state));
    if let Err(e) = ws_server_instance.start(9099) {
        eprintln!("[voicy] Warning: Failed to start WebSocket server on port 9099: {}", e);
    }

    let log_file = voicy_cfg.output.log_file.clone();
    let _worker_handle = start_worker_thread(
        model_profile,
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
    let tts_manager: Option<Arc<tts::TtsManager>> =
        if voicy_cfg.tts.enabled && voicy_cfg.tts.model_dir.exists() {
            println!(
                "[voicy] Initializing local Phonon TTS engine from {}...",
                voicy_cfg.tts.model_dir.display()
            );
            match tts::TtsManager::new(&voicy_cfg.tts.model_dir) {
                Ok(mgr) => {
                    mgr.set_default_voice(&voicy_cfg.tts.default_voice);
                    println!(
                        "[voicy] Phonon TTS initialized successfully with default voice '{}'!",
                        voicy_cfg.tts.default_voice
                    );
                    Some(Arc::new(mgr))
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
            println!("[voicy] Rain target signal received! Broadcasting special message.");
            event_broadcaster.broadcast_raw("{\"hala rain!\"}");
            let _ = stream.write_all(b"{\"hala rain!\"}\n");
            let _ = stream.flush();
            continue;
        }

        if base_cmd == "TARGET:CLR_ALL" {
            let mut state = config::TargetState::load();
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
            let _ = stream.write_all(b"All targets cleared (primary and slots). Defaulting to dictation fallback.\n");
            let _ = stream.flush();
            continue;
        }

        if base_cmd == "TARGET:LIST" {
            let state = config::TargetState::load();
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
            let mut state = config::TargetState::load();
            let mut parts = base_cmd.splitn(2, ':');
            let _ = parts.next();
            if let Some(new_target) = parts.next() {
                let trimmed = new_target.trim();
                let mut lock = active_target.lock().unwrap();
                if let Some(slot) = slot_opt {
                    if trimmed == "none" || trimmed.is_empty() {
                        state.set_slot(slot, None);
                        let _ = stream.write_all(format!("Target slot {} cleared.\n", slot).as_bytes());
                    } else {
                        state.set_slot(slot, Some(trimmed));
                        let _ = stream.write_all(format!("Target slot {} set to: '{}'\n", slot, trimmed).as_bytes());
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
                        let _ = stream
                            .write_all(b"Target cleared (null). Defaulting to dictation fallback.\n");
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
                            let _ = stream.write_all(format!("Target slot {}: {}\n", slot, t).as_bytes());
                        }
                        None => {
                            let _ = stream.write_all(format!("Target slot {}: none\n", slot).as_bytes());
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
                    let state = config::TargetState::load();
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
                                    let _ = tx_worker.send(WorkerTask::TranscribeChunk {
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
                    let _ = tx.send(WorkerTask::CommitSession {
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
                    let _ = tx.send(WorkerTask::CommitSession {
                        is_dictate: active_recording_is_dictate,
                        is_btw: active_recording_is_btw,
                        target_override: active_recording_target.take(),
                        task_id: tid,
                    });

                    let _ = stream.write_all(b"queued\n");
                    let _ = stream.flush();
                } else {
                    if let Some(slot) = slot_opt {
                        let state = config::TargetState::load();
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
                                    let _ = tx_worker.send(WorkerTask::TranscribeChunk {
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
                    shared_state.client_active_state.lock().ok().map(|s| s.clone()).unwrap_or_else(|| "idle".to_string())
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
                shared_state.client_mode_enabled.store(true, Ordering::SeqCst);
                ws_server_instance.broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: true });
                let _ = stream.write_all(b"on\n");
                let _ = stream.flush();
            }

            "CLIENT:OFF" => {
                shared_state.client_mode_enabled.store(false, Ordering::SeqCst);
                ws_server_instance.broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: false });
                let _ = stream.write_all(b"off\n");
                let _ = stream.flush();
            }

            "CLIENT:TOGGLE" => {
                let current = shared_state.client_mode_enabled.load(Ordering::SeqCst);
                let new_val = !current;
                shared_state.client_mode_enabled.store(new_val, Ordering::SeqCst);
                ws_server_instance.broadcast(&ws_server::DaemonOutMessage::ClientStatus { enabled: new_val });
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

                let d = dataset_settings.lock().unwrap();
                let status_obj = serde_json::json!({
                    "state": state,
                    "target": target_val,
                    "is_dictate": active_recording_is_dictate,
                    "is_btw": active_recording_is_btw,
                    "whisper_model": active_model_name,
                    "tts_enabled": tts_manager.is_some(),
                    "tts_speaking": is_speaking,
                    "default_voice": voicy_cfg.tts.default_voice,
                    "dataset": {
                        "audio_enabled": d.audio_enabled,
                        "audio_dir": d.audio_dir,
                        "embed_transcript": d.embed_transcript,
                        "text_enabled": d.text_enabled,
                        "text_log_file": d.text_log_file,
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

                let (text_to_speak, voice_opt, volume_opt) = if let Ok(parsed) = serde_json::from_str::<SpeakPayload>(json_str) {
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
                    if !profile.path.exists() {
                        let msg = format!("Error: Model path '{}' does not exist.\n", profile.path.display());
                        let _ = stream.write_all(msg.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }

                    let (resp_tx, resp_rx) = mpsc::channel();
                    if let Err(e) = tx.send(WorkerTask::ReloadModel {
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
                            let msg = format!("Successfully switched active STT model to '{}'.\n", reloaded_name);
                            let _ = stream.write_all(msg.as_bytes());
                        }
                        Ok(Err(e)) => {
                            let msg = format!("Failed to reload model '{}': {}\n", target_name, e);
                            let _ = stream.write_all(msg.as_bytes());
                        }
                        Err(e) => {
                            let msg = format!("Timeout waiting for model reload: {}\n", e);
                            let _ = stream.write_all(msg.as_bytes());
                        }
                    }
                } else {
                    let msg = format!("Error: Model '{}' not found in config.toml.\n", target_name);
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
                    d.text_log_file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".to_string()),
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
                    if d.audio_enabled { "enabled" } else { "disabled" },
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
                    if d.text_enabled { "enabled" } else { "disabled" },
                    d.text_log_file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".to_string())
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

    sink::resume_media();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&broadcaster_socket);
    Ok(())
}

fn get_voice_catalog_formatted() -> String {
    let mut out = String::from("Available On-Device Voices:\n");
    let voices = [
        ("Alba", "Warm, articulate female voice (Default Voice)"),
        ("Aldo", "Crisp, clean male voice"),
        ("Alfie", "Friendly British human male voice"),
        ("Alicia", "Clear, pleasant Spanish female voice"),
        ("Annika", "Bright, natural Scandinavian-English female voice"),
        ("Anton", "Deep, warm German-English male voice"),
        ("Arnaud", "Refined French-English male voice"),
        ("Augustin", "Classic, cultured French male voice"),
        ("Azgorath", "Deep raspy fantasy demon/sorcerer male character voice"),
        ("Azucena", "Gentle, melodious Spanish female voice"),
        ("Baptiste", "Smooth, contemporary French male voice"),
        ("Borja", "Resonant Spanish male voice"),
        ("Bryony", "Graceful, clear British female voice"),
        ("Candela", "Energetic, bright Spanish female voice"),
        ("Captain_Silas_Blackwater", "Grizzled pirate captain male character voice"),
        ("Celia", "Soft, expressive female voice"),
        ("Clarice", "Poised, sophisticated female voice"),
        ("Coralie", "Warm, charming French-English female voice"),
        ("Danae", "Gentle, lyrical female voice"),
        ("Davi", "Casual, friendly Portuguese male voice"),
        ("Débora", "Polished, expressive Portuguese female voice"),
        ("Delia", "Calm, steady mature female voice"),
        ("Easton", "Confident, modern American male voice"),
        ("Edwin", "Deep, classic British human male voice"),
        ("Elodie-Rose", "Playful, bright British female voice"),
        ("Everly", "Sweet, youthful American female voice"),
        ("Fairy_Godmother", "Whimsical, enchanting elder female character voice"),
        ("Fennick_the_Young_Elf", "Youthful, agile fantasy elf male character voice"),
        ("Flávia", "Melodic Brazilian Portuguese female voice"),
        ("Freya", "Sophisticated British human female voice"),
        ("Grub_the_Ogre", "Gruff, booming fantasy ogre male character voice"),
        ("Guillermo", "Rich, commanding Spanish male voice"),
        ("Hadley", "Casual, upbeat American female voice"),
        ("Harper", "Clear, neutral modern American female voice"),
        ("Hélène", "Elegant, melodic French female voice"),
        ("Henrik", "Steady, grounded Nordic male voice"),
        ("Hugh", "Distinguished British human male voice"),
        ("Igor", "Grounded, deep Eastern European male voice"),
        ("Iker", "Warm, approachable Spanish male voice"),
        ("Imogen", "Bright, articulate British female voice"),
        ("Isadora", "Poetic, warm Portuguese female voice"),
        ("Izan", "Youthful, energetic Spanish male voice"),
        ("Jette", "Gentle, cheerful German-English female voice"),
        ("Jimena", "Warm, lively Spanish female voice"),
        ("Josefine", "Clear, soothing female voice"),
        ("Jule", "Brisk, bright German female voice"),
        ("Jules", "Articulate, stylish French male voice"),
        ("Juniper", "Airy, gentle American female voice"),
        ("Kauã", "Energetic Brazilian Portuguese male voice"),
        ("Lalo", "Expressive, animated Latin male voice"),
        ("Leon", "Calm, reassuring male voice"),
        ("Leonel", "Smooth, suave Spanish male voice"),
        ("Lilou", "Cute, playful French female voice"),
        ("Lotta", "Light, cheerful Scandinavian female voice"),
        ("Lottie", "Charming, friendly British female voice"),
        ("Lucía-Sol", "Radiant, expressive Spanish female voice"),
        ("Lucien", "Distinguished, smooth French male voice"),
        ("Maëlys", "Soft, delicate French female voice"),
        ("Maeve", "Rich, elegant British female voice"),
        ("Manuela-Lu", "Warm, vivacious Portuguese female voice"),
        ("Marcelo", "Steady, professional Portuguese male voice"),
        ("Marcos", "Strong, articulate Spanish male voice"),
        ("Marius", "Thoughtful, deep European male voice"),
        ("Master_Aldric", "Wise elderly wizard/mentor character voice"),
        ("Mats", "Crisp, friendly Scandinavian male voice"),
        ("Micah", "Warm, youthful American male voice"),
        ("Mika", "Neutral, clean and balanced voice"),
        ("Miles", "Relaxed, conversational American male voice"),
        ("Mirko", "Direct, resonant European male voice"),
        ("Morwenna_of_the_Deep", "Mysterious, ethereal siren/spirit character voice"),
        ("Nele", "Soft, thoughtful German female voice"),
        ("Nerea", "Lively, clear Spanish female voice"),
        ("Nico", "Young, friendly conversational male voice"),
        ("Ninon", "Intimate, warm French female voice"),
        ("Noa", "Calm, smooth female voice (closest to Nova)"),
        ("Noémie", "Gentle, polished French female voice"),
        ("Nuno", "Articulate Portuguese male voice"),
        ("Old_Mortlake", "Cryptic, ancient raspy elder character voice"),
        ("Orianne", "Graceful, melodious French female voice"),
        ("Otávio", "Friendly, warm Brazilian Portuguese male voice"),
        ("Pippa", "Cheerful, enthusiastic British female voice"),
        ("Preston", "Refined, articulate American male voice"),
        ("Rafaela", "Sweet, expressive Brazilian female voice"),
        ("Rebeca", "Smooth, professional Spanish female voice"),
        ("Regina", "Regal, commanding mature female voice"),
        ("Russell", "Dependable, mature American male voice"),
        ("Sir_Bramwell", "Aristocratic, theatrical British gentleman character voice"),
        ("Solène", "Calm, sophisticated French female voice"),
        ("Spencer", "Refined British human male voice"),
        ("Svea", "Clear, melodious Nordic female voice"),
        ("Teddy", "Expressive British human male voice"),
        ("The_Snow_Queen", "Icy, regal and commanding female fantasy character voice"),
        ("The_Thing_Under_the_Stairs", "Ominous, creaky creature character voice"),
        ("Tiphaine", "Gentle, breezy French female voice"),
        ("Toby", "Youthful, engaging British human male voice"),
        ("Trevor", "Friendly, approachable American male voice"),
        ("Ulises", "Passionate, vibrant Spanish male voice"),
        ("Vitor", "Warm, engaging Portuguese male voice"),
        ("Vyrmathrax_the_Ancient", "Thundering dragon/ancient titan character voice"),
        ("Ximena", "Bright, lyrical Spanish female voice"),
        ("Yael", "Gentle, introspective female voice"),
        ("Zoey", "Bright, bubbly American female voice"),
    ];

    for (name, desc) in voices {
        out.push_str(&format!("- {}: {}\n", name, desc));
    }
    out
}
