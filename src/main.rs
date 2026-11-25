pub mod client;
pub mod daemon;
mod config;
mod sound;
pub mod stt;
pub mod tts;

use client::local::{broadcaster, ipc, output, sink, tmux};
use client::remote::ws_server;
use stt::{audio, audio_preprocessor, post_processor, whisper};

use clap::{Parser, Subcommand};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "voicy")]
#[command(author = "Rathan")]
#[command(version = "0.2.0")]
#[command(
    about = "i speak, this type, agent type, this speak",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    // Start the background daemon
    Daemon {
        #[arg(short, long)]
        model_dir: Option<PathBuf>, // Optional path to whisper model directory
    },

    // Push-to-talk: start recording
    Start {
        #[arg(long)]
        dictate: bool, // dictation mode
        #[arg(short, long)]
        btw: bool, // Prepend /btw and append with agent instruction context
        #[arg(short, long)]
        slot: Option<u8>, // Target slot number (1-10)
    },

    // Push-to-talk: stop recording, transcribe, and deliver text
    Stop,
    /// Toggle recording: starts if idle, stops and delivers if recording
    Toggle {
        #[arg(long)]
        dictate: bool, // dictation mode
        #[arg(short, long)]
        btw: bool, // prepend /btw and append instructions
        #[arg(short, long)]
        slot: Option<u8>, // Target slot number (1-10)
    },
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


fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let socket_path = config::get_socket_path();

    match cli.command {
        Commands::Daemon { model_dir } => {
            daemon::run_daemon(model_dir, socket_path)?;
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
                        } else if let Some(pane_id) = tmux::get_active_pane() {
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
                    } else if let Some(pane_id) = tmux::resolve_pane_id(trimmed) {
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
                        let target = val["target"]
                            .as_str()
                            .unwrap_or("none (dictation fallback)");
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
                    eprintln!(
                        "Unknown client action: '{}'. Usage: voicy client [on|off|toggle|status]",
                        other
                    );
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

