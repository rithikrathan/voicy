// Remote WebSocket bridge between the daemon and the Voicy mobile/desktop clients.
// NOTE: `src/daemon.rs` depends on the public items below staying source-compatible.

mod actions;
mod dataset;
mod keys;
mod messages;
mod panes;
mod protocol;

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::{accept_hdr, Message};

use crate::adapters::pipeline::PipelineRouter;
use crate::host::target::TargetState;

use dataset::{spawn_upload_worker, UploadCmd};
use messages::handle_client_message;
use panes::pane_names_for_targets;

pub use protocol::{
    ClientInMessage, DaemonOutMessage, DatasetFailedEntry, DatasetVerifiedEntry,
};
pub(crate) use panes::resolve_pane_names;

pub(super) type ClientSender = Sender<String>;
pub(super) type ClientMap = Arc<Mutex<HashMap<usize, ClientSender>>>;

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
    pub ws_auth_token: String,
    pub dataset_audio_dir: PathBuf,
    pub pipeline: Arc<OnceLock<Arc<PipelineRouter>>>,
    pub dataset_commit_lock: Arc<Mutex<()>>,
}

#[derive(Clone)]
pub struct WsServer {
    clients: ClientMap,
    state: Arc<SharedDaemonState>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn send_initial_snapshot(tx: &ClientSender, state: &SharedDaemonState) {
    let initial_target = state.active_target.lock().ok().and_then(|t| t.clone());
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
        pane_names: pane_names_for_targets(&resolved_panes, &initial_target, &initial_slots),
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

    for msg in [&status_msg, &client_status_msg, &targets_msg, &state_msg] {
        if let Ok(json) = serde_json::to_string(msg) {
            let _ = tx.send(json);
        }
    }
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
        self.start_on(&addr)?;
        Ok(())
    }

    pub fn start_on(&self, addr: &str) -> Result<SocketAddr, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        crate::log_info!("[voicy] [ws] WebSocket server listening on {}", local_addr);

        let clients_map = Arc::clone(&self.clients);
        let state = Arc::clone(&self.state);

        thread::spawn(move || {
            let mut client_id_seq = 0usize;
            for stream in listener.incoming() {
                match stream {
                    Ok(tcp_stream) => {
                        let _ = tcp_stream.set_nodelay(true);
                        let _ = tcp_stream.set_read_timeout(Some(Duration::from_millis(20)));
                        let _ = tcp_stream.set_write_timeout(Some(Duration::from_millis(500)));

                        let expected_token = state.ws_auth_token.clone();
                        let query_authed = Arc::new(AtomicBool::new(expected_token.is_empty()));
                        let query_authed_cb = Arc::clone(&query_authed);

                        let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                            if !expected_token.is_empty() {
                                if let Some(tok) = extract_query_token(req.uri().query()) {
                                    if constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) {
                                        query_authed_cb.store(true, Ordering::SeqCst);
                                    }
                                }
                            }
                            Ok(resp)
                        };

                        match accept_hdr(tcp_stream, callback) {
                            Ok(mut ws) => {
                                client_id_seq += 1;
                                let id = client_id_seq;
                                let mut authenticated = query_authed.load(Ordering::SeqCst);
                                let (out_tx, out_rx) = mpsc::channel::<String>();

                                if authenticated {
                                    crate::log_info!("[voicy] [ws] New client #{} connected", id);
                                    state.client_connected.store(true, Ordering::SeqCst);
                                    send_initial_snapshot(&out_tx, &state);
                                    if let Ok(mut clients) = clients_map.lock() {
                                        clients.insert(id, out_tx.clone());
                                    }
                                } else {
                                    crate::log_info!(
                                        "[voicy] [ws] Client #{} connected (awaiting AUTH)",
                                        id
                                    );
                                }

                                let upload_tx = spawn_upload_worker(
                                    state.dataset_audio_dir.clone(),
                                    Arc::clone(&state.dataset_commit_lock),
                                    out_tx.clone(),
                                );

                                let state_clone = Arc::clone(&state);
                                let clients_for_worker = Arc::clone(&clients_map);

                                thread::spawn(move || {
                                    loop {
                                        // Drain all queued outbound messages without holding the global lock.
                                        let mut send_failed = false;
                                        while let Ok(json) = out_rx.try_recv() {
                                            if ws.send(Message::Text(json.into())).is_err() {
                                                send_failed = true;
                                                break;
                                            }
                                        }
                                        if send_failed {
                                            break;
                                        }

                                        let msg_opt = match ws.read() {
                                            Ok(m) => Some(Ok(m)),
                                            Err(tungstenite::Error::Io(ref e))
                                                if e.kind() == std::io::ErrorKind::WouldBlock
                                                    || e.kind()
                                                        == std::io::ErrorKind::TimedOut =>
                                            {
                                                None
                                            }
                                            Err(e) => Some(Err(e)),
                                        };

                                        match msg_opt {
                                            Some(Ok(Message::Text(txt))) => {
                                                if !authenticated {
                                                    let ok = match serde_json::from_str::<
                                                        ClientInMessage,
                                                    >(&txt)
                                                    {
                                                        Ok(ClientInMessage::Auth { token }) => {
                                                            constant_time_eq(
                                                                token.as_bytes(),
                                                                state_clone
                                                                    .ws_auth_token
                                                                    .as_bytes(),
                                                            )
                                                        }
                                                        _ => false,
                                                    };
                                                    if ok {
                                                        authenticated = true;
                                                        let auth_msg =
                                                            DaemonOutMessage::AuthResult {
                                                                ok: true,
                                                                message: None,
                                                            };
                                                        if let Ok(json) =
                                                            serde_json::to_string(&auth_msg)
                                                        {
                                                            let _ = ws.send(Message::Text(
                                                                json.into(),
                                                            ));
                                                        }
                                                        state_clone
                                                            .client_connected
                                                            .store(true, Ordering::SeqCst);
                                                        if let Ok(mut map) =
                                                            clients_for_worker.lock()
                                                        {
                                                            map.insert(id, out_tx.clone());
                                                        }
                                                        send_initial_snapshot(
                                                            &out_tx,
                                                            &state_clone,
                                                        );
                                                    } else {
                                                        let auth_msg =
                                                            DaemonOutMessage::AuthResult {
                                                                ok: false,
                                                                message: Some(
                                                                    "unauthorized".to_string(),
                                                                ),
                                                            };
                                                        if let Ok(json) =
                                                            serde_json::to_string(&auth_msg)
                                                        {
                                                            let _ = ws.send(Message::Text(
                                                                json.into(),
                                                            ));
                                                        }
                                                        let _ = ws.close(None);
                                                        break;
                                                    }
                                                } else {
                                                    handle_client_message(
                                                        &txt,
                                                        id,
                                                        &out_tx,
                                                        &upload_tx,
                                                        &clients_for_worker,
                                                        &state_clone,
                                                    );
                                                }
                                            }
                                            Some(Ok(Message::Binary(data))) => {
                                                if authenticated {
                                                    let _ = upload_tx
                                                        .send(UploadCmd::BinaryChunk(data.to_vec()));
                                                }
                                            }
                                            Some(Ok(Message::Ping(p))) => {
                                                let _ = ws.send(Message::Pong(p));
                                            }
                                            Some(Ok(Message::Close(_))) | Some(Err(_)) => {
                                                break;
                                            }
                                            _ => {}
                                        }
                                    }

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

        Ok(local_addr)
    }

    pub fn broadcast(&self, msg: &DaemonOutMessage) {
        broadcast_msg(&self.clients, msg);
    }
}

// =-=-=-=-=-=-=-= [ CLIENT SEND HELPERS ] =-=-=-=-=-=-=-=

fn send_to_client(clients: &ClientMap, client_id: usize, msg: &DaemonOutMessage) {
    if let Ok(json) = serde_json::to_string(msg) {
        if let Ok(mut map) = clients.lock() {
            if let Some(tx) = map.get(&client_id) {
                if tx.send(json).is_err() {
                    map.remove(&client_id);
                }
            }
        }
    }
}

fn broadcast_msg(clients: &ClientMap, msg: &DaemonOutMessage) {
    if let Ok(json) = serde_json::to_string(msg) {
        if let Ok(mut map) = clients.lock() {
            map.retain(|_id, tx| tx.send(json.clone()).is_ok());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn make_test_state(token: &str) -> (Arc<SharedDaemonState>, PathBuf) {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "voicy_ws_server_test_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = Arc::new(SharedDaemonState {
            client_mode_enabled: AtomicBool::new(false),
            client_connected: AtomicBool::new(false),
            route_tts_to_phone: AtomicBool::new(false),
            client_active_state: Mutex::new("idle".to_string()),
            input_lock: Mutex::new(()),
            active_target: Arc::new(Mutex::new(None)),
            is_typing: Arc::new(AtomicBool::new(false)),
            log_file: None,
            socket_path: dir.join("missing.sock"),
            ws_auth_token: token.to_string(),
            dataset_audio_dir: dir.clone(),
            pipeline: Arc::new(OnceLock::new()),
            dataset_commit_lock: Arc::new(Mutex::new(())),
        });
        (state, dir)
    }

    fn set_ws_read_timeout(
        ws: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
        timeout: Duration,
    ) {
        if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_mut() {
            s.set_read_timeout(Some(timeout)).unwrap();
        }
    }

    #[test]
    fn auth_gate_empty_token_allows_and_binary_does_not_block_text() {
        let (state, dir) = make_test_state("");
        let server = WsServer::new(state);
        let addr = server.start_on("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", addr);
        let (mut ws, _) = tungstenite::connect(url).unwrap();
        set_ws_read_timeout(&mut ws, Duration::from_secs(2));

        // Should receive initial snapshot (4 messages).
        for _ in 0..4 {
            let msg = ws.read().unwrap();
            assert!(matches!(msg, Message::Text(_)));
        }

        // Send a burst of binary frames followed immediately by a text CLIENT_STATE.
        for _ in 0..10 {
            ws.send(Message::Binary(vec![0u8; 1024].into())).unwrap();
        }
        let t0 = std::time::Instant::now();
        ws.send(Message::Text(
            r#"{"type":"CLIENT_STATE","state":"listening"}"#.into(),
        ))
        .unwrap();
        let reply = ws.read().unwrap();
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(400), "binary blocked text: {:?}", elapsed);
        match reply {
            Message::Text(txt) => {
                let parsed: DaemonOutMessage = serde_json::from_str(&txt).unwrap();
                assert!(matches!(
                    parsed,
                    DaemonOutMessage::StateUpdate { state } if state == "client_listening"
                ));
            }
            other => panic!("unexpected {:?}", other),
        }

        let _ = ws.close(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auth_gate_enforces_token_via_query_and_first_frame() {
        let (state, dir) = make_test_state("s3cr3t");
        let server = WsServer::new(state);
        let addr = server.start_on("127.0.0.1:0").unwrap();

        // 1. Missing token -> first non-AUTH frame rejected.
        {
            let (mut ws, _) = tungstenite::connect(format!("ws://{}/", addr)).unwrap();
            set_ws_read_timeout(&mut ws, Duration::from_secs(2));
            ws.send(Message::Text(
                r#"{"type":"CLIENT_STATE","state":"listening"}"#.into(),
            ))
            .unwrap();
            let reply = ws.read().unwrap();
            let Message::Text(txt) = reply else {
                panic!("expected text AUTH_RESULT");
            };
            let parsed: DaemonOutMessage = serde_json::from_str(&txt).unwrap();
            assert!(matches!(
                parsed,
                DaemonOutMessage::AuthResult { ok: false, .. }
            ));
        }

        // 2. Wrong first-frame AUTH -> rejected.
        {
            let (mut ws, _) = tungstenite::connect(format!("ws://{}/", addr)).unwrap();
            set_ws_read_timeout(&mut ws, Duration::from_secs(2));
            ws.send(Message::Text(
                r#"{"type":"AUTH","token":"wrong"}"#.into(),
            ))
            .unwrap();
            let reply = ws.read().unwrap();
            let Message::Text(txt) = reply else {
                panic!("expected text AUTH_RESULT");
            };
            let parsed: DaemonOutMessage = serde_json::from_str(&txt).unwrap();
            assert!(matches!(
                parsed,
                DaemonOutMessage::AuthResult { ok: false, .. }
            ));
        }

        // 3. Valid first-frame AUTH -> accepted + snapshot.
        {
            let (mut ws, _) = tungstenite::connect(format!("ws://{}/", addr)).unwrap();
            set_ws_read_timeout(&mut ws, Duration::from_secs(2));
            ws.send(Message::Text(
                r#"{"type":"AUTH","token":"s3cr3t"}"#.into(),
            ))
            .unwrap();
            let reply = ws.read().unwrap();
            let Message::Text(txt) = reply else {
                panic!("expected text AUTH_RESULT");
            };
            let parsed: DaemonOutMessage = serde_json::from_str(&txt).unwrap();
            assert!(matches!(
                parsed,
                DaemonOutMessage::AuthResult { ok: true, .. }
            ));
            for _ in 0..4 {
                assert!(matches!(ws.read().unwrap(), Message::Text(_)));
            }
            let _ = ws.close(None);
        }

        // 4. Valid query token -> accepted immediately with snapshot.
        {
            let (mut ws, _) =
                tungstenite::connect(format!("ws://{}/?token=s3cr3t", addr)).unwrap();
            set_ws_read_timeout(&mut ws, Duration::from_secs(2));
            for _ in 0..4 {
                assert!(matches!(ws.read().unwrap(), Message::Text(_)));
            }
            let _ = ws.close(None);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
