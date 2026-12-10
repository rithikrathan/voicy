// INFO:
// -----------------------------------------------------------------------------
// Name: ipc.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Unix domain socket IPC client and server helpers for voicy and
//              RAIN sockets.
// -----------------------------------------------------------------------------

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::paths::{get_rain_path, get_socket_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sockets {
    Voicy,
    Rain,
}

impl Sockets {
    pub fn path(&self) -> PathBuf {
        match self {
            Sockets::Voicy => get_socket_path(),
            Sockets::Rain => get_rain_path(),
        }
    }
}

// normal connection to the socket
pub fn connect_or_clean(socket_path: &Path) -> Result<UnixListener, Box<dyn std::error::Error>> {
    if let Some(parent) = socket_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    if socket_path.exists() {
        // Ping check: see if a daemon is actively listening (Voicy socket replies to STATUS)
        match UnixStream::connect(socket_path) {
            Ok(mut stream) => {
                if socket_path == Sockets::Voicy.path() {
                    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
                    let _ = stream.write_all(b"STATUS\n");
                    let mut buf = [0u8; 64];
                    if stream.read(&mut buf).is_ok() {
                        return Err(format!(
                            "Another active daemon is already listening at {}",
                            socket_path.display()
                        )
                        .into());
                    }
                }
                // Stale socket -> remove it
                let _ = fs::remove_file(socket_path);
            }
            Err(_) => {
                // Connection refused or stale file -> remove it
                let _ = fs::remove_file(socket_path);
            }
        }
    }

    let listener = UnixListener::bind(socket_path)?;
    // Set 0600 permissions: user read/write only
    let _ = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600));
    Ok(listener)
}

/// Removes the Unix domain socket file for the given target if it exists.
pub fn cleanup_socket(target: Sockets) {
    let path = target.path();
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
}

/// Sends a one-way payload without waiting for an EOF response.
pub fn send_fire_and_forget(
    target: Sockets,
    payload: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let socket_path = target.path();
    let mut stream = UnixStream::connect(&socket_path).map_err(|e| {
        format!(
            "Failed to connect to socket at {}: {}",
            socket_path.display(),
            e
        )
    })?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(format!("{}\n", payload.trim()).as_bytes())?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Both);
    Ok(())
}

// sends the command string to the specified socket enum and returns the response
pub fn send_command(target: Sockets, cmd: &str) -> Result<String, Box<dyn std::error::Error>> {
    let socket_path = target.path();
    send_command_to_path(&socket_path, cmd)
}

// helper to send command directly to a specific socket path
pub fn send_command_to_path(
    socket_path: &Path,
    cmd: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut stream = UnixStream::connect(socket_path).map_err(|e| {
        format!(
            "Failed to connect to daemon at {}: {}. Is 'voicy daemon' running?",
            socket_path.display(),
            e
        )
    })?;

    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.write_all(format!("{}\n", cmd.trim()).as_bytes())?;

    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// Sends a one-way payload to the RAIN socket without waiting for an EOF response.
pub fn message_rain(payload: &str) -> Result<(), Box<dyn std::error::Error>> {
    send_fire_and_forget(Sockets::Rain, payload)
}
