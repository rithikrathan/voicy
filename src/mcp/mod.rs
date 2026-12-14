// Model Context Protocol (stdio JSON-RPC) server for the Voicy daemon.
// Spawned by an agent as `voicy mcp`; forwards every tool call to the running
// daemon over the Voicy IPC socket.

mod tools;

use std::error::Error;
use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

const SERVER_NAME: &str = "voicy-mcp";
const LATEST_PROTOCOL: &str = "2025-06-18";
const SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Controls the running Voicy daemon through its local IPC socket. \
Use speak to queue speech, stop_tts to stop the current utterance, queue_free to clear the \
queue, and the passive tools to inspect voices, daemon status, delivery targets, and tmux panes.";

/// Runs the blocking stdio JSON-RPC loop until stdin reaches EOF.
pub fn run() -> Result<(), Box<dyn Error>> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Array(batch)) => {
                for message in batch {
                    handle_message(&message, &mut stdout)?;
                }
            }
            Ok(message) => handle_message(&message, &mut stdout)?,
            Err(err) => write_message(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", err) }
                }),
            )?,
        }
    }

    Ok(())
}

fn handle_message(message: &Value, out: &mut impl Write) -> io::Result<()> {
    let id = match message.get("id") {
        Some(id) if !id.is_null() => id.clone(),
        _ => {
            // Notifications and responses from the client need no reply.
            return Ok(());
        }
    };

    let method = match message.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            return write_message(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "Invalid request: missing method" }
                }),
            );
        }
    };

    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
    let outcome = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::definitions() })),
        "tools/call" => Ok(tools::call(&params)),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "resources/list" => Ok(json!({ "resources": [] })),
        other => Err((-32601, format!("Method not found: {}", other))),
    };

    let payload = match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    };
    write_message(out, &payload)
}

fn initialize(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested
        .filter(|version| SUPPORTED_PROTOCOLS.contains(version))
        .unwrap_or(LATEST_PROTOCOL);

    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "title": "Voicy",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": INSTRUCTIONS
    })
}

fn write_message(out: &mut impl Write, message: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, message)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    out.write_all(b"\n")?;
    out.flush()
}
