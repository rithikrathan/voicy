use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", content = "data")]
pub enum AdapterState {
    LAZY,
    IDLE,
    BUSY,
    SUSPEND,
    HALT,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AdapterType {
    Test,
    AudioPreprocess,
    STT,
    TextPreprocess,
    TextPostprocess,
    TTS,
    AudioPostprocess,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Adapter {
    pub status: AdapterState,
    // pub stage: Vec<AdapterType>, for now we dont need vectors as we didnt plan expanding the
    // pipeline for now lets just focus on replacing the parts of the pipeline
    pub stage: AdapterType,
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Message {
    #[serde(rename = "type")]
    msg_type: String,
    body: String,
}

impl Adapter {
    pub fn new(name: &str) -> Self {
        Self {
            id: name.to_string(),
            status: AdapterState::LAZY,
            stage: AdapterType::Test,
        }
    }

    pub fn transition(&mut self, state: AdapterState) {
        //WARN: currently there is nothing checks if the transition actualy mean their state
        // llike idle means resoruces are loaded but we manually have to transition in placecs
        // when the resource is loaded, so will have to add checks for that in the future, but for
        // now we will just transition to the state
        let current = &self.status;
        match (current, &state) {
            (AdapterState::LAZY, AdapterState::IDLE) => self.status = state,
            (AdapterState::IDLE, AdapterState::BUSY)
            | (AdapterState::IDLE, AdapterState::SUSPEND)
            | (AdapterState::IDLE, AdapterState::HALT) => self.status = state,
            (AdapterState::BUSY, AdapterState::IDLE)
            | (AdapterState::BUSY, AdapterState::SUSPEND)
            | (AdapterState::BUSY, AdapterState::HALT) => self.status = state,
            (AdapterState::SUSPEND, AdapterState::HALT)
            | (AdapterState::SUSPEND, AdapterState::IDLE) => self.status = state,
            _ => eprintln!("Invalid transition from {:?} to {:?}", current, state),
        }
    }

    pub fn ping(&mut self) {
        for i in 0..5 {
            println!("[testingAdapter] Ping {}", i);
            delay(1000);
        }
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

fn main() -> std::io::Result<()> {
    let mut template_adapter = Adapter::new("Template");
    // currently the adapter is in lazy state that is the adapter subprocess is running but the
    // adapter did not load any resource for its working
    let adapter_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let reader = BufReader::new(adapter_stream);
    template_adapter.transition(AdapterState::IDLE); // ready state is when things are initialized and are ready
                                                     // to receive instructions and has no work
    for line in reader.lines() {
        let line = line?;
        let msg: Message = match serde_json::from_str(&line) {
            Ok(msg) => msg,
            Err(e) => {
                eprintln!("Invalid json: {}", e);
                continue;
            }
        };

        template_adapter.transition(AdapterState::BUSY); // when the adapter is processing a message
        if msg.msg_type == "test" && msg.body == "ping" {
            template_adapter.ping();
        } else if msg.msg_type == "test" && msg.body == "close" {
            template_adapter.transition(AdapterState::HALT); // halt will break the loop and exit the adapter
            println!("Adapter is halted, exiting...");
            break;
        } else {
            eprintln!("Unknown message type: {}", msg.msg_type);
        }

        template_adapter.transition(AdapterState::IDLE); // after processing the message the adapter
                                                         // is ready to receive new messages
                                                         // INFO: you can suspend if the loaded resources are not needed for a while and you want to free
                                                         //  up the resources but as this is a simple one we are not going to implement that for now,
                                                         //  but we will implement it in the future when we have more complex adapters,
    }
    Ok(())
}
