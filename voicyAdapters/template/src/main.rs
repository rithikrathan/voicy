use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use voicy_protocol::{
    recv_msg, send_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

fn ping() {
    for i in 0..5 {
        println!("[testingAdapter] Ping {}", i);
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
    let mut template_adapter = Adapter::new("Template", AdapterStage::Test, true);
    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: template_adapter.id.clone(),
            stage: template_adapter.stage,
        },
    )?;
    template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    loop {
        let msg: Option<CoreMsg> = match recv_msg(&mut reader) {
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
                ping();
                send_msg(&mut write_stream, &AdapterMsg::Pong)?;
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Halt => {
                template_adapter.transition(AdapterState::HALT, &mut write_stream)?;
                println!("Adapter is halted, exiting...");
                break;
            }
            CoreMsg::Suspend => {
                println!("resources released");
                template_adapter.transition(AdapterState::SUSPEND, &mut write_stream)?;
            }
            CoreMsg::Resume => {
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Init { .. } => {}
            CoreMsg::Request { id, .. } => {
                template_adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        id: Some(id),
                        message: "Unsupported request on template adapter".to_string(),
                    },
                )?;
                template_adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
        }
    }
    Ok(())
}
