pub use crate::adapters::manager::{
    AdapterHandle, AdapterManager, AdapterSpec, SpawnMode, DEFAULT_IDLE_TIMEOUT,
    DEFAULT_MAX_FAILURES,
};
pub use voicy_protocol::{
    recv_msg, send_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};
