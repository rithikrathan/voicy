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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdapterStage {
    Test,
    AudioPreprocess,
    STT,
    TextPreprocess,
    TextPostprocess,
    Dispatch,
    TTS,
    AudioPostprocess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterMode {
    Extend,
    Override,
}

impl AdapterStage {
    pub fn supports_mode(self, mode: AdapterMode) -> bool {
        match self {
            AdapterStage::AudioPreprocess
            | AdapterStage::TextPostprocess
            | AdapterStage::TextPreprocess => matches!(mode, AdapterMode::Extend | AdapterMode::Override),
            AdapterStage::Dispatch => matches!(mode, AdapterMode::Extend),
            AdapterStage::STT
            | AdapterStage::TTS
            | AdapterStage::AudioPostprocess
            | AdapterStage::Test => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adapter {
    pub id: String,
    pub stage: AdapterStage,
    pub state: AdapterState,
    pub is_primary: bool,
}

impl Adapter {
    pub fn new(id: impl Into<String>, stage: AdapterStage, is_primary: bool) -> Self {
        Self {
            id: id.into(),
            stage,
            state: AdapterState::LAZY,
            is_primary,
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
    Pong { name: String },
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

    #[test]
    fn stage_supports_mode_matrix() {
        let cases = [
            (AdapterStage::AudioPreprocess, true, true),
            (AdapterStage::TextPostprocess, true, true),
            (AdapterStage::TextPreprocess, true, true),
            (AdapterStage::Dispatch, true, false),
            (AdapterStage::STT, false, false),
            (AdapterStage::TTS, false, false),
            (AdapterStage::AudioPostprocess, false, false),
            (AdapterStage::Test, false, false),
        ];
        for (stage, extend, override_) in cases {
            assert_eq!(stage.supports_mode(AdapterMode::Extend), extend, "{:?} extend", stage);
            assert_eq!(stage.supports_mode(AdapterMode::Override), override_, "{:?} override", stage);
        }
    }

    #[test]
    fn adapter_mode_serde_lowercase_roundtrip() {
        for (mode, lower) in [
            (AdapterMode::Extend, "extend"),
            (AdapterMode::Override, "override"),
        ] {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{}\"", lower));
            let parsed: AdapterMode = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, mode);
        }
        assert!(serde_json::from_str::<AdapterMode>("\"Extend\"").is_err());
    }
}
