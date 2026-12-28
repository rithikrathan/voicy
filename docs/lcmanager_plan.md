# Adapter Lifecycle Manager Plan

Target location: `voicyCore/src/adapters/manager.rs` (re-exported from `voicyCore/src/adapters/interface.rs` / `mod.rs`).

## 1. Ownership & Registry
- **`voicyProtocol::Adapter`**: add `is_primary: bool` (alongside `id`, `stage`, `state`).
- **`AdapterManager`**: owns:
  - `adapters: Arc<Mutex<HashMap<String, AdapterHandle>>>`
  - `stages: Arc<Mutex<HashMap<AdapterStage, Vec<String>>>>` (`STT`/`TTS` resolve to 1 active ID; pre/post stages can chain 0..N).
- **`AdapterHandle`**: holds:
  - `adapter: Adapter` (canonical `id`, `stage`, `state`, `is_primary` mirrored from the child)
  - `child: Child`
  - `writer: Arc<Mutex<UnixStream>>` (cloned for sending `CoreMsg` without blocking the reader thread)
  - `pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>` (maps `Request { id }` to its caller)
  - `queue: Arc<Mutex<VecDeque<CoreMsg>>>` (buffers `Request`/`Ping` when state is `BUSY` or `SUSPEND`)
  - `next_req_id: AtomicU64`
  - `last_idle_at: Option<Instant>` (tracks when the adapter entered `IDLE` with an empty queue)
  - `idle_timeout: Duration` (per-adapter `idleTimeout` from config, default `50s`)
  - `consecutive_failures: u32` and `max_failures: u32` (configurable, default `3`)
  - `permanently_failed: bool`

## 2. Enforcing State Transitions

Both parent and child share `AdapterState::try_transition` in `voicyProtocol/src/lib.rs`:

- **Child side**: calls `adapter.transition(next, &mut write_stream)` to validate locally and emit `AdapterMsg::StateChanged { state }`.
- **Parent side (authority)**: validates every incoming `AdapterMsg::StateChanged { state }` with `handle.adapter.state.try_transition(state)`.
  - Valid: update `handle.adapter.state`.
  - Invalid: log a warning and reject the update (do not mutate local state; optionally send `CoreMsg::Halt` if the adapter is out of sync).
- **Parent-only state (`DEAD`) & restarts**: `can_transition_to` does not allow a child to report `DEAD`. Only `AdapterManager` sets `handle.adapter.state = AdapterState::DEAD` directly when the socket hits EOF or `child.try_wait()` shows an exit.
  - Increment `consecutive_failures` and attempt restart.
  - Reset `consecutive_failures = 0` once the adapter reaches `IDLE` and handles work normally.
  - If `consecutive_failures >= max_failures` (default `3`, configurable): set `permanently_failed = true` and stop restarting. Report the failure; if `adapter.is_primary`, log the problem and silently ignore subsequent requests.
- **Pre-send gating & request queue**: before `AdapterManager::send()` forwards a `CoreMsg`:
  - `Request` / `Ping`:
    - `IDLE`: send immediately.
    - `BUSY`: push onto `queue`; drain next item when `StateChanged(IDLE)` arrives.
    - `SUSPEND`: push onto `queue` and trigger `CoreMsg::Resume` (reloads models/resources); drain once `StateChanged(IDLE)` arrives.
  - `Suspend`: allowed only when `state == IDLE` (sent automatically when `last_idle_at.elapsed() >= idle_timeout` and `queue` is empty).
  - `Resume`: allowed only when `state == SUSPEND`.
  - `Halt`: allowed from `LAZY | IDLE | BUSY | SUSPEND`.
- **Idle timeout**: per-adapter `idleTimeout` variable in config (default `50s`). When `IDLE` for that duration with an empty queue, `AdapterManager` sends `CoreMsg::Suspend`. In `voicyAdapters/template`, `CoreMsg::Suspend` prints `resources released` and transitions to `SUSPEND`.

## 3. Synchronization Model

- **Writer vs Reader split**: `UnixStream` is cloned once — the reader thread owns `BufReader<UnixStream>` exclusively, while callers lock `writer: Arc<Mutex<UnixStream>>` only for the duration of `send_msg`. No read/write deadlock.
- **Short critical sections**: lock `adapters` only to look up/update state or insert/remove a `pending` sender. Never hold the `adapters` mutex while waiting on socket reads, `child.wait()`, or a response channel.
- **Request/Response correlation**: `send_request(id, payload)` allocates a `u64` via `AtomicU64`, registers a oneshot `mpsc::Sender` in `pending`, sends `CoreMsg::Request { id, payload }`, drops the locks, and blocks on `rx.recv_timeout(...)`. The reader thread removes `id` from `pending` on `AdapterMsg::Response` / `AdapterMsg::Error` and wakes the caller.
- **Handshake synchronization**: when spawning, `spawn_adapter()` waits on `listener.accept()` with a read timeout for `AdapterMsg::Hello { id, stage }`. Only after `Hello` succeeds does it insert into `adapters`, send `CoreMsg::Init { config }`, and start the background reader thread.
- **Crash cleanup**: on EOF or socket error, the reader thread acquires `adapters`, sets `state = AdapterState::DEAD`, drains all `pending` senders with `Err("adapter died")`, and calls `child.try_wait()` to reap the zombie if already exited.

## 4. Lifecycle Flow

1. **Spawn**: `Command::new(bin_path).spawn()` -> accept connection on `voicyAdapter.sock` -> wait for `Hello` -> send `Init { config }` -> wait for `StateChanged(IDLE)`.
2. **Active**: route `Ping` / `Request` while `IDLE`; child emits `BUSY` -> `Response`/`Pong` -> `IDLE`.
3. **Suspend / Resume**: send `CoreMsg::Suspend` (wait for `StateChanged(SUSPEND)`); send `CoreMsg::Resume` (wait for `StateChanged(IDLE)`).
4. **Halt / Shutdown**: send `CoreMsg::Halt`, wait with a short timeout for `StateChanged(HALT)` + `child.wait()`, then fall back to `child.kill()` + `child.wait()`. Mark `HALT` (or `DEAD` if killed).

## 5. Daemon Wiring

- Replace the single blocking `adapter_socket_listener.accept()?` in `voicyCore/src/daemon/mod.rs` with `AdapterManager`.
- Route `TEST:` / `Ping` through `AdapterManager` to send `CoreMsg::Ping` and observe `AdapterMsg::Pong` / `StateChanged`.
- `voicyAdapters/template/src/main.rs` already handles `CoreMsg::Resume` as a no-op that falls through to `transition(IDLE)`, so no protocol change is required to start implementing this.
