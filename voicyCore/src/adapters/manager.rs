use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::adapters::adapter_config::AdapterEntry;
use crate::utils::mutex::MutexExt;
use voicy_protocol::{
    recv_adapter_msg, send_core_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(50);
pub const DEFAULT_MAX_FAILURES: u32 = 3;
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_HALT_TIMEOUT: Duration = Duration::from_secs(3);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);
const STREAM_CHANNEL_CAPACITY: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum ResponseEvent {
    Chunk(AdapterMsg),
    Done(AdapterMsg),
    Err(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaltAfter {
    AfterStream,
    AfterPlayback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnMode {
    Primary,   // started at daemon start, default for stage
    Auxiliary, // spawned on demand, stays resident until idle-suspend/halt
    OneShot,   // spawned on demand, handles 1 request then halts immediately
}

#[derive(Debug, Clone)]
pub struct AdapterSpec {
    pub name: Option<String>,
    pub stage: Option<AdapterStage>,
    pub bin_path: PathBuf,
    pub config: Value,
    pub is_primary: bool,
    pub idle_timeout: Duration,
    pub max_failures: u32,
    pub spawn_mode: SpawnMode,
    pub request_timeout: Duration,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

impl AdapterSpec {
    pub fn new(bin_path: impl Into<PathBuf>) -> Self {
        Self {
            name: None,
            stage: None,
            bin_path: bin_path.into(),
            config: Value::Null,
            is_primary: true,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_failures: DEFAULT_MAX_FAILURES,
            spawn_mode: SpawnMode::Primary,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            args: Vec::new(),
            env: HashMap::new(),
        }
    }
}

/// Validates that an adapter's reported Hello stage matches the configured stage,
/// rejecting mismatches for primary adapters and allowing them with a warning for non-primary adapters.
fn validate_hello_stage(
    id: &str,
    reported: AdapterStage,
    configured: AdapterStage,
    is_primary: bool,
) -> Result<(), String> {
    if reported == configured {
        return Ok(());
    }
    if is_primary {
        Err(format!(
            "Primary adapter '{}' reported stage {:?}, expected {:?}",
            id, reported, configured
        ))
    } else {
        crate::log_warn!(
            "[voicy] Warning: Adapter '{}' reported stage {:?}, expected {:?}; allowing non-primary adapter",
            id, reported, configured
        );
        Ok(())
    }
}

/// Runtime state and IPC handles for a single spawned adapter subprocess.
pub struct AdapterHandle {
    pub adapter: Adapter,
    pub capabilities: HashSet<String>,
    instance_id: u64,
    spec: AdapterSpec,
    child: Child,
    writer: Arc<Mutex<UnixStream>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>>,
    queue: VecDeque<CoreMsg>,
    output_tail: Arc<Mutex<VecDeque<String>>>,
    next_req_id: u64,
    last_idle_at: Option<Instant>,
    consecutive_failures: u32,
    permanently_failed: bool,
    halting: bool,
    resume_sent: bool,
    pong_waiters: Vec<(u64, mpsc::Sender<String>)>,
}

impl AdapterHandle {
    /// Returns true when the adapter is not dead or halted.
    pub fn is_alive(&self) -> bool {
        self.adapter.state != AdapterState::DEAD && self.adapter.state != AdapterState::HALT
    }

    /// Fails all pending request and pong waiters, dropping their senders.
    pub fn fail_waiters(&mut self, reason: &str) {
        let waiters: Vec<mpsc::SyncSender<ResponseEvent>> = {
            let mut pending = self.pending.lock_recover();
            pending.drain().map(|(_, tx)| tx).collect()
        };
        self.pong_waiters.clear();
        self.queue.clear();
        for tx in waiters {
            let _ = tx.try_send(ResponseEvent::Err(reason.to_string()));
        }
    }
}

#[derive(Clone)]
pub struct AdapterManager {
    adapters: Arc<Mutex<HashMap<String, AdapterHandle>>>,
    registry: Arc<Mutex<HashMap<String, AdapterEntry>>>,
    next_waiter_id: Arc<AtomicU64>,
    next_instance_id: Arc<AtomicU64>,
    spawn_lock: Arc<Mutex<()>>,
    listener: Arc<Mutex<UnixListener>>,
    shutdown: Arc<AtomicBool>,
}

impl AdapterManager {
    /// Creates a new lifecycle manager bound to the given Unix socket listener.
    pub fn new(listener: UnixListener) -> Self {
        Self {
            adapters: Arc::new(Mutex::new(HashMap::new())),
            registry: Arc::new(Mutex::new(HashMap::new())),
            next_waiter_id: Arc::new(AtomicU64::new(1)),
            next_instance_id: Arc::new(AtomicU64::new(1)),
            spawn_lock: Arc::new(Mutex::new(())),
            listener: Arc::new(Mutex::new(listener)),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Spawns a background thread that checks idle adapters and suspends them past their timeout.
    pub fn start_idle_watchdog(&self) {
        let manager = self.clone();
        thread::spawn(move || {
            while !manager.shutdown.load(Ordering::SeqCst) {
                thread::sleep(IDLE_POLL_INTERVAL);
                if manager.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                manager.tick_idle_timeouts();
            }
        });
    }

    /// Spawns an adapter subprocess, performs the Hello/Init handshake, and registers it.
    pub fn spawn_adapter(&self, spec: AdapterSpec) -> io::Result<String> {
        self.spawn_adapter_with_failures(spec, 0)
    }

    // <question:1> will the failure count be persisted if the adapter is restarted and went idle
    // and then fails?
    /// Internal spawn helper that preserves the failure count across automatic restarts.
    fn spawn_adapter_with_failures(
        &self,
        spec: AdapterSpec,
        consecutive_failures: u32,
    ) -> io::Result<String> {
        let _spawn_guard = self.spawn_lock.lock_recover();
        self.spawn_adapter_with_failures_locked(spec, consecutive_failures)
    }

    fn spawn_adapter_with_failures_locked(
        &self,
        spec: AdapterSpec,
        consecutive_failures: u32,
    ) -> io::Result<String> {
        if let Some(ref name) = spec.name {
            if name.trim().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Adapter spec name must not be empty",
                ));
            }
        }

        crate::log_info!(
            "[voicy] Spawning adapter binary: {}",
            spec.bin_path.display()
        );
        let mut cmd = Command::new(&spec.bin_path);
        cmd.args(&spec.args);
        cmd.envs(&spec.env);
        if let Some(ref name) = spec.name {
            cmd.env("VOICY_ADAPTER_ID", name);
        }
        if let Some(stage) = spec.stage {
            cmd.env("VOICY_ADAPTER_STAGE", format!("{:?}", stage));
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let (stream, reader, reported_id, stage) = self.accept_and_handshake(&mut child)?;

        let id = match spec.name {
            Some(ref expected) => {
                if reported_id != *expected {
                    crate::log_warn!(
                        "[voicy] Warning: Adapter reported id '{}' but expected '{}'; using '{}'",
                        reported_id, expected, expected
                    );
                }
                expected.clone()
            }
            None => reported_id,
        };

        if let Some(configured_stage) = spec.stage {
            if let Err(err) = validate_hello_stage(&id, stage, configured_stage, spec.is_primary) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::InvalidData, err));
            }
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let output_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let writer = Arc::new(Mutex::new(stream));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let adapter = Adapter::new(id.clone(), stage, spec.is_primary);
        let mut init_config = spec.config.clone();
        if stage == AdapterStage::STT && spec.is_primary {
            let state = crate::stt::state::SttState::load();
            let state_value = serde_json::to_value(&state).unwrap_or(Value::Null);
            match &mut init_config {
                Value::Object(map) => {
                    map.insert("stt_state".to_string(), state_value);
                }
                Value::Null => {
                    let mut map = serde_json::Map::new();
                    map.insert("stt_state".to_string(), state_value);
                    init_config = Value::Object(map);
                }
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("config".to_string(), other.clone());
                    map.insert("stt_state".to_string(), state_value);
                    init_config = Value::Object(map);
                }
            }
        }
        let init_msg = CoreMsg::Init {
            config: init_config,
        };
        let instance_id = self.next_instance_id.fetch_add(1, Ordering::SeqCst);

        let handle = AdapterHandle {
            adapter,
            capabilities: HashSet::new(),
            instance_id,
            spec: spec.clone(),
            child,
            writer: Arc::clone(&writer),
            pending: Arc::clone(&pending),
            queue: VecDeque::new(),
            output_tail: Arc::clone(&output_tail),
            next_req_id: 1,
            last_idle_at: None,
            consecutive_failures,
            permanently_failed: false,
            halting: false,
            resume_sent: false,
            pong_waiters: Vec::new(),
        };

        {
            let mut adapters = self.adapters.lock_recover();
            adapters.insert(id.clone(), handle);
        }

        if let Err(e) = send_via_writer(&writer, &init_msg) {
            crate::log_error!("[voicy] Failed to send Init to adapter '{}': {}", id, e);
        }

        crate::log_info!(
            "[voicy] Adapter '{}' registered for stage {:?} (primary={})",
            id, stage, spec.is_primary
        );

        if let Some(stdout) = stdout_pipe {
            spawn_output_logger(stdout, id.clone(), "stdout", Arc::clone(&output_tail));
        }
        if let Some(stderr) = stderr_pipe {
            spawn_output_logger(stderr, id.clone(), "stderr", Arc::clone(&output_tail));
        }

        self.spawn_reader_thread(id.clone(), instance_id, reader, pending);
        Ok(id)
    }

    /// Accepts the adapter connection and completes the Hello handshake, killing the child on error.
    fn accept_and_handshake(
        &self,
        child: &mut Child,
    ) -> io::Result<(UnixStream, BufReader<UnixStream>, String, AdapterStage)> {
        let result = (|| -> io::Result<(UnixStream, BufReader<UnixStream>, String, AdapterStage)> {
            let stream = self.accept_with_timeout(DEFAULT_ACCEPT_TIMEOUT)?;
            stream.set_read_timeout(Some(DEFAULT_ACCEPT_TIMEOUT))?;
            let reader_stream = stream.try_clone()?;
            let mut reader = BufReader::new(reader_stream);
            let hello: Option<AdapterMsg> = recv_adapter_msg(&mut reader)?;
            stream.set_read_timeout(None)?;
            match hello {
                Some(AdapterMsg::Hello { id, stage }) => Ok((stream, reader, id, stage)),
                other => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Expected Hello handshake, got {:?}", other),
                )),
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }

    /// Accepts a single incoming adapter socket connection within the given timeout.
    fn accept_with_timeout(&self, timeout: Duration) -> io::Result<UnixStream> {
        let listener = self.listener.lock_recover();
        listener.set_nonblocking(true)?;
        let deadline = Instant::now() + timeout;
        let result = loop {
            match listener.accept() {
                Ok((stream, _)) => break Ok(stream),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "Timed out waiting for adapter connection",
                        ));
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => break Err(e),
            }
        };
        let _ = listener.set_nonblocking(false);
        result
    }

    /// Starts the reader loop for an adapter to dispatch state changes, responses, errors, and EOF.
    fn spawn_reader_thread(
        &self,
        id: String,
        instance_id: u64,
        mut reader: BufReader<UnixStream>,
        pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>>,
    ) {
        let manager = self.clone();
        thread::spawn(move || loop {
            let msg: Option<AdapterMsg> = match recv_adapter_msg(&mut reader) {
                Ok(m) => m,
                Err(e) => {
                    crate::log_warn!("[voicy] Adapter '{}' read error: {}", id, e);
                    manager.handle_adapter_dead(&id, instance_id);
                    break;
                }
            };

            let Some(msg) = msg else {
                crate::log_warn!("[voicy] Adapter '{}' closed connection (EOF)", id);
                manager.handle_adapter_dead(&id, instance_id);
                break;
            };

            let response_meta = match &msg {
                AdapterMsg::ResponseText { req_id, flags, .. }
                | AdapterMsg::ResponseAudio { req_id, flags, .. }
                | AdapterMsg::ResponseJson { req_id, flags, .. } => Some((*req_id, *flags)),
                _ => None,
            };
            if let Some((req_id, flags)) = response_meta {
                deliver_response(&pending, req_id, flags, msg);
                continue;
            }

            match msg {
                AdapterMsg::Hello { .. } => {
                    crate::log_warn!("[voicy] Unexpected duplicate Hello from '{}'", id);
                }
                AdapterMsg::Capabilities { capabilities } => {
                    let mut adapters = manager.adapters.lock_recover();
                    if let Some(handle) = adapters.get_mut(&id) {
                        if handle.instance_id == instance_id {
                            handle.capabilities = capabilities.into_iter().collect();
                        }
                    }
                }
                AdapterMsg::StateChanged { state } => {
                    manager.handle_state_changed(&id, instance_id, state);
                }
                AdapterMsg::Pong { name } => {
                    crate::log_debug!(
                        "[voicy] Pong from adapter '{}' (reported name='{}')",
                        id, name
                    );
                    let waiters = {
                        let mut adapters = manager.adapters.lock_recover();
                        match adapters.get_mut(&id) {
                            Some(handle) if handle.instance_id == instance_id => {
                                std::mem::take(&mut handle.pong_waiters)
                            }
                            _ => Vec::new(),
                        }
                    };
                    for (_, tx) in waiters {
                        let _ = tx.send(name.clone());
                    }
                }
                AdapterMsg::Error {
                    req_id,
                    message,
                    ..
                } => {
                    crate::log_error!(
                        "[voicy] Adapter '{}' error (req {:?}): {}",
                        id, req_id, message
                    );
                    let tx = {
                        let mut pending = pending.lock_recover();
                        req_id.and_then(|rid| pending.remove(&rid))
                    };
                    if let Some(tx) = tx {
                        let _ = tx.send(ResponseEvent::Err(message));
                    }
                }
                AdapterMsg::ResponseText { .. }
                | AdapterMsg::ResponseAudio { .. }
                | AdapterMsg::ResponseJson { .. } => unreachable!(),
            }
        });
    }

    /// Validates and applies an adapter's reported state change, draining queued work on IDLE.
    fn handle_state_changed(&self, id: &str, instance_id: u64, next: AdapterState) {
        let mut to_send: Option<(Arc<Mutex<UnixStream>>, Vec<CoreMsg>)> = None;

        {
            let mut adapters = self.adapters.lock_recover();
            let Some(handle) = adapters.get_mut(id) else {
                return;
            };
            if handle.instance_id != instance_id {
                return;
            }

            match handle.adapter.state.try_transition(next) {
                Ok(prev) => {
                    crate::log_info!("[voicy] Adapter '{}' state: {:?} -> {:?}", id, prev, next);
                    if next != AdapterState::SUSPEND {
                        handle.resume_sent = false;
                    }
                    if next == AdapterState::IDLE {
                        let mut drained = Vec::new();
                        while let Some(msg) = handle.queue.pop_front() {
                            let is_ping = matches!(msg, CoreMsg::Ping);
                            drained.push(msg);
                            if !is_ping {
                                break;
                            }
                        }
                        if !drained.is_empty() {
                            handle.last_idle_at = None;
                            to_send = Some((Arc::clone(&handle.writer), drained));
                        } else {
                            handle.last_idle_at = Some(Instant::now());
                        }
                    } else {
                        handle.last_idle_at = None;
                    }
                }
                Err(err) => {
                    crate::log_warn!(
                        "[voicy] Rejected invalid state transition for '{}': {}",
                        id, err
                    );
                }
            }
        }

        if let Some((writer, msgs)) = to_send {
            for msg in msgs {
                if let Err(e) = send_via_writer(&writer, &msg) {
                    crate::log_warn!("[voicy] Failed to drain queued message to '{}': {}", id, e);
                }
            }
        }
    }

    /// Marks an adapter DEAD, fails pending waiters, and restarts it unless halted or past max_failures.
    fn handle_adapter_dead(&self, id: &str, instance_id: u64) {
        let restart_info: Option<(AdapterSpec, u32, u32)>;
        let crash_tail: Vec<String>;

        {
            let mut adapters = self.adapters.lock_recover();
            let Some(handle) = adapters.get_mut(id) else {
                return;
            };
            if handle.instance_id != instance_id {
                return;
            }

            // patchy work needs to be handled properly
            let mut child_still_running = false;
            match handle.child.try_wait() {
                Ok(Some(status)) => {
                    crate::log_warn!(
                        "[voicy] Adapter '{}' exited with code {:?}, signal {:?}",
                        id,
                        status.code(),
                        status.signal()
                    );
                }
                Ok(None) => {
                    crate::log_warn!("[voicy] Adapter '{}' child is still running", id);
                    child_still_running = true;
                }
                Err(e) => {
                    crate::log_warn!("[voicy] Adapter '{}' try_wait error: {}", id, e);
                }
            }
            crash_tail = handle
                .output_tail
                .lock_recover()
                .iter()
                .cloned()
                .collect();

            if handle.halting
                || self.shutdown.load(Ordering::SeqCst)
                || handle.spec.spawn_mode == SpawnMode::OneShot
            {
                if handle.adapter.state != AdapterState::HALT {
                    handle.adapter.state = AdapterState::DEAD;
                }
                handle.resume_sent = false;
                restart_info = None;
            } else {
                handle.adapter.state = AdapterState::DEAD;
                handle.resume_sent = false;
                handle.last_idle_at = None;
                handle.consecutive_failures += 1;

                if handle.consecutive_failures >= handle.spec.max_failures {
                    handle.permanently_failed = true;
                    crate::log_error!(
                        "[voicy] Adapter '{}' permanently failed after {} consecutive failures (primary={})",
                        id,
                        handle.consecutive_failures,
                        handle.adapter.is_primary
                    );
                    restart_info = None;
                } else {
                    restart_info = Some((
                        handle.spec.clone(),
                        handle.consecutive_failures,
                        handle.spec.max_failures,
                    ));
                }
            }

            if child_still_running
                && (restart_info.is_some()
                    || handle.permanently_failed
                    || handle.spec.spawn_mode == SpawnMode::OneShot)
            {
                let _ = handle.child.kill();
                let _ = handle.child.wait();
            }

            handle.fail_waiters("adapter died");
        }

        if !crash_tail.is_empty() {
            crate::log_warn!("[voicy] Buffered output for adapter '{}':", id);
            for line in crash_tail {
                crate::log_info!("[voicy]   {}", line);
            }
        }

        if let Some((spec, failures, max_failures)) = restart_info {
            crate::log_info!(
                "[voicy] Restarting adapter '{}' (attempt {}/{})",
                id, failures, max_failures
            );
            if let Err(e) = self.spawn_adapter_with_failures(spec, failures) {
                crate::log_error!("[voicy] Restart failed for adapter '{}': {}", id, e);
            }
        }
    }

    /// Routes a message directly to an adapter by unique ID, queuing or auto-resuming as needed.
    pub fn send_to_id(&self, id: &str, msg: CoreMsg) -> io::Result<()> {
        let action = {
            let mut adapters = self.adapters.lock_recover();
            let handle = adapters.get_mut(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;

            if handle.permanently_failed {
                if handle.adapter.is_primary {
                    crate::log_error!(
                        "[voicy] Ignoring message for permanently failed primary adapter '{}'",
                        id
                    );
                    return Ok(());
                }
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' permanently failed", id),
                ));
            }

            plan_send_locked(id, handle, msg)?
                .map(|msg| (Arc::clone(&handle.writer), handle.instance_id, msg))
        };

        if let Some((writer, instance_id, msg)) = action {
            self.write_planned(id, instance_id, &writer, msg)?;
        }
        Ok(())
    }

    /// Writes a planned message and rolls back resume_sent if a Resume write fails.
    fn write_planned(
        &self,
        id: &str,
        instance_id: u64,
        writer: &Arc<Mutex<UnixStream>>,
        msg: CoreMsg,
    ) -> io::Result<()> {
        let is_resume = matches!(&msg, CoreMsg::Resume);
        match send_via_writer(writer, &msg) {
            Ok(()) => Ok(()),
            Err(e) => {
                if is_resume {
                    let mut adapters = self.adapters.lock_recover();
                    if let Some(handle) = adapters.get_mut(id) {
                        if handle.instance_id == instance_id {
                            handle.resume_sent = false;
                        }
                    }
                }
                Err(e)
            }
        }
    }

    /// Routes a message to the primary adapter registered for the given stage.
    pub fn send_to_stage(&self, stage: AdapterStage, msg: CoreMsg) -> io::Result<()> {
        let id = self.primary_id_for_stage(stage).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No adapter registered for stage {:?}", stage),
            )
        })?;
        self.send_to_id(&id, msg)
    }

    /// Returns true when the adapter has registered the given capability.
    pub fn has_capability_for_id(&self, id: &str, cap: &str) -> bool {
        self.adapters
            .lock_recover()
            .get(id)
            .map(|handle| handle.is_alive() && handle.capabilities.contains(cap))
            .unwrap_or(false)
    }

    /// Returns true when the primary adapter for the given stage has registered the capability.
    pub fn has_capability_for_stage(&self, stage: AdapterStage, cap: &str) -> bool {
        self.primary_id_for_stage(stage)
            .map(|id| self.has_capability_for_id(&id, cap))
            .unwrap_or(false)
    }

    /// Opens a full-duplex audio stream on a specific adapter ID.
    pub fn open_audio_stream(
        &self,
        id: &str,
        meta: Option<Value>,
    ) -> io::Result<(u64, mpsc::Receiver<ResponseEvent>)> {
        let frame = AudioFrame {
            sample_rate: 16_000,
            channels: 1,
            format: voicy_protocol::SampleFormat::F32LE,
            samples: Vec::new(),
        };
        self.request_stream_id(
            id,
            CoreMsg::RequestAudioStream {
                req_id: 0,
                audio: frame,
                meta,
                flags: FLAG_STREAM_CHUNK,
            },
        )
    }

    /// Sends one audio frame directly to the adapter handling an active audio stream request.
    pub fn send_stream_audio_frame(
        &self,
        id: &str,
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
        flags: u8,
    ) -> io::Result<()> {
        let writer = {
            let adapters = self.adapters.lock_recover();
            let handle = adapters.get(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;
            if handle.permanently_failed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' permanently failed", id),
                ));
            }
            if !handle.is_alive() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' is not running", id),
                ));
            }
            if !handle.pending.lock_recover().contains_key(&req_id) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Stream request {} is not active on adapter '{}'", req_id, id),
                ));
            }
            Arc::clone(&handle.writer)
        };

        send_via_writer(
            &writer,
            &CoreMsg::RequestAudioStream {
                req_id,
                audio,
                meta,
                flags,
            },
        )
    }

    /// Registers a streaming request and sends it to a specific adapter ID.
    pub fn request_stream_id(
        &self,
        id: &str,
        mut msg: CoreMsg,
    ) -> io::Result<(u64, mpsc::Receiver<ResponseEvent>)> {
        if !msg.is_request() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "request_stream_id requires a request message",
            ));
        }

        let (req_id, rx, pending, action) = {
            let mut adapters = self.adapters.lock_recover();
            let handle = adapters.get_mut(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;

            if handle.permanently_failed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' permanently failed", id),
                ));
            }
            if !handle.is_alive() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' is not running", id),
                ));
            }

            let req_id = handle.next_req_id;
            handle.next_req_id += 1;
            msg.set_req_id(req_id);
            let (tx, rx) = mpsc::sync_channel(STREAM_CHANNEL_CAPACITY);
            let pending = Arc::clone(&handle.pending);
            pending.lock_recover().insert(req_id, tx);
            let planned = match plan_send_locked(id, handle, msg) {
                Ok(planned) => planned,
                Err(e) => {
                    pending.lock_recover().remove(&req_id);
                    return Err(e);
                }
            };
            let action = planned.map(|msg| (Arc::clone(&handle.writer), handle.instance_id, msg));
            (req_id, rx, pending, action)
        };

        if let Some((writer, instance_id, msg)) = action {
            if let Err(e) = self.write_planned(id, instance_id, &writer, msg) {
                pending.lock_recover().remove(&req_id);
                return Err(e);
            }
        }

        Ok((req_id, rx))
    }

    /// Registers and sends a streaming RequestText to a specific adapter ID.
    pub fn request_text_stream(
        &self,
        id: &str,
        text: impl Into<String>,
        meta: Option<Value>,
    ) -> io::Result<(u64, mpsc::Receiver<ResponseEvent>)> {
        self.request_stream_id(
            id,
            CoreMsg::RequestText {
                req_id: 0,
                text: text.into(),
                meta,
            },
        )
    }

    /// Registers and sends a streaming RequestAudio to a specific adapter ID.
    pub fn request_audio_stream(
        &self,
        id: &str,
        audio: AudioFrame,
        meta: Option<Value>,
    ) -> io::Result<(u64, mpsc::Receiver<ResponseEvent>)> {
        self.request_stream_id(
            id,
            CoreMsg::RequestAudio {
                req_id: 0,
                audio,
                meta,
            },
        )
    }

    /// Registers and sends a streaming RequestJson to a specific adapter ID.
    pub fn request_json_stream(
        &self,
        id: &str,
        payload: Value,
    ) -> io::Result<(u64, mpsc::Receiver<ResponseEvent>)> {
        self.request_stream_id(
            id,
            CoreMsg::RequestJson {
                req_id: 0,
                payload,
            },
        )
    }

    pub(crate) fn remove_pending(&self, id: &str, req_id: u64) {
        let pending = {
            let adapters = self.adapters.lock_recover();
            adapters.get(id).map(|handle| Arc::clone(&handle.pending))
        };
        if let Some(pending) = pending {
            pending.lock_recover().remove(&req_id);
        }
    }

    /// Wraps a streaming request, draining chunks until the final Done response.
    pub fn request_id(
        &self,
        id: &str,
        msg: CoreMsg,
        timeout: Duration,
    ) -> Result<AdapterMsg, String> {
        let (req_id, rx) = self.request_stream_id(id, msg).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = match deadline.checked_duration_since(Instant::now()) {
                Some(remaining) if !remaining.is_zero() => remaining,
                _ => {
                    let _ = self.cancel_request(id, req_id);
                    self.remove_pending(id, req_id);
                    return Err(format!(
                        "Request {} to adapter '{}' timed out",
                        req_id, id
                    ));
                }
            };
            match rx.recv_timeout(remaining) {
                Ok(ResponseEvent::Chunk(_)) => continue,
                Ok(ResponseEvent::Done(msg)) => return Ok(msg),
                Ok(ResponseEvent::Err(e)) => return Err(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let _ = self.cancel_request(id, req_id);
                    self.remove_pending(id, req_id);
                    return Err(format!(
                        "Request {} to adapter '{}' timed out",
                        req_id, id
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.remove_pending(id, req_id);
                    return Err(format!(
                        "Request {} to adapter '{}' disconnected",
                        req_id, id
                    ));
                }
            }
        }
    }

    /// Sends a correlated RequestJson to a specific adapter ID and waits for its response or timeout.
    pub fn send_request_to_id(
        &self,
        id: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let response = self.request_id(
            id,
            CoreMsg::RequestJson {
                req_id: 0,
                payload,
            },
            timeout,
        )?;
        match response {
            AdapterMsg::ResponseJson { payload, .. } => Ok(payload),
            other => Err(format!(
                "Unexpected response type from adapter '{}': {:?}",
                id, other
            )),
        }
    }

    /// Sends a correlated RequestJson to the primary adapter for the given stage.
    pub fn send_request_to_stage(
        &self,
        stage: AdapterStage,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self
            .primary_id_for_stage(stage)
            .ok_or_else(|| format!("No adapter registered for stage {:?}", stage))?;
        self.send_request_to_id(&id, payload, timeout)
    }

    /// Sends Cancel directly to an adapter without queuing behind a BUSY request.
    pub fn cancel_request(&self, id: &str, req_id: u64) -> io::Result<()> {
        let (action, cancelled_tx) = {
            let mut adapters = self.adapters.lock_recover();
            let handle = adapters.get_mut(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;

            if handle.permanently_failed {
                if handle.adapter.is_primary {
                    crate::log_error!(
                        "[voicy] Ignoring message for permanently failed primary adapter '{}'",
                        id
                    );
                    return Ok(());
                }
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' permanently failed", id),
                ));
            }

            let was_queued = handle
                .queue
                .iter()
                .any(|queued| queued_request_id(queued) == Some(req_id));
            let action = plan_send_locked(id, handle, CoreMsg::Cancel { req_id })?.map(|msg| {
                (Arc::clone(&handle.writer), handle.instance_id, msg)
            });
            let cancelled_tx = if was_queued {
                handle.pending.lock_recover().remove(&req_id)
            } else {
                None
            };
            (action, cancelled_tx)
        };

        if let Some(tx) = cancelled_tx {
            let _ = tx.try_send(ResponseEvent::Err("request cancelled".to_string()));
        }
        if let Some((writer, instance_id, msg)) = action {
            self.write_planned(id, instance_id, &writer, msg)?;
        }
        Ok(())
    }

    /// Requests an IDLE adapter to release resources and transition to SUSPEND.
    pub fn suspend(&self, id: &str) -> io::Result<()> {
        self.send_to_id(id, CoreMsg::Suspend)
    }

    /// Requests a SUSPEND adapter to reload resources and transition back to IDLE.
    pub fn resume(&self, id: &str) -> io::Result<()> {
        self.send_to_id(id, CoreMsg::Resume)
    }

    /// Manually reloads an adapter by halting it and spawning a fresh instance with reset failures.
    pub fn reload_adapter(&self, id: &str) -> io::Result<()> {
        let spec = {
            let adapters = self.adapters.lock_recover();
            let handle = adapters.get(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;
            handle.spec.clone()
        };
        self.halt(id)?;
        self.spawn_adapter_with_failures(spec, 0)?;
        Ok(())
    }

    /// Reloads an adapter by halting it and spawning a fresh instance from a freshly loaded spec.
    pub fn reload_adapter_with_spec(&self, id: &str, spec: AdapterSpec) -> io::Result<()> {
        {
            let adapters = self.adapters.lock_recover();
            if !adapters.contains_key(id) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                ));
            }
        }
        self.halt(id)?;
        self.spawn_adapter_with_failures(spec, 0)?;
        Ok(())
    }

    /// Gracefully halts an adapter subprocess, killing it if it does not exit before the timeout.
    pub fn halt(&self, id: &str) -> io::Result<()> {
        self.halt_checked(id, None)
    }

    /// Halts an adapter only if the given instance is still the active one.
    pub fn halt_adapter_instance(&self, id: &str, instance_id: u64) -> io::Result<()> {
        self.halt_checked(id, Some(instance_id))
    }

    fn halt_checked(&self, id: &str, expected_instance: Option<u64>) -> io::Result<()> {
        let writer = {
            let mut adapters = self.adapters.lock_recover();
            let Some(handle) = adapters.get_mut(id) else {
                return Ok(());
            };
            if let Some(expected) = expected_instance {
                if handle.instance_id != expected {
                    crate::log_warn!(
                        "[voicy] Skipping halt for adapter '{}' (instance {} is no longer active)",
                        id, expected
                    );
                    return Ok(());
                }
            }
            handle.halting = true;
            handle.last_idle_at = None;
            Arc::clone(&handle.writer)
        };

        let _ = send_via_writer(&writer, &CoreMsg::Halt);

        let deadline = Instant::now() + DEFAULT_HALT_TIMEOUT;
        loop {
            let exited = {
                let mut adapters = self.adapters.lock_recover();
                let Some(handle) = adapters.get_mut(id) else {
                    return Ok(());
                };
                if let Some(expected) = expected_instance {
                    if handle.instance_id != expected {
                        return Ok(());
                    }
                }
                match handle.child.try_wait()? {
                    Some(_) => {
                        handle.adapter.state = AdapterState::HALT;
                        handle.resume_sent = false;
                        true
                    }
                    None => false,
                }
            };

            if exited {
                break;
            }
            if Instant::now() >= deadline {
                let mut adapters = self.adapters.lock_recover();
                if let Some(handle) = adapters.get_mut(id) {
                    if expected_instance
                        .map(|expected| handle.instance_id == expected)
                        .unwrap_or(true)
                    {
                        let _ = handle.child.kill();
                        let _ = handle.child.wait();
                        handle.adapter.state = AdapterState::DEAD;
                        handle.resume_sent = false;
                    }
                }
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        {
            let mut adapters = self.adapters.lock_recover();
            if let Some(handle) = adapters.get_mut(id) {
                if expected_instance
                    .map(|expected| handle.instance_id == expected)
                    .unwrap_or(true)
                {
                    handle.fail_waiters("adapter halted");
                }
            }
        }
        Ok(())
    }

    /// Signals shutdown and halts every registered adapter subprocess.
    pub fn halt_all(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let ids: Vec<String> = self.adapters.lock_recover().keys().cloned().collect();
        for id in ids {
            if let Err(e) = self.halt(&id) {
                crate::log_error!("[voicy] Error halting adapter '{}': {}", id, e);
            }
        }
    }

    /// Suspends any IDLE adapter with an empty queue that has exceeded its idle_timeout.
    pub fn tick_idle_timeouts(&self) {
        let mut to_suspend: Vec<(String, Arc<Mutex<UnixStream>>)> = Vec::new();
        {
            let mut adapters = self.adapters.lock_recover();
            let now = Instant::now();
            for (id, handle) in adapters.iter_mut() {
                if handle.adapter.state == AdapterState::IDLE && handle.queue.is_empty() {
                    if let Some(idle_since) = handle.last_idle_at {
                        if now.duration_since(idle_since) >= handle.spec.idle_timeout {
                            handle.last_idle_at = None;
                            to_suspend.push((id.clone(), Arc::clone(&handle.writer)));
                        }
                    }
                }
            }
        }

        for (id, writer) in to_suspend {
            crate::log_info!("[voicy] Adapter '{}' idle timeout reached, suspending", id);
            if let Err(e) = send_via_writer(&writer, &CoreMsg::Suspend) {
                crate::log_warn!("[voicy] Failed to suspend adapter '{}': {}", id, e);
            }
        }
    }

    /// Returns the manager's canonical state for an adapter ID, if registered.
    pub fn state(&self, id: &str) -> Option<AdapterState> {
        self.adapters
            .lock_recover()
            .get(id)
            .map(|h| h.adapter.state)
    }

    /// Returns the primary adapter ID registered for the given stage, if any.
    pub fn primary_id_for_stage(&self, stage: AdapterStage) -> Option<String> {
        self.adapters
            .lock_recover()
            .iter()
            .filter(|(_, h)| h.adapter.stage == stage && h.adapter.is_primary)
            .map(|(id, _)| id.clone())
            .min()
    }

    /// Returns the active primary adapter ID and registered entry for a stage, if any.
    pub fn active_entry_for_stage(&self, stage: AdapterStage) -> Option<(String, AdapterEntry)> {
        let primary_id = self.primary_id_for_stage(stage)?;
        let alive = self
            .adapters
            .lock_recover()
            .get(&primary_id)
            .map(|h| h.is_alive())
            .unwrap_or(false);
        if !alive {
            return None;
        }
        let entry = self.entry_by_name(&primary_id)?;
        Some((primary_id, entry))
    }

    /// Returns the registered adapter entry for the given name.
    pub fn entry_by_name(&self, name: &str) -> Option<AdapterEntry> {
        self.registry
            .lock_recover()
            .get(name.trim())
            .cloned()
    }

    /// Registers configured adapter entries for on-demand spawn and lookup by name.
    pub fn register_entries(&self, entries: Vec<AdapterEntry>) {
        let mut registry = self.registry.lock_recover();
        for entry in entries {
            let name = entry.name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            let mut entry = entry;
            entry.name = name.clone();
            registry.insert(name, entry);
        }
    }

    /// Replaces the registered adapter entries with a freshly loaded configuration.
    pub fn replace_entries(&self, entries: Vec<AdapterEntry>) {
        self.registry.lock_recover().clear();
        self.register_entries(entries);
    }

    /// Spawns every registered adapter that is enabled and marked primary.
    pub fn spawn_primaries(&self) {
        let entries: Vec<AdapterEntry> = self
            .registry
            .lock_recover()
            .values()
            .filter(|e| e.enabled && e.is_primary)
            .cloned()
            .collect();
        for entry in entries {
            if let Err(e) = self.spawn_by_name(&entry.name, SpawnMode::Primary) {
                crate::log_error!(
                    "[voicy] Failed to spawn primary adapter '{}': {}",
                    entry.name, e
                );
            }
        }
    }

    /// Spawns a registered adapter by name with the given spawn mode.
    pub fn spawn_by_name(&self, name: &str, mode: SpawnMode) -> io::Result<String> {
        let _spawn_guard = self.spawn_lock.lock_recover();
        self.spawn_by_name_locked(name, mode)
    }

    fn spawn_by_name_locked(&self, name: &str, mode: SpawnMode) -> io::Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Adapter name must not be empty",
            ));
        }

        {
            let mut adapters = self.adapters.lock_recover();
            match adapters.get(name) {
                Some(handle) if handle.is_alive() => {
                    return Ok(name.to_string());
                }
                Some(_) => {
                    adapters.remove(name);
                }
                None => {}
            }
        }

        let entry = self
            .registry
            .lock_recover()
            .get(name)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' is not registered", name),
                )
            })?;

        let mut spec = entry.to_spec();
        spec.spawn_mode = mode;
        spec.is_primary = entry.is_primary && mode == SpawnMode::Primary;
        self.spawn_adapter_with_failures_locked(spec, 0)
    }

    /// Ensures an adapter is running, spawning it on demand if it is dead or halted.
    pub fn ensure_running(&self, name: &str, mode: SpawnMode) -> io::Result<String> {
        let name = name.trim();
        let _spawn_guard = self.spawn_lock.lock_recover();
        self.spawn_by_name_locked(name, mode)
    }

    /// Halts a named adapter and removes it from the active and stage registries.
    pub fn halt_adapter(&self, name: &str) -> io::Result<()> {
        let name = name.trim();
        let exists = self.adapters.lock_recover().contains_key(name);
        if exists {
            self.halt(name)?;
        }
        self.adapters.lock_recover().remove(name);
        Ok(())
    }

    /// Returns all adapters known from the configuration registry.
    pub fn list_registered(&self) -> Vec<AdapterEntry> {
        let mut list: Vec<AdapterEntry> = self.registry.lock_recover().values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// Returns active adapter runtime metadata.
    pub fn list_active(&self) -> Vec<(String, AdapterStage, AdapterState, bool, SpawnMode)> {
        let adapters = self.adapters.lock_recover();
        let mut list: Vec<(String, AdapterStage, AdapterState, bool, SpawnMode)> = adapters
            .iter()
            .map(|(id, h)| {
                (
                    id.clone(),
                    h.adapter.stage,
                    h.adapter.state,
                    h.adapter.is_primary,
                    h.spec.spawn_mode,
                )
            })
            .collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        list
    }

    fn remove_pong_waiter(&self, id: &str, waiter_id: u64) {
        let mut adapters = self.adapters.lock_recover();
        if let Some(handle) = adapters.get_mut(id) {
            handle.pong_waiters.retain(|(wid, _)| *wid != waiter_id);
        }
    }

    /// Sends a Ping to the given adapter ID and waits for its Pong name payload.
    pub fn ping_id(&self, id: &str, timeout: Duration) -> io::Result<String> {
        let waiter_id = self.next_waiter_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        {
            let mut adapters = self.adapters.lock_recover();
            let handle = adapters.get_mut(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;
            if handle.permanently_failed || !handle.is_alive() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("Adapter '{}' is not alive", id),
                ));
            }
            handle.pong_waiters.push((waiter_id, tx));
        }

        if let Err(e) = self.send_to_id(id, CoreMsg::Ping) {
            self.remove_pong_waiter(id, waiter_id);
            return Err(e);
        }

        match rx.recv_timeout(timeout) {
            Ok(name) => Ok(name),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.remove_pong_waiter(id, waiter_id);
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "adapter died or halted",
                ))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.remove_pong_waiter(id, waiter_id);
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Ping to adapter '{}' timed out", id),
                ))
            }
        }
    }

    /// Spawns an adapter in one-shot mode, sends a single RequestJson, and halts it afterward.
    pub fn request_oneshot(
        &self,
        name: &str,
        payload: Value,
        timeout: Duration,
    ) -> io::Result<Value> {
        let (response, _instance_id) = self.request_oneshot_with_halt_after(
            name,
            CoreMsg::RequestJson {
                req_id: 0,
                payload,
            },
            timeout,
            HaltAfter::AfterStream,
        )?;
        match response {
            AdapterMsg::ResponseJson { payload, .. } => Ok(payload),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Unexpected response from one-shot adapter '{}': {:?}",
                    name, other
                ),
            )),
        }
    }

    /// Spawns an adapter in one-shot mode and registers a streaming request with it.
    /// The caller owns draining the receiver and halting the returned instance according
    /// to `halt_after` after the stream or playback completes.
    pub fn request_oneshot_stream(
        &self,
        name: &str,
        msg: CoreMsg,
        halt_after: HaltAfter,
    ) -> io::Result<(u64, u64, mpsc::Receiver<ResponseEvent>)> {
        let name = name.trim();
        let _ = halt_after;
        let instance_id = {
            let _spawn_guard = self.spawn_lock.lock_recover();
            let already_running = {
                let adapters = self.adapters.lock_recover();
                adapters.get(name).map(|h| h.is_alive()).unwrap_or(false)
            };
            if already_running {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Adapter '{}' is already running", name),
                ));
            }
            self.spawn_by_name_locked(name, SpawnMode::OneShot)?;
            let adapters = self.adapters.lock_recover();
            adapters
                .get(name)
                .map(|h| h.instance_id)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Other,
                        format!("Adapter '{}' disappeared after spawn", name),
                    )
                })?
        };

        match self.request_stream_id(name, msg) {
            Ok((req_id, rx)) => Ok((req_id, instance_id, rx)),
            Err(e) => {
                if let Err(he) = self.halt_adapter_instance(name, instance_id) {
                    crate::log_warn!(
                        "[voicy] Failed to halt one-shot adapter '{}' (instance {}) after stream error: {}",
                        name, instance_id, he
                    );
                }
                Err(e)
            }
        }
    }

    /// Spawns an adapter in one-shot mode, sends a request, and applies the halt policy.
    /// Returns the final response and the spawned instance id so `AfterPlayback` callers
    /// can later call `halt_adapter_instance`.
    pub fn request_oneshot_with_halt_after(
        &self,
        name: &str,
        msg: CoreMsg,
        timeout: Duration,
        halt_after: HaltAfter,
    ) -> io::Result<(AdapterMsg, u64)> {
        let name = name.trim();
        let instance_id = {
            let _spawn_guard = self.spawn_lock.lock_recover();
            let already_running = {
                let adapters = self.adapters.lock_recover();
                adapters.get(name).map(|h| h.is_alive()).unwrap_or(false)
            };
            if already_running {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Adapter '{}' is already running", name),
                ));
            }
            self.spawn_by_name_locked(name, SpawnMode::OneShot)?;
            let adapters = self.adapters.lock_recover();
            adapters
                .get(name)
                .map(|h| h.instance_id)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::Other,
                        format!("Adapter '{}' disappeared after spawn", name),
                    )
                })?
        };

        match self.request_id(name, msg, timeout) {
            Ok(final_msg) => {
                if halt_after == HaltAfter::AfterStream {
                    if let Err(e) = self.halt_adapter_instance(name, instance_id) {
                        crate::log_warn!(
                            "[voicy] Failed to halt one-shot adapter '{}' (instance {}): {}",
                            name, instance_id, e
                        );
                    }
                }
                Ok((final_msg, instance_id))
            }
            Err(e) => {
                if let Err(he) = self.halt_adapter_instance(name, instance_id) {
                    crate::log_warn!(
                        "[voicy] Failed to halt one-shot adapter '{}' (instance {}) after error: {}",
                        name, instance_id, he
                    );
                }
                Err(io::Error::new(io::ErrorKind::Other, e))
            }
        }
    }
}

fn queued_request_id(msg: &CoreMsg) -> Option<u64> {
    match msg {
        CoreMsg::RequestText { req_id, .. }
        | CoreMsg::RequestAudio { req_id, .. }
        | CoreMsg::RequestJson { req_id, .. }
        | CoreMsg::RequestAudioStream { req_id, .. } => Some(*req_id),
        _ => None,
    }
}

fn remove_queued_request(handle: &mut AdapterHandle, req_id: u64) -> bool {
    let before = handle.queue.len();
    handle
        .queue
        .retain(|queued| queued_request_id(queued) != Some(req_id));
    handle.queue.len() != before
}

/// Routes a message according to adapter state and returns any message to write after unlocking.
fn plan_send_locked(
    id: &str,
    handle: &mut AdapterHandle,
    msg: CoreMsg,
) -> io::Result<Option<CoreMsg>> {
    match (&msg, handle.adapter.state) {
        (
            CoreMsg::Ping
            | CoreMsg::RequestText { .. }
            | CoreMsg::RequestAudio { .. }
            | CoreMsg::RequestJson { .. }
            | CoreMsg::RequestAudioStream { .. },
            AdapterState::IDLE,
        ) => {
            handle.last_idle_at = None;
            Ok(Some(msg))
        }
        (
            CoreMsg::Ping
            | CoreMsg::RequestText { .. }
            | CoreMsg::RequestAudio { .. }
            | CoreMsg::RequestJson { .. }
            | CoreMsg::RequestAudioStream { .. },
            AdapterState::BUSY | AdapterState::LAZY,
        ) => {
            handle.queue.push_back(msg);
            Ok(None)
        }
        (
            CoreMsg::Ping
            | CoreMsg::RequestText { .. }
            | CoreMsg::RequestAudio { .. }
            | CoreMsg::RequestJson { .. }
            | CoreMsg::RequestAudioStream { .. },
            AdapterState::SUSPEND,
        ) => {
            handle.queue.push_back(msg);
            if !handle.resume_sent {
                handle.resume_sent = true;
                Ok(Some(CoreMsg::Resume))
            } else {
                Ok(None)
            }
        }
        (
            CoreMsg::Cancel { req_id },
            AdapterState::IDLE | AdapterState::BUSY | AdapterState::SUSPEND,
        ) => {
            if remove_queued_request(handle, *req_id) {
                Ok(None)
            } else {
                Ok(Some(msg))
            }
        }
        (
            CoreMsg::Cancel { req_id },
            AdapterState::LAZY | AdapterState::HALT | AdapterState::DEAD,
        ) => {
            remove_queued_request(handle, *req_id);
            Ok(None)
        }
        (CoreMsg::Suspend, AdapterState::IDLE) => {
            handle.last_idle_at = None;
            Ok(Some(msg))
        }
        (CoreMsg::Resume, AdapterState::SUSPEND) => {
            if handle.resume_sent {
                Ok(None)
            } else {
                handle.resume_sent = true;
                Ok(Some(msg))
            }
        }
        (
            CoreMsg::Halt,
            AdapterState::LAZY
            | AdapterState::IDLE
            | AdapterState::BUSY
            | AdapterState::SUSPEND,
        ) => {
            handle.halting = true;
            handle.last_idle_at = None;
            Ok(Some(msg))
        }
        (_, state) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Cannot send {:?} while adapter '{}' is {:?}",
                msg, id, state
            ),
        )),
    }
}

fn spawn_output_logger<R: std::io::Read + Send + 'static>(
    pipe: R,
    id: String,
    label: &'static str,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            match line {
                Ok(line) => {
                    crate::log_info!("[adapter:{}][{}] {}", id, label, line);
                    let mut tail = tail.lock_recover();
                    if tail.len() >= 20 {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
                Err(_) => break,
            }
        }
    });
}

fn deliver_response(
    pending: &Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>>,
    req_id: u64,
    flags: u8,
    msg: AdapterMsg,
) {
    let is_chunk = flags & FLAG_STREAM_CHUNK != 0 && flags & FLAG_STREAM_END == 0;
    let (tx, event) = {
        let mut map = pending.lock_recover();
        let tx = if is_chunk {
            map.get(&req_id).cloned()
        } else {
            map.remove(&req_id)
        };
        let event = if is_chunk {
            ResponseEvent::Chunk(msg)
        } else {
            ResponseEvent::Done(msg)
        };
        (tx, event)
    };
    if let Some(tx) = tx {
        if tx.send(event).is_err() && is_chunk {
            pending.lock_recover().remove(&req_id);
        }
    }
}

fn send_via_writer(writer: &Arc<Mutex<UnixStream>>, msg: &CoreMsg) -> io::Result<()> {
    let mut guard = writer.lock_recover();
    send_core_msg(&mut *guard, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU64;

    static NEXT_TEST_SOCK: AtomicU64 = AtomicU64::new(1);

    fn request_json(req_id: u64) -> CoreMsg {
        CoreMsg::RequestJson {
            req_id,
            payload: serde_json::json!({ "id": req_id }),
        }
    }

    fn new_test_manager(
        state: AdapterState,
        queue: Vec<CoreMsg>,
        pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>>,
    ) -> (AdapterManager, UnixStream) {
        let path = std::env::temp_dir().join(format!(
            "voicy-manager-test-{}-{}.sock",
            std::process::id(),
            NEXT_TEST_SOCK.fetch_add(1, Ordering::SeqCst)
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let manager = AdapterManager::new(listener);
        let (writer, peer) = UnixStream::pair().unwrap();
        let child = Command::new("true").spawn().unwrap();
        let handle = AdapterHandle {
            adapter: Adapter {
                id: "test".to_string(),
                stage: AdapterStage::Test,
                state,
                is_primary: true,
            },
            capabilities: HashSet::new(),
            instance_id: 1,
            spec: AdapterSpec::new("/bin/true"),
            child,
            writer: Arc::new(Mutex::new(writer)),
            pending,
            queue: queue.into(),
            output_tail: Arc::new(Mutex::new(VecDeque::new())),
            next_req_id: 100,
            last_idle_at: None,
            consecutive_failures: 0,
            permanently_failed: false,
            halting: false,
            resume_sent: false,
            pong_waiters: Vec::new(),
        };
        manager
            .adapters
            .lock_recover()
            .insert("test".to_string(), handle);
        (manager, peer)
    }

    #[test]
    fn cancel_queued_request_removes_it_and_fails_waiter() {
        let pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::sync_channel(STREAM_CHANNEL_CAPACITY);
        pending.lock_recover().insert(7, tx);

        let (manager, mut peer) = new_test_manager(
            AdapterState::BUSY,
            vec![request_json(7), request_json(8), CoreMsg::Ping],
            Arc::clone(&pending),
        );

        manager.cancel_request("test", 7).unwrap();

        {
            let adapters = manager.adapters.lock_recover();
            let handle = adapters.get("test").unwrap();
            let queued: Vec<CoreMsg> = handle.queue.iter().cloned().collect();
            assert_eq!(queued, vec![request_json(8), CoreMsg::Ping]);
            assert!(!handle.pending.lock_recover().contains_key(&7));
        }
        assert_eq!(
            rx.try_recv().unwrap(),
            ResponseEvent::Err("request cancelled".to_string())
        );

        peer.set_nonblocking(true).unwrap();
        let mut byte = [0u8; 1];
        match peer.read(&mut byte) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Ok(n) => panic!("expected no Cancel frame for queued request, read {} bytes", n),
            Err(e) => panic!("unexpected peer read error: {}", e),
        }
    }

    #[test]
    fn cancel_active_request_sends_cancel() {
        let pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (tx, _rx) = mpsc::sync_channel(STREAM_CHANNEL_CAPACITY);
        pending.lock_recover().insert(7, tx);

        let (manager, mut peer) =
            new_test_manager(AdapterState::BUSY, Vec::new(), Arc::clone(&pending));

        manager.cancel_request("test", 7).unwrap();

        let frame = voicy_protocol::read_frame(&mut peer).unwrap().unwrap();
        assert_eq!(
            CoreMsg::from_frame(frame).unwrap(),
            CoreMsg::Cancel { req_id: 7 }
        );
        assert!(manager
            .adapters
            .lock_recover()
            .get("test")
            .unwrap()
            .pending
            .lock_recover()
            .contains_key(&7));

        let planned = {
            let mut adapters = manager.adapters.lock_recover();
            let handle = adapters.get_mut("test").unwrap();
            plan_send_locked("test", handle, CoreMsg::Cancel { req_id: 7 }).unwrap()
        };
        assert_eq!(planned, Some(CoreMsg::Cancel { req_id: 7 }));
    }

    #[test]
    fn validate_hello_stage_allows_matching_stage() {
        assert!(validate_hello_stage("tts", AdapterStage::TTS, AdapterStage::TTS, true).is_ok());
        assert!(validate_hello_stage("tts", AdapterStage::TTS, AdapterStage::TTS, false).is_ok());
    }

    #[test]
    fn validate_hello_stage_allows_non_primary_mismatch() {
        assert!(validate_hello_stage("aux", AdapterStage::TTS, AdapterStage::STT, false).is_ok());
    }

    #[test]
    fn validate_hello_stage_rejects_primary_mismatch() {
        let err = validate_hello_stage("tts", AdapterStage::STT, AdapterStage::TTS, true)
            .expect_err("primary mismatch must be rejected");
        assert!(err.contains("Primary adapter 'tts'"));
    }

    #[test]
    fn capabilities_are_registered_and_queried() {
        let pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (manager, mut peer) = new_test_manager(AdapterState::IDLE, Vec::new(), pending);
        let reader_stream = manager
            .adapters
            .lock_recover()
            .get("test")
            .unwrap()
            .writer
            .lock_recover()
            .try_clone()
            .unwrap();
        let reader_pending = Arc::clone(
            &manager
                .adapters
                .lock_recover()
                .get("test")
                .unwrap()
                .pending,
        );
        manager.spawn_reader_thread(
            "test".to_string(),
            1,
            BufReader::new(reader_stream),
            reader_pending,
        );
        voicy_protocol::send_adapter_msg(
            &mut peer,
            &AdapterMsg::Capabilities {
                capabilities: vec!["streaming_stt".to_string(), "vad".to_string()],
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !manager.has_capability_for_id("test", "streaming_stt")
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(manager.has_capability_for_id("test", "streaming_stt"));
        assert!(manager.has_capability_for_id("test", "vad"));
        assert!(!manager.has_capability_for_id("test", "eou"));
    }

    #[test]
    fn open_and_send_audio_stream_delivers_chunks_and_done() {
        let pending: Arc<Mutex<HashMap<u64, mpsc::SyncSender<ResponseEvent>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (manager, mut peer) =
            new_test_manager(AdapterState::IDLE, Vec::new(), Arc::clone(&pending));
        let reader_stream = manager
            .adapters
            .lock_recover()
            .get("test")
            .unwrap()
            .writer
            .lock_recover()
            .try_clone()
            .unwrap();
        manager.spawn_reader_thread(
            "test".to_string(),
            1,
            BufReader::new(reader_stream),
            Arc::clone(&pending),
        );

        let (req_id, rx) = manager.open_audio_stream("test", Some(serde_json::json!({"stage": "STT"}))).unwrap();
        assert_eq!(req_id, 100);
        let first = voicy_protocol::read_frame(&mut peer).unwrap().unwrap();
        match CoreMsg::from_frame(first).unwrap() {
            CoreMsg::RequestAudioStream { req_id: rid, audio, flags, .. } => {
                assert_eq!(rid, 100);
                assert_eq!(flags, FLAG_STREAM_CHUNK);
                assert_eq!(audio.sample_rate, 16_000);
                assert_eq!(audio.channels, 1);
                assert!(audio.samples.is_empty());
            }
            other => panic!("unexpected first frame: {:?}", other),
        }

        let samples = vec![1.0f32, 2.0];
        let audio = AudioFrame {
            sample_rate: 16_000,
            channels: 1,
            format: voicy_protocol::SampleFormat::F32LE,
            samples: samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
        };
        manager
            .send_stream_audio_frame("test", req_id, audio, None, FLAG_STREAM_CHUNK)
            .unwrap();
        let second = voicy_protocol::read_frame(&mut peer).unwrap().unwrap();
        match CoreMsg::from_frame(second).unwrap() {
            CoreMsg::RequestAudioStream { req_id: rid, flags, .. } => {
                assert_eq!(rid, 100);
                assert_eq!(flags, FLAG_STREAM_CHUNK);
            }
            other => panic!("unexpected stream frame: {:?}", other),
        }

        voicy_protocol::send_adapter_msg(
            &mut peer,
            &AdapterMsg::ResponseJson {
                req_id,
                payload: serde_json::json!({"kind": "commit", "text": "hello"}),
                flags: FLAG_STREAM_CHUNK,
            },
        )
        .unwrap();
        voicy_protocol::send_adapter_msg(
            &mut peer,
            &AdapterMsg::ResponseJson {
                req_id,
                payload: serde_json::json!({"kind": "eou", "at": 1.0, "p": 0.9}),
                flags: FLAG_STREAM_END,
            },
        )
        .unwrap();

        match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
            ResponseEvent::Chunk(AdapterMsg::ResponseJson { payload, .. }) => {
                assert_eq!(payload["kind"], "commit");
            }
            other => panic!("unexpected chunk event: {:?}", other),
        }
        match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
            ResponseEvent::Done(AdapterMsg::ResponseJson { payload, .. }) => {
                assert_eq!(payload["kind"], "eou");
            }
            other => panic!("unexpected done event: {:?}", other),
        }
        assert!(manager
            .send_stream_audio_frame(
                "test",
                req_id,
                AudioFrame {
                    sample_rate: 16_000,
                    channels: 1,
                    format: voicy_protocol::SampleFormat::F32LE,
                    samples: Vec::new(),
                },
                None,
                FLAG_STREAM_END,
            )
            .is_err());
    }
}
