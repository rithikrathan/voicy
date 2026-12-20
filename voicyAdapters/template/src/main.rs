use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

fn ping(name: &str) {
    for i in 0..5 {
        println!("[template:{}] Ping {}", name, i);
        delay(1000);
    }
}

fn delay(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

fn get_runtime_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime_dir)
    } else {
        PathBuf::from("/tmp")
    }
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Template".to_string());
    println!("[template:{}] starting", name);
    let mut template_adapter = Adapter::new(name.clone(), AdapterStage::Test, true);
    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: template_adapter.id.clone(),
            stage: template_adapter.stage,
        },
    )?;
    template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    loop {
        let msg: Option<CoreMsg> = match recv_core_msg(&mut reader) {
            Ok(msg) => msg,
            Err(e) => {
                eprintln!("Invalid message: {}", e);
                continue;
            }
        };

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoreMsg::Ping => {
                template_adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                ping(&name);
                send_adapter_msg(&mut write_stream, &AdapterMsg::Pong { name: name.clone() })?;
                println!("[template:{}] pong", name);
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Halt => {
                template_adapter.transition(AdapterState::HALT, &mut write_stream)?;
                println!("[template:{}] Adapter is halted, exiting...", name);
                break;
            }
            CoreMsg::Suspend => {
                println!("[template:{}] resources released", name);
                template_adapter.transition(AdapterState::SUSPEND, &mut write_stream)?;
            }
            CoreMsg::Resume => {
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Init { .. } => {}
            CoreMsg::Cancel { req_id } => {
                println!("[template:{}] cancel ignored for req {}", name, req_id);
            }
            CoreMsg::RequestText { req_id, .. }
            | CoreMsg::RequestAudio { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. } => {
                template_adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 1,
                        message: "Unsupported request on template adapter".to_string(),
                    },
                )?;
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
        }
    }
    Ok(())
}
