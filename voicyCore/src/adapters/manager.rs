use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use voicy_protocol::{
    recv_msg, send_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(50);
pub const DEFAULT_MAX_FAILURES: u32 = 3;
const DEFAULT_ACCEPT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_HALT_TIMEOUT: Duration = Duration::from_secs(3);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct AdapterSpec {
    pub bin_path: PathBuf,
    pub config: Value,
    pub is_primary: bool,
    pub idle_timeout: Duration,
    pub max_failures: u32,
}

impl AdapterSpec {
    pub fn new(bin_path: impl Into<PathBuf>) -> Self {
        Self {
            bin_path: bin_path.into(),
            config: Value::Null,
            is_primary: true,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            max_failures: DEFAULT_MAX_FAILURES,
        }
    }
}

/// Runtime state and IPC handles for a single spawned adapter subprocess.
pub struct AdapterHandle {
    pub adapter: Adapter,
    spec: AdapterSpec,
    child: Child,
    writer: Arc<Mutex<UnixStream>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>,
    queue: Arc<Mutex<VecDeque<CoreMsg>>>,
    output_tail: Arc<Mutex<VecDeque<String>>>,
    next_req_id: AtomicU64,
    last_idle_at: Option<Instant>,
    idle_timeout: Duration,
    consecutive_failures: u32,
    max_failures: u32,
    permanently_failed: bool,
    halting: bool,
}

#[derive(Clone)]
pub struct AdapterManager {
    adapters: Arc<Mutex<HashMap<String, AdapterHandle>>>,
    stages: Arc<Mutex<HashMap<AdapterStage, Vec<String>>>>,
    listener: Arc<Mutex<UnixListener>>,
    shutdown: Arc<AtomicBool>,
}

impl AdapterManager {
    /// Creates a new lifecycle manager bound to the given Unix socket listener.
    pub fn new(listener: UnixListener) -> Self {
        Self {
            adapters: Arc::new(Mutex::new(HashMap::new())),
            stages: Arc::new(Mutex::new(HashMap::new())),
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
        // crate::log_info!(
        //     "[voicy] Spawning adapter binary: {}",
        //     spec.bin_path.display()
        // );

        println!(
            "[voicy] Spawning adapter binary: {}",
            spec.bin_path.display()
        );
        let mut child = Command::new(&spec.bin_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stream = match self.accept_with_timeout(DEFAULT_ACCEPT_TIMEOUT) {
            Ok(s) => s,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        stream.set_read_timeout(Some(DEFAULT_ACCEPT_TIMEOUT))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let hello: Option<AdapterMsg> = match recv_msg(&mut reader) {
            Ok(m) => m,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        stream.set_read_timeout(None)?;

        let (id, stage) = match hello {
            Some(AdapterMsg::Hello { id, stage }) => (id, stage),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Expected Hello handshake, got {:?}", other),
                ));
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let output_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let writer = Arc::new(Mutex::new(stream));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let adapter = Adapter::new(id.clone(), stage, spec.is_primary);
        let init_msg = CoreMsg::Init {
            config: spec.config.clone(),
        };

        let handle = AdapterHandle {
            adapter,
            spec: spec.clone(),
            child,
            writer: Arc::clone(&writer),
            pending: Arc::clone(&pending),
            queue: Arc::clone(&queue),
            output_tail: Arc::clone(&output_tail),
            next_req_id: AtomicU64::new(1),
            last_idle_at: None,
            idle_timeout: spec.idle_timeout,
            consecutive_failures,
            max_failures: spec.max_failures,
            permanently_failed: false,
            halting: false,
        };

        {
            let mut adapters = self.adapters.lock().unwrap();
            adapters.insert(id.clone(), handle);
        }
        {
            let mut stages = self.stages.lock().unwrap();
            let list = stages.entry(stage).or_default();
            if !list.contains(&id) {
                if spec.is_primary {
                    list.insert(0, id.clone());
                } else {
                    list.push(id.clone());
                }
            }
        }

        if let Err(e) = send_via_writer(&writer, &init_msg) {
            println!("[voicy] Failed to send Init to adapter '{}': {}", id, e);
        }

        println!(
            "[voicy] Adapter '{}' registered for stage {:?} (primary={})",
            id, stage, spec.is_primary
        );

        if let Some(stdout) = stdout_pipe {
            let id = id.clone();
            let tail = Arc::clone(&output_tail);
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    match line {
                        Ok(line) => {
                            println!("[adapter:{}][stdout] {}", id, line);
                            let mut tail = tail.lock().unwrap();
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
        if let Some(stderr) = stderr_pipe {
            let id = id.clone();
            let tail = Arc::clone(&output_tail);
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    match line {
                        Ok(line) => {
                            println!("[adapter:{}][stderr] {}", id, line);
                            let mut tail = tail.lock().unwrap();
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

        self.spawn_reader_thread(id.clone(), reader, pending);
        Ok(id)
    }

    /// Accepts a single incoming adapter socket connection within the given timeout.
    fn accept_with_timeout(&self, timeout: Duration) -> io::Result<UnixStream> {
        let listener = self.listener.lock().unwrap();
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
        mut reader: BufReader<UnixStream>,
        pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>,
    ) {
        let manager = self.clone();
        thread::spawn(move || loop {
            let msg: Option<AdapterMsg> = match recv_msg(&mut reader) {
                Ok(m) => m,
                Err(e) => {
                    println!("[voicy] Adapter '{}' read error: {}", id, e);
                    manager.handle_adapter_dead(&id, &pending);
                    break;
                }
            };

            let Some(msg) = msg else {
                println!("[voicy] Adapter '{}' closed connection (EOF)", id);
                manager.handle_adapter_dead(&id, &pending);
                break;
            };

            match msg {
                AdapterMsg::Hello { .. } => {
                    println!("[voicy] Unexpected duplicate Hello from '{}'", id);
                }
                AdapterMsg::StateChanged { state } => {
                    manager.handle_state_changed(&id, state);
                }
                AdapterMsg::Pong => {
                    println!("[voicy] Pong from adapter '{}'", id);
                }
                AdapterMsg::Response {
                    id: req_id,
                    payload,
                } => {
                    if let Some(tx) = pending.lock().unwrap().remove(&req_id) {
                        let _ = tx.send(Ok(payload));
                    }
                }
                AdapterMsg::Error {
                    id: req_id,
                    message,
                } => {
                    println!(
                        "[voicy] Adapter '{}' error (req {:?}): {}",
                        id, req_id, message
                    );
                    if let Some(req_id) = req_id {
                        if let Some(tx) = pending.lock().unwrap().remove(&req_id) {
                            let _ = tx.send(Err(message));
                        }
                    }
                }
            }
        });
    }

    /// Validates and applies an adapter's reported state change, draining queued work on IDLE.
    fn handle_state_changed(&self, id: &str, next: AdapterState) {
        let mut to_send: Option<(Arc<Mutex<UnixStream>>, CoreMsg)> = None;

        {
            let mut adapters = self.adapters.lock().unwrap();
            let Some(handle) = adapters.get_mut(id) else {
                return;
            };

            match handle.adapter.state.try_transition(next) {
                Ok(prev) => {
                    println!("[voicy] Adapter '{}' state: {:?} -> {:?}", id, prev, next);
                    if next == AdapterState::IDLE {
                        let queued = handle.queue.lock().unwrap().pop_front();
                        if let Some(msg) = queued {
                            handle.last_idle_at = None;
                            to_send = Some((Arc::clone(&handle.writer), msg));
                        } else {
                            handle.last_idle_at = Some(Instant::now());
                        }
                    } else {
                        handle.last_idle_at = None;
                    }
                }
                Err(err) => {
                    println!(
                        "[voicy] Rejected invalid state transition for '{}': {}",
                        id, err
                    );
                }
            }
        }

        if let Some((writer, msg)) = to_send {
            if let Err(e) = send_via_writer(&writer, &msg) {
                println!("[voicy] Failed to drain queued message to '{}': {}", id, e);
            }
        }
    }

    /// Marks an adapter DEAD, fails pending waiters, and restarts it unless halted or past max_failures.
    fn handle_adapter_dead(
        &self,
        id: &str,
        pending: &Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>,
    ) {
        let restart_info: Option<(AdapterSpec, u32, u32, bool)>;
        let crash_tail: Vec<String>;

        {
            let mut adapters = self.adapters.lock().unwrap();
            let Some(handle) = adapters.get_mut(id) else {
                return;
            };

            // patchy work needs to be handled properly
            match handle.child.try_wait() {
                Ok(Some(status)) => {
                    println!(
                        "[voicy] Adapter '{}' exited with code {:?}, signal {:?}",
                        id,
                        status.code(),
                        status.signal()
                    );
                }
                Ok(None) => {
                    println!("[voicy] Adapter '{}' child is still running", id);
                }
                Err(e) => {
                    println!("[voicy] Adapter '{}' try_wait error: {}", id, e);
                }
            }
            crash_tail = handle
                .output_tail
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .collect();

            if handle.halting || self.shutdown.load(Ordering::SeqCst) {
                if handle.adapter.state != AdapterState::HALT {
                    handle.adapter.state = AdapterState::DEAD;
                }
                restart_info = None;
            } else {
                handle.adapter.state = AdapterState::DEAD;
                handle.last_idle_at = None;
                handle.consecutive_failures += 1;

                if handle.consecutive_failures >= handle.max_failures {
                    handle.permanently_failed = true;
                    println!(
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
                        handle.max_failures,
                        handle.adapter.is_primary,
                    ));
                }
            }
        }

        let mut waiters = pending.lock().unwrap();
        for (_, tx) in waiters.drain() {
            let _ = tx.send(Err("adapter died".to_string()));
        }
        drop(waiters);

        if !crash_tail.is_empty() {
            println!("[voicy] Buffered output for adapter '{}':", id);
            for line in crash_tail {
                println!("[voicy]   {}", line);
            }
        }

        if let Some((spec, failures, max_failures, _)) = restart_info {
            println!(
                "[voicy] Restarting adapter '{}' (attempt {}/{})",
                id, failures, max_failures
            );
            if let Err(e) = self.spawn_adapter_with_failures(spec, failures) {
                println!("[voicy] Restart failed for adapter '{}': {}", id, e);
            }
        }
    }

    /// Routes a message directly to an adapter by unique ID, queuing or auto-resuming as needed.
    pub fn send_to_id(&self, id: &str, msg: CoreMsg) -> io::Result<()> {
        let action: Option<(Arc<Mutex<UnixStream>>, CoreMsg)>;

        {
            let mut adapters = self.adapters.lock().unwrap();
            let handle = adapters.get_mut(id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Adapter '{}' not found", id),
                )
            })?;

            if handle.permanently_failed {
                if handle.adapter.is_primary {
                    println!(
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

            match (&msg, handle.adapter.state) {
                (CoreMsg::Ping | CoreMsg::Request { .. }, AdapterState::IDLE) => {
                    handle.last_idle_at = None;
                    action = Some((Arc::clone(&handle.writer), msg));
                }
                (CoreMsg::Ping | CoreMsg::Request { .. }, AdapterState::BUSY) => {
                    handle.queue.lock().unwrap().push_back(msg);
                    action = None;
                }
                (CoreMsg::Ping | CoreMsg::Request { .. }, AdapterState::SUSPEND) => {
                    handle.queue.lock().unwrap().push_back(msg);
                    action = Some((Arc::clone(&handle.writer), CoreMsg::Resume));
                }
                (CoreMsg::Suspend, AdapterState::IDLE) => {
                    handle.last_idle_at = None;
                    action = Some((Arc::clone(&handle.writer), msg));
                }
                (CoreMsg::Resume, AdapterState::SUSPEND) => {
                    action = Some((Arc::clone(&handle.writer), msg));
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
                    action = Some((Arc::clone(&handle.writer), msg));
                }
                (_, state) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "Cannot send {:?} while adapter '{}' is {:?}",
                            msg, id, state
                        ),
                    ));
                }
            }
        }

        if let Some((writer, msg)) = action {
            send_via_writer(&writer, &msg)?;
        }
        Ok(())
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

    /// Sends a correlated Request to a specific adapter ID and waits for its response or timeout.
    pub fn send_request_to_id(
        &self,
        id: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (req_id, rx, pending) = {
            let adapters = self.adapters.lock().unwrap();
            let handle = adapters
                .get(id)
                .ok_or_else(|| format!("Adapter '{}' not found", id))?;

            if handle.permanently_failed {
                return Err(format!("Adapter '{}' permanently failed", id));
            }

            let req_id = handle.next_req_id.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel();
            handle.pending.lock().unwrap().insert(req_id, tx);
            (req_id, rx, Arc::clone(&handle.pending))
        };

        if let Err(e) = self.send_to_id(
            id,
            CoreMsg::Request {
                id: req_id,
                payload,
            },
        ) {
            pending.lock().unwrap().remove(&req_id);
            return Err(e.to_string());
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(_) => {
                pending.lock().unwrap().remove(&req_id);
                Err(format!("Request {} to adapter '{}' timed out", req_id, id))
            }
        }
    }

    /// Sends a correlated Request to the primary adapter for the given stage.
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
            let adapters = self.adapters.lock().unwrap();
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

    /// Gracefully halts an adapter subprocess, killing it if it does not exit before the timeout.
    pub fn halt(&self, id: &str) -> io::Result<()> {
        let writer = {
            let mut adapters = self.adapters.lock().unwrap();
            let Some(handle) = adapters.get_mut(id) else {
                return Ok(());
            };
            handle.halting = true;
            handle.last_idle_at = None;
            Arc::clone(&handle.writer)
        };

        let _ = send_via_writer(&writer, &CoreMsg::Halt);

        let deadline = Instant::now() + DEFAULT_HALT_TIMEOUT;
        loop {
            let exited = {
                let mut adapters = self.adapters.lock().unwrap();
                let Some(handle) = adapters.get_mut(id) else {
                    return Ok(());
                };
                match handle.child.try_wait()? {
                    Some(_) => {
                        handle.adapter.state = AdapterState::HALT;
                        true
                    }
                    None => false,
                }
            };

            if exited {
                break;
            }
            if Instant::now() >= deadline {
                let mut adapters = self.adapters.lock().unwrap();
                if let Some(handle) = adapters.get_mut(id) {
                    let _ = handle.child.kill();
                    let _ = handle.child.wait();
                    handle.adapter.state = AdapterState::DEAD;
                }
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let pending = {
            let adapters = self.adapters.lock().unwrap();
            adapters.get(id).map(|h| Arc::clone(&h.pending))
        };
        if let Some(pending) = pending {
            let mut waiters = pending.lock().unwrap();
            for (_, tx) in waiters.drain() {
                let _ = tx.send(Err("adapter halted".to_string()));
            }
        }
        Ok(())
    }

    /// Signals shutdown and halts every registered adapter subprocess.
    pub fn halt_all(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let ids: Vec<String> = self.adapters.lock().unwrap().keys().cloned().collect();
        for id in ids {
            if let Err(e) = self.halt(&id) {
                println!("[voicy] Error halting adapter '{}': {}", id, e);
            }
        }
    }

    /// Suspends any IDLE adapter with an empty queue that has exceeded its idle_timeout.
    pub fn tick_idle_timeouts(&self) {
        let mut to_suspend: Vec<(String, Arc<Mutex<UnixStream>>)> = Vec::new();
        {
            let mut adapters = self.adapters.lock().unwrap();
            let now = Instant::now();
            for (id, handle) in adapters.iter_mut() {
                if handle.adapter.state == AdapterState::IDLE
                    && handle.queue.lock().unwrap().is_empty()
                {
                    if let Some(idle_since) = handle.last_idle_at {
                        if now.duration_since(idle_since) >= handle.idle_timeout {
                            handle.last_idle_at = None;
                            to_suspend.push((id.clone(), Arc::clone(&handle.writer)));
                        }
                    }
                }
            }
        }

        for (id, writer) in to_suspend {
            println!("[voicy] Adapter '{}' idle timeout reached, suspending", id);
            if let Err(e) = send_via_writer(&writer, &CoreMsg::Suspend) {
                println!("[voicy] Failed to suspend adapter '{}': {}", id, e);
            }
        }
    }

    /// Returns the manager's canonical state for an adapter ID, if registered.
    pub fn state(&self, id: &str) -> Option<AdapterState> {
        self.adapters
            .lock()
            .unwrap()
            .get(id)
            .map(|h| h.adapter.state)
    }

    /// Returns the primary adapter ID registered for the given stage, if any.
    pub fn primary_id_for_stage(&self, stage: AdapterStage) -> Option<String> {
        self.stages
            .lock()
            .unwrap()
            .get(&stage)
            .and_then(|ids| ids.first().cloned())
    }
}

fn send_via_writer(writer: &Arc<Mutex<UnixStream>>, msg: &CoreMsg) -> io::Result<()> {
    let mut guard = writer.lock().unwrap();
    send_msg(&mut *guard, msg)
}
