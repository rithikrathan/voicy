// Remote WebSocket bridge between the daemon and the Voicy mobile/desktop clients.
// NOTE: `src/daemon.rs` depends on the public items below staying source-compatible.

mod actions;
mod keys;
mod messages;
mod panes;
mod protocol;

use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::protocol::WebSocket;
use tungstenite::{accept, Message};

use crate::host::target::TargetState;

use messages::handle_client_message;
use panes::pane_names_for_targets;

pub use protocol::{ClientInMessage, DaemonOutMessage};
pub(crate) use panes::resolve_pane_names;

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

#[derive(Clone)]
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
