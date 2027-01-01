pub mod adapters;
pub mod comms;
pub mod config;
pub mod daemon;
pub mod host;
pub mod mcp;
pub mod mode;
pub mod paths;
pub mod stt;
pub mod tts;
pub mod utils;

use clap::{Parser, Subcommand};
use comms::ipc::{self, Sockets};
use host::tmux;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "voicy")]
#[command(author = "RITHIK RATHAN C. <github.com/rithikrathan>")]
#[command(version = "1.0.0")]
#[command(
    about = "i speak, this type, agent type, this speak",
    long_about = "Voicy is a local voice I/O daemon: it records and transcribes your speech and delivers the text to tmux panes or the desktop, and it speaks agent replies through on-device TTS.",
    after_help = "Examples:\n  voicy daemon\n  voicy start --btw\n  voicy toggle --slot 3\n  voicy tts \"hello there\" --voice Alba\n  voicy target here\n  voicy status --json\n  voicy calibrate --duration-ms 800\n  voicy log\n  voicy log --tail 5 --level warn\n  voicy mcp"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum TestCommand {
    Ping {
        #[arg(long)]
        name: Option<String>,
    },
    Close,
    Speak {
        /// Text to speak
        text: String,
        /// Route directly to a specific TTS adapter
        #[arg(long)]
        adapter: Option<String>,
        /// Spawn the target adapter in one-shot mode
        #[arg(long)]
        oneshot: bool,
        /// Optional voice name
        #[arg(long)]
        voice: Option<String>,
        /// Optional model name
        #[arg(long)]
        model: Option<String>,
    },
}

#[derive(Subcommand)]
enum AdapterAction {
    /// Restart the adapter subprocess (halt and respawn it)
    Reload,
    /// List all registered and active adapters
    List,
    /// Start an adapter
    Start {
        #[arg(long)]
        oneshot: bool,
    },
    /// Stop an adapter
    Stop,
}

#[derive(Subcommand)]
enum SttAction {
    /// List languages covered by configured STT packs
    List,
    /// Show active language and loaded language packs
    Status,
    /// Load a language pack
    Load {
        /// Language code (e.g. en, ja, ru)
        lang: String,
    },
    /// Unload a language pack
    Unload {
        /// Language code (e.g. en, ja, ru)
        lang: String,
    },
    /// Switch the active STT language
    #[command(alias = "set")]
    Use {
        /// Language code (e.g. en, ja, ru)
        lang: String,
    },
}

#[derive(Subcommand)]
enum Commands {
    /// Start the background daemon
    Daemon {
        /// Optional path to a Whisper model directory
        #[arg(short, long)]
        model_dir: Option<PathBuf>,
    },

    /// Run the Model Context Protocol (stdio JSON-RPC) server for agents
    Mcp,
    // i want commands voicy test ping, and voicy test close to test the adapter and the daemon
    Test {
        #[command(subcommand)]
        command: TestCommand,
    },

    /// Manage adapter subprocesses (e.g. restart one by name)
    Adapter {
        /// Adapter name/ID to control (or 'reload-config')
        name: String,
        #[command(subcommand)]
        action: Option<AdapterAction>,
    },

    /// Manage streaming STT language packs and active language
    Stt {
        #[command(subcommand)]
        action: SttAction,
    },

    /// Stream live daemon logs to stdout or append to a file
    Log {
        /// Optional file to append log lines to instead of stdout
        #[arg(value_name = "FILE")]
        file: Option<PathBuf>,
        /// Print the first N matching log lines and exit
        #[arg(long, conflicts_with = "tail")]
        head: Option<usize>,
        /// Keep only the last N matching log lines visible, clearing and redrawing stdout on each new line
        #[arg(long, conflicts_with = "head")]
        tail: Option<usize>,
        /// Minimum log level filter (error, warn, info, debug)
        #[arg(short, long, default_value = "info")]
        level: String,
    },

    /// Push-to-talk: start recording
    Start {
        /// Dictation mode: transcribe and type text instead of delivering it to an agent
        #[arg(long)]
        dictate: bool,
        /// Prepend /btw and append agent instruction context
        #[arg(short, long)]
        btw: bool,
        /// Target slot number (0-9, up to 255)
        #[arg(short, long)]
        slot: Option<u8>,
    },

    /// Push-to-talk: stop recording, transcribe, and deliver text
    Stop,
    /// Toggle recording: starts if idle, stops and delivers if recording
    Toggle {
        /// Dictation mode: transcribe and type text instead of delivering it to an agent
        #[arg(long)]
        dictate: bool,
        /// Prepend /btw and append agent instruction context
        #[arg(short, long)]
        btw: bool,
        /// Target slot number (0-9, up to 255)
        #[arg(short, long)]
        slot: Option<u8>,
    },
    /// Cancel the active recording or in-flight transcription
    Cancel,
    /// Inspect or set tmux target panes ('here', 'clear', 'null', '<target>', 'clra', or 'list'), with optional slot (0-9, up to 255) or special targets
    Target {
        /// Target destination e.g. 'here', 'clear', 'null', 'none', 'clra', 'list', or 'session:window.pane'
        destination: Option<String>,
        /// Optional target slot (0-9, up to 255). If omitted, sets or queries primary target.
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
        /// Route directly to a specific TTS adapter
        #[arg(long)]
        adapter: Option<String>,
        /// Spawn the target adapter in one-shot mode
        #[arg(long)]
        oneshot: bool,
    },
    /// Speak text using the active TTS adapter - alias for voicy tts <text>
    Speak {
        /// Text to speak
        text: String,
        /// Optional voice name (e.g. Alfie, Edwin, Freya, etc.)
        #[arg(short, long)]
        voice: Option<String>,
        /// Playback volume (0.0 to 1.0)
        #[arg(long)]
        volume: Option<f32>,
        /// Route directly to a specific TTS adapter
        #[arg(long)]
        adapter: Option<String>,
        /// Spawn the target adapter in one-shot mode
        #[arg(long)]
        oneshot: bool,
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
    /// Calibrate the ambient noise floor and update the silence threshold
    Calibrate {
        /// Capture duration in milliseconds
        #[arg(long, default_value_t = 500)]
        duration_ms: u64,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Daemon { model_dir } => {
            let socket_path = paths::get_socket_path();
            let adapter_path = paths::get_adapter_path();
            daemon::run_daemon(model_dir, socket_path, adapter_path)?;
        }
        Commands::Mcp => {
            mcp::run()?;
        }

        Commands::Test { command } => match command {
            TestCommand::Speak {
                text,
                adapter,
                oneshot,
                voice,
                model,
            } => {
                send_speak_command(text, voice, None, adapter, oneshot, model);
            }
            other => {
                let cmd = match other {
                    TestCommand::Ping { name } => match name {
                        Some(n) if !n.trim().is_empty() => format!("TEST:PING:{}", n.trim()),
                        _ => "TEST:PING".to_string(),
                    },
                    TestCommand::Close => "TEST:CLOSE".to_string(),
                    TestCommand::Speak { .. } => unreachable!(),
                };
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("Daemon response: {}", resp.trim());
                }
            }
        },

        Commands::Adapter { name, action } => match action {
            Some(AdapterAction::Reload) => {
                let cmd = format!("ADAPTER:{}:RELOAD", name.trim());
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("{}", resp.trim());
                }
            }
            Some(AdapterAction::List) => {
                let cmd = "ADAPTER:LIST".to_string();
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("{}", resp.trim());
                }
            }
            Some(AdapterAction::Start { oneshot }) => {
                let mode = if oneshot { "ONESHOT" } else { "AUXILIARY" };
                let cmd = format!("ADAPTER:{}:START:{}", name.trim(), mode);
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("{}", resp.trim());
                }
            }
            Some(AdapterAction::Stop) => {
                let cmd = format!("ADAPTER:{}:STOP", name.trim());
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("{}", resp.trim());
                }
            }
            None if name.trim().eq_ignore_ascii_case("reload-config") => {
                if let Some(resp) = send_daemon_command("ADAPTER:RELOAD_CONFIG") {
                    println!("{}", resp.trim());
                }
            }
            None if name.trim().eq_ignore_ascii_case("list") => {
                let cmd = "ADAPTER:LIST".to_string();
                if let Some(resp) = send_daemon_command(&cmd) {
                    println!("{}", resp.trim());
                }
            }
            None => {
                eprintln!("Usage: voicy adapter <name> reload | voicy adapter reload-config");
            }
        },

        Commands::Stt { action } => {
            let cmd = match action {
                SttAction::List => "STT:LIST".to_string(),
                SttAction::Status => "STT:STATUS".to_string(),
                SttAction::Load { lang } => format!("STT:LOAD:{}", lang.trim().to_ascii_lowercase()),
                SttAction::Unload { lang } => {
                    format!("STT:UNLOAD:{}", lang.trim().to_ascii_lowercase())
                }
                SttAction::Use { lang } => {
                    format!("STT:USE:{}", lang.trim().to_ascii_lowercase())
                }
            };
            if let Some(resp) = send_daemon_command(&cmd) {
                print!("{}", resp);
                if !resp.ends_with('\n') {
                    println!();
                }
            }
        }

        Commands::Log {
            file,
            head,
            tail,
            level,
        } => {
            stream_daemon_logs(file, head, tail, &level)?;
        }
        Commands::Start { dictate, btw, slot } => {
            let cmd = build_recording_command("START", dictate, btw, slot);
            if let Some(resp) = send_daemon_command(&cmd) {
                let r = resp.trim();
                if r == "recording" {
                    println!("Recording started.");
                } else if r != "already_recording" {
                    println!("{}", r);
                }
            }
        }
        Commands::Stop => {
            if let Some(resp) = send_daemon_command("STOP") {
                let r = resp.trim();
                if r == "queued" {
                    println!("Recording stopped. Transcribing...");
                } else if r != "idle" {
                    println!("{}", r);
                }
            }
        }
        Commands::Toggle { dictate, btw, slot } => {
            let cmd = build_recording_command("TOGGLE", dictate, btw, slot);
            if let Some(resp) = send_daemon_command(&cmd) {
                let r = resp.trim();
                if r == "recording" {
                    println!("Recording started...");
                } else if r == "queued" {
                    println!("Recording stopped. Transcribing...");
                } else {
                    println!("{}", r);
                }
            }
        }
        Commands::Cancel => {
            if let Some(resp) = send_daemon_command("CANCEL") {
                match resp.trim() {
                    "canceled_recording" => println!("Recording canceled."),
                    "canceled_transcription" => println!("In-flight transcription canceled."),
                    "idle" => println!("Voicy is currently idle."),
                    other => println!("{}", other),
                }
            }
        }
        Commands::Target {
            destination,
            slot,
            rain,
        } => {
            if rain {
                // TODO: --rain only emits "hala rain!" and is slated for future removal
                let payload = comms::rain::RainMessage::greeting();
                match ipc::message_rain(&payload) {
                    Ok(()) => println!("{}", payload),
                    Err(e) => eprintln!("Error communicating with RAIN socket: {}", e),
                }
                return Ok(());
            }

            // misnomer for using "destination" for "clra" not a destination
            // voicy target <destination>=clra <slot>=None
            if let Some(ref dest) = destination {
                let trimmed = dest.trim();
                let special = if trimmed.eq_ignore_ascii_case("clra") {
                    Some("TARGET:CLR_ALL".to_string())
                } else if trimmed.eq_ignore_ascii_case("list") {
                    Some("TARGET:LIST".to_string())
                } else if trimmed.eq_ignore_ascii_case("clear") {
                    if let Some(s) = slot {
                        Some(format!("TARGET:CLR_SLOT:SLOT:{}", s))
                    } else {
                        Some("TARGET:CLR_PRIMARY".to_string())
                    }
                } else {
                    None
                };
                if let Some(cmd) = special {
                    if let Some(resp) = send_daemon_command(&cmd) {
                        print!("{}", resp);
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

            if let Some(resp) = send_daemon_command(&cmd) {
                print!("{}", resp);
            }
        }
        Commands::Status { short, json } => {
            let cmd = if short { "STATUS" } else { "STATUS_FULL" };
            match ipc::send_command(Sockets::Voicy, cmd) {
                Ok(resp) => {
                    let r = resp.trim();
                    if short || json {
                        println!("{}", r);
                    } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(r) {
                        host::status::print_status(&val);
                    } else {
                        println!("{}", r);
                    }
                }
                Err(e) => eprintln!("Error: voicy daemon is not running ({})", e),
            }
        }
        Commands::Watch => {
            watch_daemon_status()?;
        }
        Commands::Tts {
            text,
            stop,
            queue_free,
            voice,
            volume,
            adapter,
            oneshot,
        } => {
            if queue_free {
                send_daemon_ok("TTS_CLEAR_AND_STOP");
            } else if stop {
                send_daemon_ok("STOP_TTS");
            } else if let Some(t) = text {
                send_speak_command(t, voice, volume, adapter, oneshot, None);
            } else {
                eprintln!("Error: Please provide text to speak, or use --stop or --queue-free");
            }
        }
        Commands::Speak {
            text,
            voice,
            volume,
            adapter,
            oneshot,
        } => {
            send_speak_command(text, voice, volume, adapter, oneshot, None);
        }
        Commands::StopTts => {
            send_daemon_ok("STOP_TTS");
        }
        Commands::ListVoices => {
            if let Some(resp) = send_daemon_command("LIST_VOICES") {
                println!("{}", resp.trim());
            }
        }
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

            if let Some(resp) = send_daemon_command(cmd) {
                let r = resp.trim();
                if sub == "status" {
                    println!("{}", r);
                } else {
                    println!("Client mode: {}", r);
                }
            }
        }
        Commands::Dataset { target, action } => {
            let cmd = match (target.as_deref(), action.as_deref()) {
                (Some("audio"), Some("on")) => "DATASET:AUDIO:ON",
                (Some("audio"), Some("off")) => "DATASET:AUDIO:OFF",
                (Some("audio"), Some("status") | None) => "DATASET:AUDIO:STATUS",
                (Some("text"), Some("on")) => "DATASET:TEXT:ON",
                (Some("text"), Some("off")) => "DATASET:TEXT:OFF",
                (Some("text"), Some("status") | None) => "DATASET:TEXT:STATUS",
                (Some("status"), _) | (None, _) => "DATASET:STATUS",
                (Some(other), _) => {
                    eprintln!("Unknown dataset target: '{}'. Usage: voicy dataset [audio|text|status] [on|off]", other);
                    return Ok(());
                }
            };

            if let Some(resp) = send_daemon_command(cmd) {
                print!("{}", resp);
            }
        }
        Commands::Model { name } => {
            let cmd = match name {
                Some(ref n) => format!("MODEL:{}", n.trim()),
                None => "MODEL".to_string(),
            };
            if let Some(resp) = send_daemon_command(&cmd) {
                print!("{}", resp);
            }
        }
        Commands::Calibrate { duration_ms } => {
            let cmd = format!("CALIBRATE:{}", duration_ms);
            if let Some(resp) = send_daemon_command(&cmd) {
                let r = resp.trim();
                if let Some(value) = r.strip_prefix("calibrated:") {
                    println!("Calibrated silence threshold: {}", value);
                } else {
                    println!("{}", r);
                }
            }
        }
    }

    Ok(())
}

fn stream_daemon_logs(
    file: Option<PathBuf>,
    head: Option<usize>,
    tail: Option<usize>,
    level: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if head == Some(0) || tail == Some(0) {
        return Ok(());
    }

    let min_rank = parse_log_level(level);

    let socket_path = paths::get_socket_path();
    let mut stream = UnixStream::connect(&socket_path).map_err(|e| {
        format!(
            "Failed to connect to daemon at {}: {}. Is 'voicy daemon' running?",
            socket_path.display(),
            e
        )
    })?;
    stream.write_all(b"LOG_STREAM\n")?;
    stream.flush()?;

    let reader = BufReader::new(stream);

    if let Some(limit) = head {
        let mut count = 0usize;
        match file {
            Some(path) => {
                let mut log_file = OpenOptions::new().create(true).append(true).open(&path)?;
                for line in reader.lines() {
                    let line = line?;
                    if !log_line_passes(&line, min_rank) {
                        continue;
                    }
                    writeln!(log_file, "{}", line)?;
                    log_file.flush()?;
                    count += 1;
                    if count == limit {
                        break;
                    }
                }
            }
            None => {
                for line in reader.lines() {
                    let line = line?;
                    if !log_line_passes(&line, min_rank) {
                        continue;
                    }
                    println!("{}", line);
                    count += 1;
                    if count == limit {
                        break;
                    }
                }
            }
        }
        return Ok(());
    }

    if let Some(limit) = tail {
        if file.is_none() {
            let mut visible: VecDeque<String> = VecDeque::with_capacity(limit);
            for line in reader.lines() {
                let line = line?;
                if !log_line_passes(&line, min_rank) {
                    continue;
                }
                if visible.len() == limit {
                    visible.pop_front();
                }
                visible.push_back(line);

                print!("\x1b[2J\x1b[H");
                for visible_line in &visible {
                    println!("{}", visible_line);
                }
                std::io::stdout().flush()?;
            }
            return Ok(());
        }
    }

    match file {
        Some(path) => {
            let mut log_file = OpenOptions::new().create(true).append(true).open(&path)?;
            for line in reader.lines() {
                let line = line?;
                if !log_line_passes(&line, min_rank) {
                    continue;
                }
                writeln!(log_file, "{}", line)?;
                log_file.flush()?;
            }
        }
        None => {
            for line in reader.lines() {
                let line = line?;
                if !log_line_passes(&line, min_rank) {
                    continue;
                }
                println!("{}", line);
            }
        }
    }

    Ok(())
}

fn parse_log_level(level: &str) -> u8 {
    match level.trim().to_ascii_lowercase().as_str() {
        "error" => 1,
        "warn" | "warning" => 2,
        "info" => 3,
        "debug" => 4,
        _ => 3,
    }
}

fn log_line_passes(line: &str, min_rank: u8) -> bool {
    let rank = if line.contains("[ERROR]") {
        1
    } else if line.contains("[WARN]") {
        2
    } else if line.contains("[INFO]") {
        3
    } else if line.contains("[DEBUG]") {
        4
    } else {
        return true;
    };

    rank <= min_rank
}

fn send_daemon_command(cmd: &str) -> Option<String> {
    match ipc::send_command(Sockets::Voicy, cmd) {
        Ok(resp) => Some(resp),
        Err(e) => {
            eprintln!("Error communicating with voicy daemon: {}", e);
            None
        }
    }
}

fn send_daemon_ok(cmd: &str) {
    if let Some(resp) = send_daemon_command(cmd) {
        let r = resp.trim();
        if r != "ok" {
            println!("{}", r);
        }
    }
}

fn build_recording_command(action: &str, dictate: bool, btw: bool, slot: Option<u8>) -> String {
    let mut parts = vec![action];
    if btw {
        parts.push("BTW");
    } else if dictate {
        parts.push("DICTATE");
    }
    let mut cmd = parts.join(":");
    if let Some(s) = slot {
        cmd = format!("{}:SLOT:{}", cmd, s);
    }
    cmd
}

fn send_speak_command(
    text: String,
    voice: Option<String>,
    volume: Option<f32>,
    adapter: Option<String>,
    oneshot: bool,
    model: Option<String>,
) {
    let mut payload = serde_json::json!({
        "text": text,
        "voice": voice,
        "volume": volume,
        "adapter": adapter,
        "oneshot": oneshot,
    });
    if let Some(m) = model {
        payload["model"] = serde_json::Value::String(m);
    }
    send_daemon_ok(&format!("SPEAK:{}", payload));
}

fn watch_daemon_status() -> Result<(), Box<dyn std::error::Error>> {
    let mut last_state = String::new();

    loop {
        let current_state = match ipc::send_command(Sockets::Voicy, "STATUS") {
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
