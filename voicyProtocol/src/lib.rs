use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterState {
    LAZY,
    IDLE,
    BUSY,
    SUSPEND,
    HALT,
    /// Set by voicyCore when the socket hits EOF or the process exits unexpectedly.
    DEAD,
}

impl AdapterState {
    pub fn can_transition_to(self, next: AdapterState) -> bool {
        matches!(
            (self, next),
            (AdapterState::LAZY, AdapterState::IDLE | AdapterState::HALT)
                | (
                    AdapterState::IDLE,
                    AdapterState::BUSY | AdapterState::SUSPEND | AdapterState::HALT
                )
                | (AdapterState::BUSY, AdapterState::IDLE | AdapterState::HALT)
                | (
                    AdapterState::SUSPEND,
                    AdapterState::IDLE | AdapterState::HALT
                )
        )
    }

    pub fn try_transition(&mut self, next: AdapterState) -> Result<AdapterState, String> {
        if self.can_transition_to(next) {
            let prev = *self;
            *self = next;
            Ok(prev)
        } else {
            Err(format!("Invalid transition from {:?} to {:?}", self, next))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterStage {
    Test,
    AudioPreprocess,
    STT,
    TextPreprocess,
    TextPostprocess,
    TTS,
    AudioPostprocess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    pub id: String,
    pub stage: AdapterStage,
    pub state: AdapterState,
}

impl Adapter {
    pub fn new(id: impl Into<String>, stage: AdapterStage) -> Self {
        Self {
            id: id.into(),
            stage,
            state: AdapterState::LAZY,
        }
    }

    pub fn transition<W: Write>(&mut self, next: AdapterState, writer: &mut W) -> io::Result<()> {
        match self.state.try_transition(next) {
            Ok(_) => send_msg(writer, &AdapterMsg::StateChanged { state: next }),
            Err(e) => {
                eprintln!("{}", e);
                Ok(())
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum CoreMsg {
    Init { config: Value },
    Ping,
    Suspend,
    Resume,
    Halt,
    Request { id: u64, payload: Value },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AdapterMsg {
    Hello { id: String, stage: AdapterStage },
    StateChanged { state: AdapterState },
    Pong,
    Response { id: u64, payload: Value },
    Error { id: Option<u64>, message: String },
}

/// Serialize a message as a single newline-delimited JSON frame.
pub fn send_msg<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    let json =
        serde_json::to_string(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writer.write_all(json.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Read a single newline-delimited JSON frame. Returns `Ok(None)` on EOF.
pub fn recv_msg<R: BufRead, T: DeserializeOwned>(reader: &mut R) -> io::Result<Option<T>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let msg = serde_json::from_str::<T>(line.trim())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn state_transitions() {
        let mut state = AdapterState::LAZY;
        assert!(state.try_transition(AdapterState::IDLE).is_ok());
        assert!(state.try_transition(AdapterState::BUSY).is_ok());
        assert!(state.try_transition(AdapterState::SUSPEND).is_err());
        assert!(state.try_transition(AdapterState::IDLE).is_ok());
        assert!(state.try_transition(AdapterState::SUSPEND).is_ok());
        assert!(state.try_transition(AdapterState::HALT).is_ok());
        assert_eq!(state, AdapterState::HALT);
    }

    #[test]
    fn ndjson_round_trip_and_eof() {
        let mut buf = Vec::new();
        send_msg(&mut buf, &CoreMsg::Ping).unwrap();
        let mut reader = Cursor::new(buf);
        let msg: Option<CoreMsg> = recv_msg(&mut reader).unwrap();
        assert!(matches!(msg, Some(CoreMsg::Ping)));
        let eof: Option<CoreMsg> = recv_msg(&mut reader).unwrap();
        assert!(eof.is_none());
    }
}
