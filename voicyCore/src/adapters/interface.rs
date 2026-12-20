use std::io;
pub use crate::adapters::manager::{
    AdapterHandle, AdapterManager, AdapterSpec, SpawnMode, DEFAULT_IDLE_TIMEOUT,
    DEFAULT_MAX_FAILURES,
};
pub use voicy_protocol::{
    recv_msg, send_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

pub fn start_adapter() -> io::Result<std::process::Child> {
    println!("[voicy] Starting adapter process...");
    std::process::Command::new("/mnt/sda4/projects/voicy/target/debug/template").spawn()
}
