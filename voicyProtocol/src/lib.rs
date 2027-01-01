use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};

pub mod helpers;
pub use helpers::*;

pub const FRAME_MAGIC: [u8; 2] = *b"VP";
pub const PROTO_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 18;
pub const MAX_PAYLOAD_LEN: u32 = 16 * 1024 * 1024;

pub const FLAG_STREAM_END: u8 = 0x01;
pub const FLAG_STREAM_CHUNK: u8 = 0x02;
pub const FLAG_HAS_META: u8 = 0x04;

pub const MSG_INIT: u16 = 0x0101;
pub const MSG_PING: u16 = 0x0102;
pub const MSG_SUSPEND: u16 = 0x0103;
pub const MSG_RESUME: u16 = 0x0104;
pub const MSG_HALT: u16 = 0x0105;
pub const MSG_CANCEL: u16 = 0x0106;
pub const MSG_REQUEST_TEXT: u16 = 0x0107;
pub const MSG_REQUEST_AUDIO: u16 = 0x0108;
pub const MSG_REQUEST_JSON: u16 = 0x0109;
pub const MSG_REQUEST_AUDIO_STREAM: u16 = 0x010A;

pub const MSG_HELLO: u16 = 0x0201;
pub const MSG_STATE_CHANGED: u16 = 0x0202;
pub const MSG_PONG: u16 = 0x0203;
pub const MSG_RESPONSE_TEXT: u16 = 0x0204;
pub const MSG_RESPONSE_AUDIO: u16 = 0x0205;
pub const MSG_RESPONSE_JSON: u16 = 0x0206;
pub const MSG_ERROR: u16 = 0x0207;
pub const MSG_CAPABILITIES: u16 = 0x0208;

const STREAM_FLAGS_MASK: u8 = FLAG_STREAM_END | FLAG_STREAM_CHUNK;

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

    pub fn to_u8(self) -> u8 {
        match self {
            AdapterState::LAZY => 1,
            AdapterState::IDLE => 2,
            AdapterState::BUSY => 3,
            AdapterState::SUSPEND => 4,
            AdapterState::HALT => 5,
            AdapterState::DEAD => 6,
        }
    }

    pub fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(AdapterState::LAZY),
            2 => Some(AdapterState::IDLE),
            3 => Some(AdapterState::BUSY),
            4 => Some(AdapterState::SUSPEND),
            5 => Some(AdapterState::HALT),
            6 => Some(AdapterState::DEAD),
            _ => None,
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

impl AdapterStage {
    pub fn to_u8(self) -> u8 {
        match self {
            AdapterStage::Test => 1,
            AdapterStage::AudioPreprocess => 2,
            AdapterStage::STT => 3,
            AdapterStage::TextPreprocess => 4,
            AdapterStage::TextPostprocess => 5,
            AdapterStage::Dispatch => 6,
            AdapterStage::TTS => 7,
            AdapterStage::AudioPostprocess => 8,
        }
    }

    pub fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(AdapterStage::Test),
            2 => Some(AdapterStage::AudioPreprocess),
            3 => Some(AdapterStage::STT),
            4 => Some(AdapterStage::TextPreprocess),
            5 => Some(AdapterStage::TextPostprocess),
            6 => Some(AdapterStage::Dispatch),
            7 => Some(AdapterStage::TTS),
            8 => Some(AdapterStage::AudioPostprocess),
            _ => None,
        }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SampleFormat {
    F32LE = 1,
    I16LE = 2,
}

impl SampleFormat {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(SampleFormat::F32LE),
            2 => Some(SampleFormat::I16LE),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
    pub samples: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub flags: u8,
    pub msg_type: u16,
    pub req_id: u64,
    pub payload: Vec<u8>,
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
            Ok(_) => send_adapter_msg(writer, &AdapterMsg::StateChanged { state: next }),
            Err(e) => {
                eprintln!("{}", e);
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoreMsg {
    Init { config: Value },
    Ping,
    Suspend,
    Resume,
    Halt,
    Cancel { req_id: u64 },
    RequestText {
        req_id: u64,
        text: String,
        meta: Option<Value>,
    },
    RequestAudio {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
    },
    RequestAudioStream {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
        flags: u8,
    },
    RequestJson { req_id: u64, payload: Value },
}

impl CoreMsg {
    pub fn is_request(&self) -> bool {
        matches!(
            self,
            CoreMsg::RequestText { .. }
                | CoreMsg::RequestAudio { .. }
                | CoreMsg::RequestAudioStream { .. }
                | CoreMsg::RequestJson { .. }
        )
    }

    pub fn set_req_id(&mut self, new_id: u64) {
        match self {
            CoreMsg::Cancel { req_id }
            | CoreMsg::RequestText { req_id, .. }
            | CoreMsg::RequestAudio { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. } => *req_id = new_id,
            _ => {}
        }
    }

    pub fn to_frame(&self) -> io::Result<Frame> {
        match self {
            CoreMsg::Init { config } => {
                let payload = serde_json::to_vec(config)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Frame {
                    flags: 0,
                    msg_type: MSG_INIT,
                    req_id: 0,
                    payload,
                })
            }
            CoreMsg::Ping => Ok(empty_frame(MSG_PING, 0)),
            CoreMsg::Suspend => Ok(empty_frame(MSG_SUSPEND, 0)),
            CoreMsg::Resume => Ok(empty_frame(MSG_RESUME, 0)),
            CoreMsg::Halt => Ok(empty_frame(MSG_HALT, 0)),
            CoreMsg::Cancel { req_id } => Ok(empty_frame(MSG_CANCEL, *req_id)),
            CoreMsg::RequestText { req_id, text, meta } => {
                let (flags, payload) = pack_payload(meta.as_ref(), text.as_bytes(), 0)?;
                Ok(Frame {
                    flags,
                    msg_type: MSG_REQUEST_TEXT,
                    req_id: *req_id,
                    payload,
                })
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                let body = encode_audio_frame(audio);
                let (flags, payload) = pack_payload(meta.as_ref(), &body, 0)?;
                Ok(Frame {
                    flags,
                    msg_type: MSG_REQUEST_AUDIO,
                    req_id: *req_id,
                    payload,
                })
            }
            CoreMsg::RequestAudioStream {
                req_id,
                audio,
                meta,
                flags,
            } => {
                let body = encode_audio_frame(audio);
                let (flags, payload) =
                    pack_payload(meta.as_ref(), &body, *flags & STREAM_FLAGS_MASK)?;
                Ok(Frame {
                    flags,
                    msg_type: MSG_REQUEST_AUDIO_STREAM,
                    req_id: *req_id,
                    payload,
                })
            }
            CoreMsg::RequestJson { req_id, payload } => {
                let bytes = serde_json::to_vec(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Frame {
                    flags: 0,
                    msg_type: MSG_REQUEST_JSON,
                    req_id: *req_id,
                    payload: bytes,
                })
            }
        }
    }

    pub fn from_frame(frame: Frame) -> io::Result<Self> {
        let Frame {
            flags,
            msg_type,
            req_id,
            payload,
        } = frame;
        match msg_type {
            MSG_INIT => Ok(CoreMsg::Init {
                config: parse_json(&payload)?,
            }),
            MSG_PING => Ok(CoreMsg::Ping),
            MSG_SUSPEND => Ok(CoreMsg::Suspend),
            MSG_RESUME => Ok(CoreMsg::Resume),
            MSG_HALT => Ok(CoreMsg::Halt),
            MSG_CANCEL => Ok(CoreMsg::Cancel { req_id }),
            MSG_REQUEST_TEXT => {
                let (meta, body) = unpack_payload(flags, &payload)?;
                let text = decode_utf8(body)?;
                Ok(CoreMsg::RequestText { req_id, text, meta })
            }
            MSG_REQUEST_AUDIO => {
                let (meta, body) = unpack_payload(flags, &payload)?;
                let audio = decode_audio_frame(body)?;
                Ok(CoreMsg::RequestAudio { req_id, audio, meta })
            }
            MSG_REQUEST_AUDIO_STREAM => {
                let (meta, body) = unpack_payload(flags, &payload)?;
                let audio = decode_audio_frame(body)?;
                Ok(CoreMsg::RequestAudioStream {
                    req_id,
                    audio,
                    meta,
                    flags: flags & STREAM_FLAGS_MASK,
                })
            }
            MSG_REQUEST_JSON => Ok(CoreMsg::RequestJson {
                req_id,
                payload: parse_json(&payload)?,
            }),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unexpected message type 0x{:04X} for core message", other),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AdapterMsg {
    Hello {
        id: String,
        stage: AdapterStage,
    },
    Capabilities {
        capabilities: Vec<String>,
    },
    StateChanged {
        state: AdapterState,
    },
    Pong {
        name: String,
    },
    ResponseText {
        req_id: u64,
        text: String,
        meta: Option<Value>,
        flags: u8,
    },
    ResponseAudio {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
        flags: u8,
    },
    ResponseJson {
        req_id: u64,
        payload: Value,
        flags: u8,
    },
    Error {
        req_id: Option<u64>,
        code: u16,
        message: String,
    },
}

impl AdapterMsg {
    pub fn to_frame(&self) -> io::Result<Frame> {
        match self {
            AdapterMsg::Hello { id, stage } => {
                let id_len = u16::try_from(id.len()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "Adapter id is too long")
                })?;
                let mut payload = Vec::with_capacity(4 + id.len());
                payload.push(stage.to_u8());
                payload.push(PROTO_VERSION);
                payload.extend_from_slice(&id_len.to_le_bytes());
                payload.extend_from_slice(id.as_bytes());
                Ok(Frame {
                    flags: 0,
                    msg_type: MSG_HELLO,
                    req_id: 0,
                    payload,
                })
            }
            AdapterMsg::StateChanged { state } => Ok(Frame {
                flags: 0,
                msg_type: MSG_STATE_CHANGED,
                req_id: 0,
                payload: vec![state.to_u8()],
            }),
            AdapterMsg::Capabilities { capabilities } => {
                let bytes = serde_json::to_vec(capabilities)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Frame {
                    flags: 0,
                    msg_type: MSG_CAPABILITIES,
                    req_id: 0,
                    payload: bytes,
                })
            }
            AdapterMsg::Pong { name } => Ok(Frame {
                flags: 0,
                msg_type: MSG_PONG,
                req_id: 0,
                payload: name.as_bytes().to_vec(),
            }),
            AdapterMsg::ResponseText {
                req_id,
                text,
                meta,
                flags,
            } => {
                let (flags, payload) =
                    pack_payload(meta.as_ref(), text.as_bytes(), *flags & STREAM_FLAGS_MASK)?;
                Ok(Frame {
                    flags,
                    msg_type: MSG_RESPONSE_TEXT,
                    req_id: *req_id,
                    payload,
                })
            }
            AdapterMsg::ResponseAudio {
                req_id,
                audio,
                meta,
                flags,
            } => {
                let body = encode_audio_frame(audio);
                let (flags, payload) =
                    pack_payload(meta.as_ref(), &body, *flags & STREAM_FLAGS_MASK)?;
                Ok(Frame {
                    flags,
                    msg_type: MSG_RESPONSE_AUDIO,
                    req_id: *req_id,
                    payload,
                })
            }
            AdapterMsg::ResponseJson {
                req_id,
                payload,
                flags,
            } => {
                let bytes = serde_json::to_vec(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Frame {
                    flags: *flags & STREAM_FLAGS_MASK,
                    msg_type: MSG_RESPONSE_JSON,
                    req_id: *req_id,
                    payload: bytes,
                })
            }
            AdapterMsg::Error {
                req_id,
                code,
                message,
            } => {
                let mut payload = Vec::with_capacity(2 + message.len());
                payload.extend_from_slice(&code.to_le_bytes());
                payload.extend_from_slice(message.as_bytes());
                Ok(Frame {
                    flags: 0,
                    msg_type: MSG_ERROR,
                    req_id: req_id.unwrap_or(0),
                    payload,
                })
            }
        }
    }

    pub fn from_frame(frame: Frame) -> io::Result<Self> {
        let Frame {
            flags,
            msg_type,
            req_id,
            payload,
        } = frame;
        match msg_type {
            MSG_HELLO => {
                if payload.len() < 4 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Truncated Hello payload",
                    ));
                }
                let stage = AdapterStage::from_u8(payload[0]).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid adapter stage byte {}", payload[0]),
                    )
                })?;
                let version = payload[1];
                if version != PROTO_VERSION {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Unsupported adapter protocol version {}", version),
                    ));
                }
                let id_len = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                if payload.len() != 4 + id_len {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Hello id_len does not match payload length",
                    ));
                }
                let id = decode_utf8(&payload[4..])?;
                Ok(AdapterMsg::Hello { id, stage })
            }
            MSG_STATE_CHANGED => {
                if payload.len() != 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "StateChanged payload must be exactly 1 byte",
                    ));
                }
                let state = AdapterState::from_u8(payload[0]).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid adapter state byte {}", payload[0]),
                    )
                })?;
                Ok(AdapterMsg::StateChanged { state })
            }
            MSG_CAPABILITIES => {
                let capabilities: Vec<String> = serde_json::from_slice(&payload).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid Capabilities JSON payload: {}", e),
                    )
                })?;
                Ok(AdapterMsg::Capabilities { capabilities })
            }
            MSG_PONG => Ok(AdapterMsg::Pong {
                name: decode_utf8(&payload)?,
            }),
            MSG_RESPONSE_TEXT => {
                let (meta, body) = unpack_payload(flags, &payload)?;
                let text = decode_utf8(body)?;
                Ok(AdapterMsg::ResponseText {
                    req_id,
                    text,
                    meta,
                    flags: flags & STREAM_FLAGS_MASK,
                })
            }
            MSG_RESPONSE_AUDIO => {
                let (meta, body) = unpack_payload(flags, &payload)?;
                let audio = decode_audio_frame(body)?;
                Ok(AdapterMsg::ResponseAudio {
                    req_id,
                    audio,
                    meta,
                    flags: flags & STREAM_FLAGS_MASK,
                })
            }
            MSG_RESPONSE_JSON => Ok(AdapterMsg::ResponseJson {
                req_id,
                payload: parse_json(&payload)?,
                flags: flags & STREAM_FLAGS_MASK,
            }),
            MSG_ERROR => {
                if payload.len() < 2 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Truncated Error payload",
                    ));
                }
                let code = u16::from_le_bytes([payload[0], payload[1]]);
                let message = decode_utf8(&payload[2..])?;
                Ok(AdapterMsg::Error {
                    req_id: if req_id == 0 { None } else { Some(req_id) },
                    code,
                    message,
                })
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unexpected message type 0x{:04X} for adapter message", other),
            )),
        }
    }
}

fn empty_frame(msg_type: u16, req_id: u64) -> Frame {
    Frame {
        flags: 0,
        msg_type,
        req_id,
        payload: Vec::new(),
    }
}

fn parse_json(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn decode_utf8(bytes: &[u8]) -> io::Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn pack_payload(meta: Option<&Value>, body: &[u8], base_flags: u8) -> io::Result<(u8, Vec<u8>)> {
    match meta {
        Some(meta) => {
            let meta_bytes = serde_json::to_vec(meta)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let meta_len = u32::try_from(meta_bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "Metadata payload is too large")
            })?;
            let total = 4usize
                .checked_add(meta_bytes.len())
                .and_then(|n| n.checked_add(body.len()))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "Payload is too large")
                })?;
            if total > MAX_PAYLOAD_LEN as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Payload exceeds MAX_PAYLOAD_LEN",
                ));
            }
            let mut payload = Vec::with_capacity(total);
            payload.extend_from_slice(&meta_len.to_le_bytes());
            payload.extend_from_slice(&meta_bytes);
            payload.extend_from_slice(body);
            Ok((base_flags | FLAG_HAS_META, payload))
        }
        None => Ok((base_flags, body.to_vec())),
    }
}

fn unpack_payload<'a>(flags: u8, payload: &'a [u8]) -> io::Result<(Option<Value>, &'a [u8])> {
    if flags & FLAG_HAS_META == 0 {
        return Ok((None, payload));
    }
    if payload.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Truncated metadata length",
        ));
    }
    let meta_len = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let rest = &payload[4..];
    if meta_len > rest.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Truncated metadata payload",
        ));
    }
    let meta = parse_json(&rest[..meta_len])?;
    Ok((Some(meta), &rest[meta_len..]))
}

fn encode_audio_frame(audio: &AudioFrame) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + audio.samples.len());
    body.extend_from_slice(&audio.sample_rate.to_le_bytes());
    body.extend_from_slice(&audio.channels.to_le_bytes());
    body.push(audio.format.to_u8());
    body.push(0);
    body.extend_from_slice(&audio.samples);
    body
}

fn decode_audio_frame(body: &[u8]) -> io::Result<AudioFrame> {
    if body.len() < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Truncated audio header",
        ));
    }
    let sample_rate = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    let channels = u16::from_le_bytes([body[4], body[5]]);
    let format = SampleFormat::from_u8(body[6]).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid sample format byte {}", body[6]),
        )
    })?;
    Ok(AudioFrame {
        sample_rate,
        channels,
        format,
        samples: body[8..].to_vec(),
    })
}

/// Writes a single binary v1 frame with its fixed 18-byte little-endian header.
pub fn write_frame<W: Write>(writer: &mut W, frame: &Frame) -> io::Result<()> {
    let payload_len = u32::try_from(frame.payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Payload is too large"))?;
    if payload_len > MAX_PAYLOAD_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Payload exceeds MAX_PAYLOAD_LEN",
        ));
    }
    let mut header = [0u8; HEADER_LEN];
    header[0..2].copy_from_slice(&FRAME_MAGIC);
    header[2] = PROTO_VERSION;
    header[3] = frame.flags;
    header[4..6].copy_from_slice(&frame.msg_type.to_le_bytes());
    header[6..14].copy_from_slice(&frame.req_id.to_le_bytes());
    header[14..18].copy_from_slice(&payload_len.to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(&frame.payload)?;
    writer.flush()
}

/// Reads a single binary v1 frame. Returns `Ok(None)` only on clean EOF at byte 0.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0u8; HEADER_LEN];
    let mut first = [0u8; 1];
    loop {
        match reader.read(&mut first) {
            Ok(0) => return Ok(None),
            Ok(_) => {
                header[0] = first[0];
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    reader.read_exact(&mut header[1..])?;

    if header[0] != FRAME_MAGIC[0] || header[1] != FRAME_MAGIC[1] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid frame magic {:02X}{:02X}", header[0], header[1]),
        ));
    }
    if header[2] != PROTO_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unsupported protocol version {}", header[2]),
        ));
    }
    let flags = header[3];
    let msg_type = u16::from_le_bytes([header[4], header[5]]);
    let req_id = u64::from_le_bytes(header[6..14].try_into().unwrap());
    let payload_len = u32::from_le_bytes(header[14..18].try_into().unwrap());
    if payload_len > MAX_PAYLOAD_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Payload length {} exceeds MAX_PAYLOAD_LEN {}",
                payload_len, MAX_PAYLOAD_LEN
            ),
        ));
    }
    let mut payload = vec![0u8; payload_len as usize];
    reader.read_exact(&mut payload)?;
    Ok(Some(Frame {
        flags,
        msg_type,
        req_id,
        payload,
    }))
}

pub fn send_core_msg<W: Write>(writer: &mut W, msg: &CoreMsg) -> io::Result<()> {
    let frame = msg.to_frame()?;
    write_frame(writer, &frame)
}

pub fn recv_core_msg<R: Read>(reader: &mut R) -> io::Result<Option<CoreMsg>> {
    match read_frame(reader)? {
        Some(frame) => CoreMsg::from_frame(frame).map(Some),
        None => Ok(None),
    }
}

pub fn send_adapter_msg<W: Write>(writer: &mut W, msg: &AdapterMsg) -> io::Result<()> {
    let frame = msg.to_frame()?;
    write_frame(writer, &frame)
}

pub fn recv_adapter_msg<R: Read>(reader: &mut R) -> io::Result<Option<AdapterMsg>> {
    match read_frame(reader)? {
        Some(frame) => AdapterMsg::from_frame(frame).map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip_core(msg: CoreMsg) {
        let mut buf = Vec::new();
        send_core_msg(&mut buf, &msg).unwrap();
        let mut cursor = buf.as_slice();
        let decoded = recv_core_msg(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded, msg);
        assert!(recv_core_msg(&mut cursor).unwrap().is_none());
    }

    fn roundtrip_adapter(msg: AdapterMsg) {
        let mut buf = Vec::new();
        send_adapter_msg(&mut buf, &msg).unwrap();
        let mut cursor = buf.as_slice();
        let decoded = recv_adapter_msg(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded, msg);
        assert!(recv_adapter_msg(&mut cursor).unwrap().is_none());
    }

    fn audio_frame(format: SampleFormat) -> AudioFrame {
        AudioFrame {
            sample_rate: 24000,
            channels: 1,
            format,
            samples: vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06],
        }
    }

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

    #[test]
    fn stage_and_state_u8_roundtrip_all_variants() {
        let stages = [
            AdapterStage::Test,
            AdapterStage::AudioPreprocess,
            AdapterStage::STT,
            AdapterStage::TextPreprocess,
            AdapterStage::TextPostprocess,
            AdapterStage::Dispatch,
            AdapterStage::TTS,
            AdapterStage::AudioPostprocess,
        ];
        for stage in stages {
            assert_eq!(AdapterStage::from_u8(stage.to_u8()), Some(stage));
        }
        assert_eq!(AdapterStage::from_u8(0), None);
        assert_eq!(AdapterStage::from_u8(255), None);

        let states = [
            AdapterState::LAZY,
            AdapterState::IDLE,
            AdapterState::BUSY,
            AdapterState::SUSPEND,
            AdapterState::HALT,
            AdapterState::DEAD,
        ];
        for state in states {
            assert_eq!(AdapterState::from_u8(state.to_u8()), Some(state));
        }
        assert_eq!(AdapterState::from_u8(0), None);
        assert_eq!(AdapterState::from_u8(255), None);

        for format in [SampleFormat::F32LE, SampleFormat::I16LE] {
            assert_eq!(SampleFormat::from_u8(format.to_u8()), Some(format));
        }
        assert_eq!(SampleFormat::from_u8(0), None);
        assert_eq!(SampleFormat::from_u8(3), None);
    }

    #[test]
    fn roundtrip_every_core_message() {
        roundtrip_core(CoreMsg::Init {
            config: serde_json::json!({"stage": "Test", "settings": {"x": 1}}),
        });
        roundtrip_core(CoreMsg::Ping);
        roundtrip_core(CoreMsg::Suspend);
        roundtrip_core(CoreMsg::Resume);
        roundtrip_core(CoreMsg::Halt);
        roundtrip_core(CoreMsg::Cancel { req_id: 42 });
        roundtrip_core(CoreMsg::RequestText {
            req_id: 7,
            text: "hello world".to_string(),
            meta: None,
        });
        roundtrip_core(CoreMsg::RequestText {
            req_id: 8,
            text: "with meta".to_string(),
            meta: Some(serde_json::json!({"voice": "Aldo"})),
        });
        roundtrip_core(CoreMsg::RequestAudio {
            req_id: 9,
            audio: audio_frame(SampleFormat::F32LE),
            meta: None,
        });
        roundtrip_core(CoreMsg::RequestAudio {
            req_id: 10,
            audio: audio_frame(SampleFormat::I16LE),
            meta: Some(serde_json::json!({"language": "en"})),
        });
        roundtrip_core(CoreMsg::RequestAudioStream {
            req_id: 12,
            audio: audio_frame(SampleFormat::F32LE),
            meta: Some(serde_json::json!({"language": "en"})),
            flags: FLAG_STREAM_CHUNK,
        });
        roundtrip_core(CoreMsg::RequestAudioStream {
            req_id: 13,
            audio: AudioFrame {
                sample_rate: 16000,
                channels: 1,
                format: SampleFormat::F32LE,
                samples: Vec::new(),
            },
            meta: None,
            flags: FLAG_STREAM_END,
        });
        roundtrip_core(CoreMsg::RequestJson {
            req_id: 11,
            payload: serde_json::json!({"k": [1, 2, 3]}),
        });
    }

    #[test]
    fn roundtrip_every_adapter_message() {
        for stage in [
            AdapterStage::Test,
            AdapterStage::AudioPreprocess,
            AdapterStage::STT,
            AdapterStage::TextPreprocess,
            AdapterStage::TextPostprocess,
            AdapterStage::Dispatch,
            AdapterStage::TTS,
            AdapterStage::AudioPostprocess,
        ] {
            roundtrip_adapter(AdapterMsg::Hello {
                id: "alpha".to_string(),
                stage,
            });
        }
        for state in [
            AdapterState::LAZY,
            AdapterState::IDLE,
            AdapterState::BUSY,
            AdapterState::SUSPEND,
            AdapterState::HALT,
            AdapterState::DEAD,
        ] {
            roundtrip_adapter(AdapterMsg::StateChanged { state });
        }
        roundtrip_adapter(AdapterMsg::Pong {
            name: "alpha".to_string(),
        });
        roundtrip_adapter(AdapterMsg::Capabilities {
            capabilities: vec![
                "streaming_stt".to_string(),
                "vad".to_string(),
                "eou".to_string(),
                "lang_control".to_string(),
            ],
        });
        roundtrip_adapter(AdapterMsg::ResponseText {
            req_id: 1,
            text: "plain".to_string(),
            meta: None,
            flags: 0,
        });
        roundtrip_adapter(AdapterMsg::ResponseText {
            req_id: 2,
            text: "meta".to_string(),
            meta: Some(serde_json::json!({"language": "en"})),
            flags: 0,
        });
        roundtrip_adapter(AdapterMsg::ResponseAudio {
            req_id: 3,
            audio: audio_frame(SampleFormat::F32LE),
            meta: None,
            flags: FLAG_STREAM_CHUNK,
        });
        roundtrip_adapter(AdapterMsg::ResponseAudio {
            req_id: 4,
            audio: audio_frame(SampleFormat::I16LE),
            meta: Some(serde_json::json!({"seq": 2})),
            flags: FLAG_STREAM_END,
        });
        roundtrip_adapter(AdapterMsg::ResponseAudio {
            req_id: 5,
            audio: audio_frame(SampleFormat::F32LE),
            meta: None,
            flags: FLAG_STREAM_CHUNK | FLAG_STREAM_END,
        });
        roundtrip_adapter(AdapterMsg::ResponseJson {
            req_id: 6,
            payload: serde_json::json!({"ok": true}),
            flags: 0,
        });
        roundtrip_adapter(AdapterMsg::ResponseJson {
            req_id: 7,
            payload: serde_json::json!([1, 2, 3]),
            flags: FLAG_STREAM_END,
        });
        roundtrip_adapter(AdapterMsg::Error {
            req_id: Some(8),
            code: 12,
            message: "something failed".to_string(),
        });
        roundtrip_adapter(AdapterMsg::Error {
            req_id: None,
            code: 1,
            message: "global error".to_string(),
        });
    }

    #[test]
    fn clean_eof_returns_none() {
        let mut empty = &[][..];
        let frame = read_frame(&mut empty).unwrap();
        assert!(frame.is_none());
        let mut empty = &[][..];
        assert!(recv_core_msg(&mut empty).unwrap().is_none());
        let mut empty = &[][..];
        assert!(recv_adapter_msg(&mut empty).unwrap().is_none());
    }

    #[test]
    fn rejects_bad_magic_version_and_oversized_payload() {
        let mut buf = Vec::new();
        write_frame(
            &mut buf,
            &CoreMsg::RequestText {
                req_id: 1,
                text: "hi".to_string(),
                meta: None,
            }
            .to_frame()
            .unwrap(),
        )
        .unwrap();

        let mut bad_magic = buf.clone();
        bad_magic[0] ^= 0xFF;
        let err = read_frame(&mut bad_magic.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let mut bad_version = buf.clone();
        bad_version[2] = PROTO_VERSION + 1;
        let err = read_frame(&mut bad_version.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let mut too_big = buf.clone();
        too_big[14..18].copy_from_slice(&(MAX_PAYLOAD_LEN + 1).to_le_bytes());
        let err = read_frame(&mut too_big.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_truncated_header_and_body() {
        let frame = Frame {
            flags: 0,
            msg_type: MSG_PING,
            req_id: 0,
            payload: vec![1, 2, 3, 4],
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &frame).unwrap();

        for cut in 1..HEADER_LEN {
            let mut slice = &buf[..cut];
            let err = read_frame(&mut slice).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "cut {}", cut);
        }

        let mut body_cut = &buf[..buf.len() - 1];
        let err = read_frame(&mut body_cut).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);

        let mut header_cut = &buf[..HEADER_LEN - 1];
        let err = read_frame(&mut header_cut).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn rejects_invalid_enum_bytes() {
        let bad_hello = Frame {
            flags: 0,
            msg_type: MSG_HELLO,
            req_id: 0,
            payload: vec![255, PROTO_VERSION, 0, 0],
        };
        let err = AdapterMsg::from_frame(bad_hello).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let bad_state = Frame {
            flags: 0,
            msg_type: MSG_STATE_CHANGED,
            req_id: 0,
            payload: vec![250],
        };
        let err = AdapterMsg::from_frame(bad_state).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let mut audio_body = Vec::new();
        audio_body.extend_from_slice(&16000u32.to_le_bytes());
        audio_body.extend_from_slice(&1u16.to_le_bytes());
        audio_body.push(99);
        audio_body.push(0);
        let bad_audio = Frame {
            flags: 0,
            msg_type: MSG_REQUEST_AUDIO,
            req_id: 1,
            payload: audio_body,
        };
        let err = CoreMsg::from_frame(bad_audio).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_cross_direction_message_types() {
        let frame = Frame {
            flags: 0,
            msg_type: MSG_PING,
            req_id: 0,
            payload: Vec::new(),
        };
        assert_eq!(
            AdapterMsg::from_frame(frame).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let frame = Frame {
            flags: 0,
            msg_type: MSG_PONG,
            req_id: 0,
            payload: b"x".to_vec(),
        };
        assert_eq!(
            CoreMsg::from_frame(frame).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
