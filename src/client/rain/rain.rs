use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::paths::get_rain_path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RainMessage {
    pub event: String,
    pub text: String,
    pub timestamp: u128,
}

impl RainMessage {
    pub fn new(event: &str, text: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            event: event.to_string(),
            text: text.to_string(),
            timestamp,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

pub struct RainBroadcaster {
    clients: Arc<Mutex<Vec<UnixStream>>>,
}

impl RainBroadcaster {
    pub fn new() -> Self {
        Self {
            clients: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        let socket_path = get_rain_path();
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }
        if let Some(parent) = socket_path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let listener = UnixListener::bind(&socket_path)?;
        let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;

        println!(
            "[voicy] [RAIN] Dedicated RAIN socket initialized at {}",
            socket_path.display()
        );

        let clients = Arc::clone(&self.clients);
        std::thread::Builder::new()
            .name("rain-socket-listener".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    match stream {
                        Ok(client) => {
                            let _ = client.set_nonblocking(true);
                            println!("[voicy] [RAIN] Connected to RAIN agent client");
                            if let Ok(mut clients_guard) = clients.lock() {
                                clients_guard.push(client);
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        Err(e) => {
                            eprintln!("[voicy] [RAIN] Socket accept error: {}", e);
                            break;
                        }
                    }
                }
            })?;

        Ok(())
    }

    pub fn broadcast(&self, msg: &RainMessage) {
        let payload = format!("{}\n", msg.to_json());
        let mut clients_guard = match self.clients.lock() {
            Ok(g) => g,
            Err(_) => return,
        };

        let mut active = Vec::new();
        for mut client in clients_guard.drain(..) {
            if client.write_all(payload.as_bytes()).is_ok() && client.flush().is_ok() {
                active.push(client);
            }
        }
        *clients_guard = active;
    }

    pub fn send_text(&self, text: &str) {
        let msg = RainMessage::new("speech", text);
        self.broadcast(&msg);
    }

    pub fn send_greeting(&self) {
        let msg = RainMessage::new("greeting", "hala rain!");
        self.broadcast(&msg);
    }
}
