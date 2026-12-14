// Remote WebSocket bridge between the daemon and the Voicy mobile/desktop clients.
// NOTE: `src/daemon.rs` depends on the public items below staying source-compatible.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::protocol::WebSocket;
use tungstenite::{accept, Message};

use crate::host::target::TargetState;

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type")]
pub enum ClientInMessage {
    #[serde(rename = "DELIVER_TEXT")]
    DeliverText {
        text: String,
        #[serde(default)]
        is_btw: bool,
        #[serde(default)]
        is_dictate: bool,
        #[serde(default)]
        slot: Option<u8>,
        #[serde(default)]
        target: Option<String>,
        #[serde(default = "default_true")]
        press_enter: bool,
    },
    #[serde(rename = "KEY_PRESS")]
    KeyPress {
        key: String,
        #[serde(default)]
        is_dictate: bool,
        #[serde(default)]
        slot: Option<u8>,
        #[serde(default)]
        target: Option<String>,
    },
    #[serde(rename = "CLIENT_STATE")]
    ClientState { state: String },
    #[serde(rename = "SET_TTS_ROUTING")]
    SetTtsRouting { route_to_phone: bool },
    #[serde(rename = "ACTION")]
    Action {
        action: String,
        #[serde(default)]
        payload: Option<Value>,
        #[serde(default)]
        request_id: Option<String>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type")]
pub enum DaemonOutMessage {
    #[serde(rename = "STATUS_UPDATE")]
    StatusUpdate {
        target: Option<String>,
        #[serde(rename = "is_btw")]
        is_btw: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        target_name: Option<String>,
    },
    #[serde(rename = "CLIENT_STATUS")]
    ClientStatus { enabled: bool },
    #[serde(rename = "STATE_UPDATE")]
    StateUpdate { state: String },
    #[serde(rename = "TTS_PROMPT")]
    TtsPrompt { text: String },
    #[serde(rename = "TARGETS_UPDATE")]
    TargetsUpdate {
        primary: Option<String>,
        slots: HashMap<u8, String>,
        pane_names: HashMap<String, String>,
    },
    #[serde(rename = "ACTION_RESULT")]
    ActionResult {
        action: String,
        success: bool,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
}

pub struct SharedDaemonState {
    pub client_mode_enabled: AtomicBool,
    pub client_connected: AtomicBool,
    pub route_tts_to_phone: AtomicBool,
    pub client_active_state: Mutex<String>,
    pub input_lock: Mutex<()>,
    pub active_target: Arc<Mutex<Option<String>>>,
    pub is_typing: Arc<AtomicBool>,
    pub log_file: Option<PathBuf>,
    pub socket_path: PathBuf,
}

pub struct WsServer {
    clients: Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    state: Arc<SharedDaemonState>,
}

impl WsServer {
    pub fn new(state: Arc<SharedDaemonState>) -> Self {
        Self {
            clients: Arc::new(Mutex::new(HashMap::new())),
            state,
        }
    }

    pub fn start(&self, port: u16) -> Result<(), Box<dyn std::error::Error>> {
        let addr = format!("0.0.0.0:{}", port);
        let listener = TcpListener::bind(&addr)?;
        crate::log_info!("[voicy] [ws] WebSocket server listening on {}", addr);

        let clients_map = Arc::clone(&self.clients);
        let state = Arc::clone(&self.state);

        thread::spawn(move || {
            let mut client_id_seq = 0usize;
            for stream in listener.incoming() {
                match stream {
                    Ok(tcp_stream) => {
                        let _ = tcp_stream.set_nodelay(true);
                        let _ = tcp_stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = tcp_stream.set_write_timeout(Some(Duration::from_millis(500)));

                        match accept(tcp_stream) {
                            Ok(mut ws) => {
                                client_id_seq += 1;
                                let id = client_id_seq;
                                crate::log_info!("[voicy] [ws] New client #{} connected", id);
                                state.client_connected.store(true, Ordering::SeqCst);

                                // Send initial state snapshot to the freshly connected client.
                                let initial_target =
                                    state.active_target.lock().ok().and_then(|t| t.clone());
                                let resolved_panes = resolve_pane_names();
                                let initial_target_name = initial_target
                                    .as_ref()
                                    .and_then(|id| resolved_panes.get(id).cloned());
                                let status_msg = DaemonOutMessage::StatusUpdate {
                                    target: initial_target.clone(),
                                    is_btw: false,
                                    target_name: initial_target_name,
                                };
                                let client_status_msg = DaemonOutMessage::ClientStatus {
                                    enabled: state.client_mode_enabled.load(Ordering::SeqCst),
                                };
                                let initial_slots = TargetState::load().slots;
                                let targets_msg = DaemonOutMessage::TargetsUpdate {
                                    primary: initial_target.clone(),
                                    slots: initial_slots.clone(),
                                    pane_names: pane_names_for_targets(
                                        &resolved_panes,
                                        &initial_target,
                                        &initial_slots,
                                    ),
                                };
                                let initial_client_state = state
                                    .client_active_state
                                    .lock()
                                    .ok()
                                    .map(|s| s.clone())
                                    .unwrap_or_else(|| "idle".to_string());
                                let state_msg = DaemonOutMessage::StateUpdate {
                                    state: initial_client_state,
                                };

                                if let Ok(json) = serde_json::to_string(&status_msg) {
                                    let _ = ws.send(Message::Text(json.into()));
                                }
                                if let Ok(json) = serde_json::to_string(&client_status_msg) {
                                    let _ = ws.send(Message::Text(json.into()));
                                }
                                if let Ok(json) = serde_json::to_string(&targets_msg) {
                                    let _ = ws.send(Message::Text(json.into()));
                                }
                                if let Ok(json) = serde_json::to_string(&state_msg) {
                                    let _ = ws.send(Message::Text(json.into()));
                                }

                                if let Ok(mut clients) = clients_map.lock() {
                                    clients.insert(id, ws);
                                }

                                let state_clone = Arc::clone(&state);
                                let clients_for_worker = Arc::clone(&clients_map);

                                thread::spawn(move || loop {
                                    let msg_opt = {
                                        let mut map = match clients_for_worker.lock() {
                                            Ok(m) => m,
                                            Err(_) => break,
                                        };
                                        if let Some(ws_ref) = map.get_mut(&id) {
                                            match ws_ref.read() {
                                                Ok(m) => Some(Ok(m)),
                                                Err(tungstenite::Error::Io(ref e))
                                                    if e.kind()
                                                        == std::io::ErrorKind::WouldBlock
                                                        || e.kind()
                                                            == std::io::ErrorKind::TimedOut =>
                                                {
                                                    None
                                                }
                                                Err(e) => Some(Err(e)),
                                            }
                                        } else {
                                            break;
                                        }
                                    };

                                    match msg_opt {
                                        Some(Ok(Message::Text(txt))) => {
                                            handle_client_message(
                                                &txt,
                                                id,
                                                &clients_for_worker,
                                                &state_clone,
                                            );
                                        }
                                        Some(Ok(Message::Close(_))) | Some(Err(_)) => {
                                            crate::log_info!("[voicy] [ws] Client #{} disconnected", id);
                                            if let Ok(mut map) = clients_for_worker.lock() {
                                                map.remove(&id);
                                                if map.is_empty() {
                                                    state_clone
                                                        .client_connected
                                                        .store(false, Ordering::SeqCst);
                                                    if let Ok(mut st) =
                                                        state_clone.client_active_state.lock()
                                                    {
                                                        *st = "idle".to_string();
                                                    }
                                                }
                                            }
                                            break;
                                        }
                                        Some(Ok(Message::Ping(p))) => {
                                            if let Ok(mut map) = clients_for_worker.lock() {
                                                if let Some(ws_ref) = map.get_mut(&id) {
                                                    let _ = ws_ref.send(Message::Pong(p));
                                                }
                                            }
                                        }
                                        _ => {
                                            thread::sleep(Duration::from_millis(50));
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                crate::log_warn!("[voicy] [ws] Handshake error: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        crate::log_warn!("[voicy] [ws] Incoming TCP connection error: {}", e);
                    }
                }
            }
        });

        Ok(())
    }

    pub fn broadcast(&self, msg: &DaemonOutMessage) {
        if let Ok(json) = serde_json::to_string(msg) {
            if let Ok(mut clients) = self.clients.lock() {
                clients.retain(|_id, ws| ws.send(Message::Text(json.clone().into())).is_ok());
            }
        }
    }
}

// =-=-=-=-=-=-=-= [ CLIENT SEND HELPERS ] =-=-=-=-=-=-=-=

fn send_to_client(
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    client_id: usize,
    msg: &DaemonOutMessage,
) {
    if let Ok(json) = serde_json::to_string(msg) {
        if let Ok(mut map) = clients.lock() {
            if let Some(ws) = map.get_mut(&client_id) {
                let _ = ws.send(Message::Text(json.into()));
            }
        }
    }
}

fn broadcast_msg(
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    msg: &DaemonOutMessage,
) {
    if let Ok(json) = serde_json::to_string(msg) {
        if let Ok(mut map) = clients.lock() {
            map.retain(|_id, ws| ws.send(Message::Text(json.clone().into())).is_ok());
        }
    }
}

// =-=-=-=-=-=-=-= [ TARGET RESOLUTION & KEY NORMALIZATION ] =-=-=-=-=-=-=-=

enum ResolvedTarget {
    Dictate,
    Target(Option<String>),
    InvalidSlot(u8),
}

fn resolve_target(
    is_dictate: bool,
    target: Option<&str>,
    slot: Option<u8>,
    state: &SharedDaemonState,
) -> ResolvedTarget {
    if is_dictate {
        return ResolvedTarget::Dictate;
    }

    if let Some(t) = target {
        if !t.trim().is_empty() {
            return ResolvedTarget::Target(Some(t.trim().to_string()));
        }
    }

    if let Some(s) = slot {
        let ts = TargetState::load();
        return match ts.get_slot(s).cloned() {
            Some(t) => ResolvedTarget::Target(Some(t)),
            None => ResolvedTarget::InvalidSlot(s),
        };
    }

    let active = state.active_target.lock().ok().and_then(|t| t.clone());
    ResolvedTarget::Target(active)
}

fn normalize_key_for_tmux(raw: &str) -> &str {
    match raw.trim().to_lowercase().as_str() {
        "enter" | "return" => "Enter",
        "backspace" | "bspace" => "BSpace",
        "tab" => "Tab",
        "escape" | "esc" => "Escape",
        "arrowup" | "up" => "Up",
        "arrowdown" | "down" => "Down",
        "arrowleft" | "left" => "Left",
        "arrowright" | "right" => "Right",
        "ctrl+c" | "c-c" => "C-c",
        "ctrl+d" | "c-d" => "C-d",
        "ctrl+z" | "c-z" => "C-z",
        "ctrl+l" | "c-l" => "C-l",
        "alt+m" | "m-m" => "M-m",
        _ => raw,
    }
}

fn desktop_display_env(cmd: &mut Command) {
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| {
            std::env::var("XDG_RUNTIME_DIR").ok().and_then(|runtime_dir| {
                ["wayland-1", "wayland-0"]
                    .iter()
                    .find(|name| PathBuf::from(&runtime_dir).join(name).exists())
                    .map(|name| (*name).to_string())
            })
        });

    if let Some(disp) = wayland_display {
        cmd.env("WAYLAND_DISPLAY", disp);
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    }
    if let Ok(x11_display) = std::env::var("DISPLAY") {
        cmd.env("DISPLAY", x11_display);
    }
}

/// Splits a normalized key into (wtype modifiers, key name for wtype).
fn split_key_for_desktop(key: &str) -> (Vec<&'static str>, String) {
    match key {
        "C-c" => (vec!["ctrl"], "c".to_string()),
        "C-d" => (vec!["ctrl"], "d".to_string()),
        "C-z" => (vec!["ctrl"], "z".to_string()),
        "C-l" => (vec!["ctrl"], "l".to_string()),
        "M-m" => (vec!["alt"], "m".to_string()),
        "Enter" => (vec![], "Return".to_string()),
        "BSpace" => (vec![], "BackSpace".to_string()),
        other => (vec![], other.to_string()),
    }
}

/// Maps a normalized key to raw Linux evdev press/release pairs for `ydotool key`.
fn split_key_for_ydotool(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "Enter" => Some(&["28:1", "28:0"]),
        "Escape" => Some(&["1:1", "1:0"]),
        "Tab" => Some(&["15:1", "15:0"]),
        "BSpace" => Some(&["14:1", "14:0"]),
        "Up" => Some(&["103:1", "103:0"]),
        "Down" => Some(&["108:1", "108:0"]),
        "Left" => Some(&["105:1", "105:0"]),
        "Right" => Some(&["106:1", "106:0"]),
        "C-c" => Some(&["29:1", "46:1", "46:0", "29:0"]),
        "C-d" => Some(&["29:1", "32:1", "32:0", "29:0"]),
        "C-z" => Some(&["29:1", "44:1", "44:0", "29:0"]),
        "C-l" => Some(&["29:1", "38:1", "38:0", "29:0"]),
        "M-m" => Some(&["56:1", "50:1", "50:0", "56:0"]),
        _ => None,
    }
}

fn send_desktop_key(key: &str) -> Result<(), String> {
    let (mods, name) = split_key_for_desktop(key);

    // 1. Try wtype (Wayland wlroots compositor default: Hyprland, Sway, River)
    let mut wtype_cmd = Command::new("wtype");
    desktop_display_env(&mut wtype_cmd);
    for modifier in &mods {
        wtype_cmd.arg("-M").arg(modifier);
    }
    wtype_cmd.arg("-k").arg(&name);
    if let Ok(status) = wtype_cmd.status() {
        if status.success() {
            return Ok(());
        }
    }

    // 2. Fall back to ydotool (evdev/uinput; works without a compositor protocol)
    if let Some(seq) = split_key_for_ydotool(key) {
        let mut ydo_cmd = Command::new("ydotool");
        desktop_display_env(&mut ydo_cmd);
        ydo_cmd.arg("key").args(seq);
        if let Ok(status) = ydo_cmd.status() {
            if status.success() {
                return Ok(());
            }
        }
    }

    // 3. Fallback to xdotool (X11 environments)
    let combo = if mods.is_empty() {
        name.clone()
    } else {
        format!("{}+{}", mods.join("+"), name)
    };
    let mut xdo_cmd = Command::new("xdotool");
    desktop_display_env(&mut xdo_cmd);
    xdo_cmd.arg("key").arg(&combo);
    match xdo_cmd.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "Failed to simulate key '{}': xdotool exited with code {:?}",
            key,
            status.code()
        )),
        Err(e) => Err(format!(
            "Failed to simulate key '{}': neither wtype nor xdotool is available ({})",
            key, e
        )),
    }
}

// =-=-=-=-=-=-=-= [ CLIENT MESSAGE HANDLING ] =-=-=-=-=-=-=-=

fn handle_client_message(
    json_str: &str,
    client_id: usize,
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    state: &SharedDaemonState,
) {
    if let Ok(msg) = serde_json::from_str::<ClientInMessage>(json_str) {
        match msg {
            ClientInMessage::DeliverText {
                text,
                is_btw,
                is_dictate,
                slot,
                target,
                press_enter,
            } => {
                crate::log_info!(
                    "[voicy] [ws] Received text delivery from client (len: {}, btw: {}, dictate: {}, slot: {:?})",
                    text.len(),
                    is_btw,
                    is_dictate,
                    slot
                );
                let _lock = state.input_lock.lock();

                // Resolve `__VOICY_RESEND__` here so the placeholder is never handed
                // to delivery modes (dictate / slot / none) that would type it literally.
                let is_resend = text.trim() == "__VOICY_RESEND__";
                let (effective_text, run_postprocess, effective_btw) = if is_resend {
                    match crate::host::output::get_last_delivered() {
                        Some(prev) => (prev, false, false),
                        None => {
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "resend".to_string(),
                                    success: false,
                                    message: "No previous message recorded to resend".to_string(),
                                    request_id: None,
                                },
                            );
                            return;
                        }
                    }
                } else {
                    (text, true, is_btw)
                };

                let (is_dictate_eff, target_str) =
                    match resolve_target(is_dictate, target.as_deref(), slot, state) {
                        ResolvedTarget::Dictate => (true, None),
                        ResolvedTarget::Target(t) => (false, t),
                        ResolvedTarget::InvalidSlot(s) => {
                            crate::utils::sound::play_rejected_sound();
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "deliver_text".to_string(),
                                    success: false,
                                    message: format!(
                                        "There are no targets attached to target {}.",
                                        s
                                    ),
                                    request_id: None,
                                },
                            );
                            if let Ok(mut st) = state.client_active_state.lock() {
                                *st = "idle".to_string();
                            }
                            state.is_typing.store(false, Ordering::SeqCst);
                            return;
                        }
                    };

                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = "typing".to_string();
                }
                state.is_typing.store(true, Ordering::SeqCst);
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: "typing".to_string(),
                    },
                );

                crate::host::output::deliver_text_with_mode(
                    &effective_text,
                    is_dictate_eff,
                    effective_btw,
                    run_postprocess,
                    target_str.as_deref(),
                    state.log_file.as_deref(),
                    false,
                );

                if press_enter {
                    crate::host::output::press_enter_key(
                        is_dictate_eff,
                        target_str.as_deref(),
                    );
                }

                crate::utils::sound::play_delivered_sound();

                state.is_typing.store(false, Ordering::SeqCst);
                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = "idle".to_string();
                }
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: "idle".to_string(),
                    },
                );
            }
            ClientInMessage::KeyPress {
                key,
                is_dictate,
                slot,
                target,
            } => {
                crate::log_info!("[voicy] [ws] Received key press: {}", key);
                let _lock = state.input_lock.lock();

                let target_owned =
                    match resolve_target(is_dictate, target.as_deref(), slot, state) {
                        ResolvedTarget::Dictate => None,
                        ResolvedTarget::Target(t) => t,
                        ResolvedTarget::InvalidSlot(s) => {
                            send_to_client(
                                clients,
                                client_id,
                                &DaemonOutMessage::ActionResult {
                                    action: "key_press".to_string(),
                                    success: false,
                                    message: format!(
                                        "There are no targets attached to target {}.",
                                        s
                                    ),
                                    request_id: None,
                                },
                            );
                            return;
                        }
                    };

                let norm_key = normalize_key_for_tmux(&key).to_string();
                let tmux_target = target_owned
                    .as_deref()
                    .filter(|t| *t != "none" && !t.is_empty());

                let result = match tmux_target {
                    Some(t) => crate::host::tmux::send_key(t, &norm_key),
                    None => send_desktop_key(&norm_key),
                };

                if let Err(e) = result {
                    send_to_client(
                        clients,
                        client_id,
                        &DaemonOutMessage::ActionResult {
                            action: "key_press".to_string(),
                            success: false,
                            message: e,
                            request_id: None,
                        },
                    );
                }
            }
            ClientInMessage::ClientState { state: client_st } => {
                crate::log_info!("[voicy] [ws] Client state update: {}", client_st);
                let lower = client_st.trim().to_lowercase();
                if let Ok(mut st) = state.client_active_state.lock() {
                    *st = lower.clone();
                }
                let mapped = match lower.as_str() {
                    "listening" => "client_listening",
                    "transmitting" => "client_transmitting",
                    "response" => "response",
                    _ => "idle",
                };
                broadcast_msg(
                    clients,
                    &DaemonOutMessage::StateUpdate {
                        state: mapped.to_string(),
                    },
                );
            }
            ClientInMessage::SetTtsRouting { route_to_phone } => {
                crate::log_info!(
                    "[voicy] [ws] Setting route_tts_to_phone: {}",
                    route_to_phone
                );
                state
                    .route_tts_to_phone
                    .store(route_to_phone, Ordering::SeqCst);
            }
            ClientInMessage::Action {
                action,
                payload,
                request_id,
            } => {
                crate::log_info!("[voicy] [ws] Executing action: {}", action);
                let (success, message) =
                    dispatch_action(&action, payload.as_ref(), state, clients);
                crate::log_info!(
                    "[voicy] [ws] Action '{}' result: {} ({})",
                    action,
                    if success { "success" } else { "failed" },
                    message
                );
                send_to_client(
                    clients,
                    client_id,
                    &DaemonOutMessage::ActionResult {
                        action,
                        success,
                        message,
                        request_id,
                    },
                );
            }
        }
    }
}

// =-=-=-=-=-=-=-= [ ACTION DISPATCHER ] =-=-=-=-=-=-=-=

fn ipc(state: &SharedDaemonState, cmd: &str) -> Result<String, String> {
    crate::comms::ipc::send_command_to_path(&state.socket_path, cmd).map_err(|e| e.to_string())
}

fn payload_str(payload: Option<&Value>, key: &str) -> Option<String> {
    payload
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn payload_u8(payload: Option<&Value>, key: &str) -> Option<u8> {
    payload
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_u64())
        .and_then(|n| u8::try_from(n).ok())
}

fn payload_bool(payload: Option<&Value>) -> Option<bool> {
    match payload {
        Some(Value::Bool(b)) => Some(*b),
        Some(v) => v.get("enabled").and_then(|e| e.as_bool()),
        None => None,
    }
}

fn normalize_target_dest(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("clear")
        || trimmed.eq_ignore_ascii_case("null")
    {
        "none".to_string()
    } else {
        trimmed.to_string()
    }
}

fn snapshot_json(primary: &Option<String>, slots: &HashMap<u8, String>) -> String {
    serde_json::json!({
        "primary": primary,
        "slots": slots,
    })
    .to_string()
}

pub(crate) fn resolve_pane_names() -> HashMap<String, String> {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{pane_title}\t#{pane_current_command}",
        ])
        .output();

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut names = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let pane_id = match parts.next().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => id,
            None => continue,
        };
        let label = parts.next().unwrap_or("").trim();
        let title = parts.next().unwrap_or("").trim();
        let command = parts.next().unwrap_or("").trim();

        let name = if !title.is_empty() {
            title.to_string()
        } else if !command.is_empty() {
            format!("{} ({})", label, command)
        } else {
            label.to_string()
        };
        names.insert(pane_id.to_string(), name);
    }
    names
}

fn pane_names_for_targets(
    resolved: &HashMap<String, String>,
    primary: &Option<String>,
    slots: &HashMap<u8, String>,
) -> HashMap<String, String> {
    let mut pane_names = HashMap::new();
    if let Some(id) = primary {
        if let Some(name) = resolved.get(id) {
            pane_names.insert(id.clone(), name.clone());
        }
    }
    for id in slots.values() {
        if let Some(name) = resolved.get(id) {
            pane_names.insert(id.clone(), name.clone());
        }
    }
    pane_names
}

fn broadcast_targets(
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    primary: &Option<String>,
    slots: &HashMap<u8, String>,
) {
    let resolved = resolve_pane_names();
    let pane_names = pane_names_for_targets(&resolved, primary, slots);
    broadcast_msg(
        clients,
        &DaemonOutMessage::TargetsUpdate {
            primary: primary.clone(),
            slots: slots.clone(),
            pane_names,
        },
    );
}

fn current_snapshot(
    state: &SharedDaemonState,
) -> (Option<String>, HashMap<u8, String>) {
    let ts = TargetState::load();
    let primary = state.active_target.lock().ok().and_then(|t| t.clone());
    (primary, ts.slots)
}

fn load_voices_json() -> Option<String> {
    for path in crate::paths::get_voices_json_paths() {
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(voices) = serde_json::from_str::<Vec<Value>>(&content) {
                    let list: Vec<Value> = voices
                        .iter()
                        .map(|v| {
                            serde_json::json!({
                                "name": v["name"].as_str().unwrap_or("Unknown"),
                                "description": v["description"].as_str().unwrap_or(""),
                            })
                        })
                        .collect();
                    return Some(Value::Array(list).to_string());
                }
            }
        }
    }
    None
}

fn parse_voices_text(text: &str) -> Value {
    let list: Vec<Value> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("- ")?;
            let (name, description) = rest.split_once(':').unwrap_or((rest, ""));
            let name = name.trim();
            if name.is_empty() || name.starts_with("Error") {
                return None;
            }
            Some(serde_json::json!({
                "name": name,
                "description": description.trim(),
            }))
        })
        .collect();
    Value::Array(list)
}

fn dataset_flags_from_status(resp: &str) -> Option<Value> {
    let val: Value = serde_json::from_str(resp.trim()).ok()?;
    let dataset = val.get("dataset")?;
    Some(serde_json::json!({
        "audio_enabled": dataset.get("audio_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        "text_enabled": dataset.get("text_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
    }))
}

fn list_tmux_panes() -> String {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{pane_current_command}\t#{?pane_active,1,0}\t#{pane_title}",
        ])
        .output();

    match output {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let panes: Vec<Value> = stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split('\t');
                    let id = parts.next()?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let label = parts.next().unwrap_or("").trim();
                    let command = parts.next().unwrap_or("").trim();
                    let active = parts.next().unwrap_or("0").trim() == "1";
                    let title = parts.next().unwrap_or("").trim();
                    Some(serde_json::json!({
                        "id": id,
                        "label": label,
                        "command": command,
                        "active": active,
                        "title": title,
                    }))
                })
                .collect();
            Value::Array(panes).to_string()
        }
        _ => "[]".to_string(),
    }
}

fn dispatch_action(
    action: &str,
    payload: Option<&Value>,
    state: &SharedDaemonState,
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
) -> (bool, String) {
    let normalized = action.trim().to_lowercase();
    match normalized.as_str() {
        "stop_tts" | "stop-tts" | "tts_stop" => match ipc(state, "STOP_TTS") {
            Ok(resp) => (true, resp.trim().to_string()),
            Err(e) => (false, e),
        },
        "queue_free" | "queue-free" | "tts_clear" | "clear_tts" => {
            match ipc(state, "TTS_CLEAR_AND_STOP") {
                Ok(resp) => (true, resp.trim().to_string()),
                Err(e) => (false, e),
            }
        }
        "speak" => {
            let cmd = match payload {
                Some(Value::String(s)) => format!("SPEAK:{}", s),
                Some(val) => format!("SPEAK:{}", val),
                None => return (false, "Missing payload for speak action".to_string()),
            };
            match ipc(state, &cmd) {
                Ok(resp) => (true, resp.trim().to_string()),
                Err(e) => (false, e),
            }
        }
        "status" | "status_full" => match ipc(state, "STATUS_FULL") {
            Ok(resp) => {
                let trimmed = resp.trim();
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(mut val) => {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert(
                                "client_mode_enabled".to_string(),
                                Value::Bool(state.client_mode_enabled.load(Ordering::SeqCst)),
                            );
                            obj.insert(
                                "client_connected".to_string(),
                                Value::Bool(state.client_connected.load(Ordering::SeqCst)),
                            );
                            obj.insert(
                                "route_tts_to_phone".to_string(),
                                Value::Bool(state.route_tts_to_phone.load(Ordering::SeqCst)),
                            );
                        }
                        (true, val.to_string())
                    }
                    Err(_) => (true, trimmed.to_string()),
                }
            }
            Err(e) => (false, e),
        },
        "list_voices" => {
            if let Some(json) = load_voices_json() {
                return (true, json);
            }
            match ipc(state, "LIST_VOICES") {
                Ok(resp) => (true, parse_voices_text(&resp).to_string()),
                Err(e) => (false, e),
            }
        }
        "target_list" => {
            let (primary, slots) = current_snapshot(state);
            (true, snapshot_json(&primary, &slots))
        }
        "target_set" => {
            let Some(raw_target) = payload_str(payload, "target") else {
                return (false, "Missing payload for target_set action".to_string());
            };
            let dest = normalize_target_dest(&raw_target);
            match ipc(state, &format!("TARGET:{}", dest)) {
                Ok(resp) => {
                    let (primary, slots) = current_snapshot(state);
                    broadcast_targets(clients, &primary, &slots);
                    crate::log_info!("[voicy] [ws] target_set -> {}", resp.trim());
                    (true, snapshot_json(&primary, &slots))
                }
                Err(e) => (false, e),
            }
        }
        "target_slot_set" => {
            let slot = payload_u8(payload, "slot");
            let raw_target = payload_str(payload, "target");
            match (slot, raw_target) {
                (Some(slot), Some(raw_target)) => {
                    let dest = normalize_target_dest(&raw_target);
                    match ipc(state, &format!("TARGET:{}:SLOT:{}", dest, slot)) {
                        Ok(resp) => {
                            let (primary, slots) = current_snapshot(state);
                            broadcast_targets(clients, &primary, &slots);
                            crate::log_info!("[voicy] [ws] target_slot_set -> {}", resp.trim());
                            (true, snapshot_json(&primary, &slots))
                        }
                        Err(e) => (false, e),
                    }
                }
                _ => (false, "Missing payload for target_slot_set action".to_string()),
            }
        }
        "target_slot_clear" => {
            let Some(slot) = payload_u8(payload, "slot") else {
                return (false, "Missing payload for target_slot_clear action".to_string());
            };
            match ipc(state, &format!("TARGET:none:SLOT:{}", slot)) {
                Ok(resp) => {
                    let (primary, slots) = current_snapshot(state);
                    broadcast_targets(clients, &primary, &slots);
                    crate::log_info!("[voicy] [ws] target_slot_clear -> {}", resp.trim());
                    (true, snapshot_json(&primary, &slots))
                }
                Err(e) => (false, e),
            }
        }
        "target_clear_all" => match ipc(state, "TARGET:CLR_ALL") {
            Ok(resp) => {
                let empty_slots: HashMap<u8, String> = HashMap::new();
                broadcast_targets(clients, &None, &empty_slots);
                crate::log_info!("[voicy] [ws] target_clear_all -> {}", resp.trim());
                (
                    true,
                    serde_json::json!({ "primary": null, "slots": {} }).to_string(),
                )
            }
            Err(e) => (false, e),
        },
        "list_tmux_panes" => (true, list_tmux_panes()),
        "list_models" => match ipc(state, "MODEL") {
            Ok(resp) => {
                let mut active = String::new();
                let mut available: Vec<String> = Vec::new();
                for line in resp.lines() {
                    let line = line.trim();
                    if let Some(rest) = line.strip_prefix("Active STT model:") {
                        active = rest.trim().to_string();
                    } else if let Some(rest) = line.strip_prefix("Available models:") {
                        available = rest
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                }
                (
                    true,
                    serde_json::json!({ "active": active, "available": available }).to_string(),
                )
            }
            Err(e) => (false, e),
        },
        "set_model" => {
            let Some(name) = payload_str(payload, "name") else {
                return (false, "Missing payload for set_model action".to_string());
            };
            match ipc(state, &format!("MODEL:{}", name.trim())) {
                Ok(resp) => {
                    let trimmed = resp.trim().to_string();
                    let success = trimmed.starts_with("Successfully switched");
                    (success, trimmed)
                }
                Err(e) => (false, e),
            }
        }
        "dataset_status" => match ipc(state, "STATUS_FULL") {
            Ok(resp) => match dataset_flags_from_status(&resp) {
                Some(flags) => (true, flags.to_string()),
                None => (true, resp.trim().to_string()),
            },
            Err(e) => (false, e),
        },
        "dataset_audio" => {
            let Some(enabled) = payload_bool(payload) else {
                return (false, "Missing payload for dataset_audio action".to_string());
            };
            let cmd = if enabled {
                "DATASET:AUDIO:ON"
            } else {
                "DATASET:AUDIO:OFF"
            };
            match ipc(state, cmd) {
                Ok(resp) => {
                    let message = ipc(state, "STATUS_FULL")
                        .ok()
                        .and_then(|status| dataset_flags_from_status(&status))
                        .map(|flags| flags.to_string())
                        .unwrap_or_else(|| resp.trim().to_string());
                    (true, message)
                }
                Err(e) => (false, e),
            }
        }
        "dataset_text" => {
            let Some(enabled) = payload_bool(payload) else {
                return (false, "Missing payload for dataset_text action".to_string());
            };
            let cmd = if enabled {
                "DATASET:TEXT:ON"
            } else {
                "DATASET:TEXT:OFF"
            };
            match ipc(state, cmd) {
                Ok(resp) => {
                    let message = ipc(state, "STATUS_FULL")
                        .ok()
                        .and_then(|status| dataset_flags_from_status(&status))
                        .map(|flags| flags.to_string())
                        .unwrap_or_else(|| resp.trim().to_string());
                    (true, message)
                }
                Err(e) => (false, e),
            }
        }
        _ => (
            false,
            format!(
                "Unsupported action '{}': remote clients may not trigger desktop microphone commands",
                action
            ),
        ),
    }
}
