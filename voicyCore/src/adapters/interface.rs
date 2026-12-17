use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Debug, Serialize, Deserialize)]
struct Message {
    #[serde(rename = "type")]
    msg_type: String,
    body: String,
}

pub fn send_message(
    stream: &mut std::os::unix::net::UnixStream,
    msg_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let message = Message {
        msg_type: msg_type.to_string(),
        body: body.to_string(),
    };

    let json_message = serde_json::to_string(&message)?;
    stream.write_all(json_message.as_bytes())?;
    stream.write_all(b"\n")?;
    Ok(())
}

pub fn start_adapter() -> std::io::Result<std::process::Child> {
    println!("[voicy] Starting adapter process...");
    std::process::Command::new("/mnt/sda4/projects/voicy/target/debug/template").spawn()
}
