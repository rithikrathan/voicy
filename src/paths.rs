// INFO:
// -----------------------------------------------------------------------------
// Name: paths.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-30
// Description: Centralized runtime, socket, and configuration path resolution
// -----------------------------------------------------------------------------

use std::fs;
use std::path::PathBuf;

pub const DEFAULT_RAIN_NAME: &str = "RAIN.sock"; // special ipc for our PROJECT RAIN
pub const DEFAULT_SOCKET_NAME: &str = "voicy.sock";
pub const DEFAULT_EVENTS_SOCKET: &str = "voicy-events.sock";
pub const DEFAULT_TARGETS_FILENAME: &str = "targets.json";
pub const DEFAULT_CONFIG_FILENAME: &str = "config.toml";

// points to the tmp dir where we will place the additional runtime files like sock and targets.json
pub fn get_runtime_dir() -> PathBuf {
    let dir = if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime_dir).join("voicy")
    } else {
        PathBuf::from("/tmp/voicy")
    };
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn get_rain_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_RAIN_NAME)
}

pub fn get_socket_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_SOCKET_NAME)
}

pub fn get_events_socket_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_EVENTS_SOCKET)
}

pub fn get_runtime_target_file_path() -> PathBuf {
    get_runtime_dir().join(DEFAULT_TARGETS_FILENAME)
}

pub fn get_target_file_path() -> PathBuf {
    get_runtime_target_file_path()
}

pub fn get_config_dir() -> PathBuf {
    if let Ok(config_home) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(config_home).join("voicy")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("voicy")
    } else {
        PathBuf::from("/etc/voicy")
    }
}

pub fn get_config_path() -> PathBuf {
    get_config_dir().join(DEFAULT_CONFIG_FILENAME)
}
