# Voicy Mass Refactor Plan (Read-Only Audit)

> **Active Concurrent Edits Detected (Do Not Touch Without Coordinating)**
> `git status` and file mtimes show active edits from other agents as of `2026-12-27 10:21 +0530`:
> - `M voicyCore/src/adapters/manager.rs` (mtime `10:21:08`): added `AdapterSpec::{id, stage}` and `validate_hello_stage`, **currently breaks compile** because `send_via_writer` was deleted while still called at lines `249, 444, 712, 1117, 1185`, `stage` is undefined at line `253`, and `test_validate_hello_stage` references non-existent `AdapterStage::Production` at lines `1751–1752`.
> - `M voicyCore/src/adapters/adapter_config.rs`: updated `AdapterEntry::to_spec()` with `id` and `stage`.
> - `M voicyAdapters/voicy_phonon_tts_adapter/src/main.rs` (mtime `10:21:52`): added `MissingVoicePolicy` + `resolve_voice` + `LoadedModel.available_voices`, **currently breaks compile** at line `743` calling removed `default_voice_for_model(&model_cfg)`.
> - `M voicyCore/src/daemon/{commands.rs,recording.rs,mod.rs}` (mtime `10:04–10:17`): switched `recording.rs` (`start_recording`, `stop_recording`, `cancel_recording`) and `commands.rs` (`handle_recording_command`) from `&ctx.tts_manager` to `&ctx.playback` (`PlaybackService`), and derived `Clone` on `ParsedCommand`.
> - `?? voicyAdapters/voicy_{audio_post,audio_pre,dispatch,text_post,text_pre}_adapter/` (created `09:26`): 5 untracked workspace crates totaling **1,673 lines** auto-included by `Cargo.toml`'s `voicyAdapters/*` glob.

---

## Executive Summary

### Top 5 Highest-ROI Simplifications
1. **Extract a shared adapter runtime SDK (`voicyAdapters/voicy_adapter_sdk`)**: Eliminates ~675 gross lines (~455 net) across `edge_tts`, `phonon_tts`, `whisper_onnx`, and `template` (and ~450 more if the 5 new adapters are kept) covering `lock()`, `get_runtime_dir()`, `UnixStream` connect + `Hello`/`IDLE`, `WorkerContext` / `AdapterRunner`, `transition_*` helpers, `check_interrupt`, `TaskOutcome`/`Interrupt`, and the `Cancel`/`Suspend`/`Resume`/`Halt` loop.
2. **Consolidate PCM framing & runtime/meta helpers into `voicyProtocol`**: Deduplicates `encode_f32_le`, `decode_pcm_mono` / `decode_audio_frame` / `decode_pcm`, `PcmChunker` (`f32` & byte-aligned), `get_runtime_dir()` (empty-string-safe), `parse_setting`, and `non_empty_str` / `resolve_meta_options` across `voicyCore` and every adapter (~180 net lines saved).
3. **Deduplicate `AdapterManager` & `PipelineRouter` request/stream plumbing**: Merges `request_oneshot_stream` + `request_oneshot_with_halt_after` spawn guards, merges `spawn_by_name`/`ensure_running`, removes unused request APIs (`send_to_stage`, `send_request_to_*`, `reload_adapter`, `request_oneshot*`), unifies `PipelineRouter::collect_text_stream` with `transcribe`'s 25 ms cancel loop, and extracts `run_text_stage_adapter` for `postprocess_text` / `preprocess_text_for_adapter` (~250 net lines saved).
4. **Collapse `PlaybackService` sink-polling loops & fix stream media-pause bug**: Extracts shared `sync_sink_pause_and_cancel` + `drain_sink_until_empty` inside `voicyCore/src/tts/playback.rs` (~70 net lines saved) and defers `pause_media()` + `play_tts_start_sound()` until first non-empty audio chunk.
5. **Unify CLI / Daemon / MCP / WS control-plane helpers & delete dead code**: Centralizes `DaemonStatus` computation (`STATUS` vs `STATUS_FULL`), `SpeakPayload` serde model, voice-catalog loading, tmux pane resolution, and fixes the `voicy target clear <slot>` bug (`main.rs:355` sending `TARGET:CLR_SLOT:SLOT:n` which `commands.rs` treats as target name `"CLR_SLOT"`) (~220 net lines saved).

### Rough Total Lines Removable
- **Tracked crates only (`voicyProtocol`, `voicyCore`, 4 existing adapters)**: **~1,175–1,300 net lines** removable (~1,600 gross lines replaced by ~350–400 shared SDK/helper lines).
- **Including the 5 untracked pre/post/dispatch adapters**:
  - **~2,850+ net lines** if those 5 unused crates are removed (they currently duplicate built-in `stt/preprocess.rs`, `stt/postprocess.rs`, and `tts/preprocess.rs`).
  - **~1,650+ net lines** if those 5 crates are kept and migrated onto `voicy_adapter_sdk` + `voicy_protocol` PCM helpers.

---

## Duplication Inventory Table

| Pattern | Duplicated Files & Symbols | Rough Line Count | Recommended Home |
|---|---|---:|---|
| Poison-tolerant `lock()`, `get_runtime_dir()` | `voicyCore/src/paths.rs:13` (`get_runtime_dir`); `template/src/main.rs:19`; `edge_tts/src/main.rs:27,33`; `phonon_tts/src/main.rs:30,36`; `whisper_onnx/src/main.rs:26,32`; plus 5 new adapters (`audio_post:144`, `audio_pre:278`, `dispatch:55`, `text_post:104`, `text_pre:112`); inline `unwrap_or_else(into_inner)` in `pipeline.rs` & `playback.rs` | ~110 | `voicyProtocol` (`runtime_dir()`), `voicy_adapter_sdk` (`lock()`) |
| Adapter state transitions & wire send (`send_adapter`, `transition_if_state`, `transition_adapter_parts`, `transition_busy`) | `edge_tts:354–403`; `phonon_tts:520–569`; `whisper_onnx:574–623` | ~165 | `voicy_adapter_sdk::AdapterLink` (or `Adapter` methods in `voicyProtocol`) |
| Worker task loop, `Interrupt`, `TaskOutcome`, `check_interrupt`, `send_request_error`, socket `Hello`/`IDLE`/`CoreMsg` dispatch loop | `edge_tts:300–352, 803–1039`; `phonon_tts:483–518, 809–1071`; `whisper_onnx:537–572, 749–1036`; `template:27–100`; plus 5 new adapters (`100–140` lines each) | ~1,100 | `voicy_adapter_sdk` (`AdapterService`, `AdapterHandler` trait, `RequestToken`) |
| `parse_setting` / `parse_value` / `non_empty_str` / `trim_non_empty` / `resolve_request_options` (`meta.options` -> `meta` precedence) | `edge_tts:124–182`; `phonon_tts:129–145, 232–293`; `whisper_onnx:304–353` | ~165 | `voicy_adapter_sdk::config` (`parse_setting`, `meta_str`, `meta_option`) |
| `resolve_model` 3-tier alias selection (`requested` -> `default_model` -> single entry) | `phonon_tts:295–331`; `whisper_onnx:355–384` | ~65 | `voicy_adapter_sdk::config::resolve_model_entry` |
| PCM F32LE/I16LE encode/decode + downmix & `PcmChunker` + `send_audio_chunk` | `pipeline.rs:140–189` (`encode_f32_le`, `decode_pcm_mono`); `whisper_onnx:475–518` (`decode_audio_frame`); `edge_tts:212–254, 518–538`; `phonon_tts:404–444, 650–671`; `audio_pre:232–276`; `audio_post:43–72` | ~270 | `voicyProtocol::pcm` (`encode_f32_le`, `decode_pcm_mono`, `PcmChunker`) |
| `ActiveRequestGuard` | `edge_tts:279–294` (used); `phonon_tts:467–481` (dead/unused) | ~30 | Keep in `edge_tts` (or `RequestTracker` in SDK); delete from `phonon_tts` |
| One-shot spawn guard + `already_running` check + `instance_id` fetch | `voicyCore/src/adapters/manager.rs:1327–1370` vs `1376–1431` | ~50 | Private helper `AdapterManager::spawn_oneshot_locked` |
| `spawn_by_name` vs `ensure_running` | `voicyCore/src/adapters/manager.rs:1166–1170` vs `1202–1208` | ~10 | Merge into `ensure_running` or remove redundant wrapper |
| Text/STT stream collection (`deadline` + `ResponseText`/`ResponseJson` + cancel) & text stage fallback | `voicyCore/src/adapters/pipeline.rs:248–303` vs `482–561`; `563–595` vs `626–651` | ~130 | Private helpers `collect_text_stream_with_cancel`, `run_text_stage` in `pipeline.rs` |
| Sink pause/cancel/empty polling loops | `voicyCore/src/tts/playback.rs:254–273, 319–364, 367–385` | ~85 | Private helpers `sync_sink_and_cancelled`, `drain_sink` in `playback.rs` |
| Daemon status string resolution (`STATUS` vs `STATUS_FULL`) | `voicyCore/src/daemon/commands.rs:259–292` vs `309–319` | ~35 | `get_daemon_status` reused by `STATUS_FULL` |
| `SpeakPayload` JSON schema (`SPEAK:...`) | `main.rs:699–716`; `daemon/handlers.rs:69–100`; `mcp/tools.rs:101–135`; `ws_server/actions.rs:111–121` | ~60 | Shared `SpeakPayload` / `DaemonCommand` serde type in `voicyCore::comms` (or `voicyCore::daemon`) |
| Voice catalog file loading & `LIST_VOICES` text parsing | `daemon/handlers.rs:359–394`; `ws_server/actions.rs:43–82`; `mcp/tools.rs:138–171` | ~90 | Single `host::voices` / `paths::get_voices_json_paths` helper |
| Target/tmux pane resolution & `list-panes` shelling | `main.rs:344–414`; `mcp/tools.rs:173–279`; `ws_server/actions.rs:171–244`; `ws_server/panes.rs:5–99`; `host/tmux.rs:26–79` | ~160 | `host::tmux` (`list_panes`, `resolve_target_expr`) |
| Built-in audio/text preprocessing & postprocessing copied into new adapters | `stt/preprocess.rs` vs `voicy_audio_pre_adapter`; `stt/postprocess.rs` vs `voicy_text_post_adapter`; `tts/preprocess.rs` vs `voicy_text_pre_adapter` | ~550 | Delete the 5 unused adapters OR extract `voicy_core` pure algorithms if adapters are kept |

---

## Phased Refactor Plan

> **Pre-flight Prerequisite:** Coordinate with the active editor(s) to resolve the live compile breakages in `manager.rs` (missing `send_via_writer`, undefined `stage`, `AdapterStage::Production`) and `voicy_phonon_tts_adapter/src/main.rs` (missing `default_voice_for_model`) before starting Phase 1.

### Phase 1: Pure Protocol & Shared Primitive Helpers (Smallest / Safest)
**Goal:** Centralize `runtime_dir()`, PCM byte conversion, `PcmChunker`, and `lock()` in `voicyProtocol` (zero new dependencies, pure `std`).

- **Files to touch:**
  - `voicyProtocol/src/lib.rs` (or add `voicyProtocol/src/pcm.rs` re-exported from `lib.rs`)
  - `voicyCore/src/paths.rs`
  - `voicyCore/src/adapters/pipeline.rs`
  - `voicyAdapters/{template,voicy_edge_tts_adapter,voicy_phonon_tts_adapter,voicy_whisper_onnx_adapter}/src/main.rs`
- **Exact shared API signatures in `voicy_protocol`:**
  ```rust
  pub fn runtime_dir() -> std::path::PathBuf; // checks var_os("XDG_RUNTIME_DIR") non-empty -> "/tmp"
  pub fn lock_unpoisoned<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T>;
  pub fn encode_f32_le(samples: &[f32]) -> Vec<u8>;
  pub fn decode_pcm_mono(bytes: &[u8], channels: u16, format: SampleFormat) -> Result<Vec<f32>, String>;

  pub struct PcmChunker { /* chunk_bytes, pending: Vec<u8> */ }
  impl PcmChunker {
      pub fn new(chunk_samples: usize) -> Self; // clamps >= 1, * 4 bytes
      pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<Vec<u8>>;
      pub fn push_f32(&mut self, samples: &[f32]) -> Vec<Vec<u8>>;
      pub fn finish_bytes(self) -> Vec<u8>; // truncates to 4-byte F32LE alignment
  }
  ```
- **Concrete steps:**
  1. Add `runtime_dir()`, `lock_unpoisoned()`, `encode_f32_le()`, `decode_pcm_mono()`, and `PcmChunker` (plus `AudioFrame::to_mono_f32(&self)`) in `voicyProtocol`.
  2. Replace `paths::get_runtime_dir()` body with `voicy_protocol::runtime_dir()` (fixes the empty-`XDG_RUNTIME_DIR` bug noted in `docs/adapter_integration_review.md`).
  3. Replace `pipeline.rs::{encode_f32_le, decode_pcm_mono}`, `edge_tts::PcmChunker`, `phonon_tts::{samples_to_bytes, PcmChunker}`, `whisper_onnx::decode_audio_frame` (keeping the `sample_rate != 16_000` check around `decode_pcm_mono`), and all adapter `get_runtime_dir`/`lock` copies with `voicy_protocol` calls.
- **Behavior-preservation invariants:**
  - `decode_pcm_mono` preserves exact `i16 -> f32` divisor (`32768.0`), zero-channel rejection, alignment check (`bytes.len() % (sample_bytes * channels) != 0`), and arithmetic channel averaging.
  - `PcmChunker` emits exact `chunk_samples * 4`-byte chunks and truncates remainder to a 4-byte multiple (`finish_bytes()`), returning empty `Vec` when remainder `< 4` bytes.
- **Lock-ordering safety:** `lock_unpoisoned` only wraps `Mutex::lock()` poison recovery; no lock nesting changes.
- **Offline verification:**
  ```bash
  cargo test -p voicy_protocol --offline
  cargo check --workspace --offline
  ```

---

### Phase 2: Dead-Code Removal & `voicyCore` Control-Plane Hygiene
**Goal:** Remove unused functions/wrappers, fix `voicy target clear <slot>`, unify status/voices/speak payloads, and switch adapter manager/pipeline logs from `println!` to `crate::log_*!`.

- **Files to touch:**
  - `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`
  - `voicyCore/src/paths.rs`, `voicyCore/src/comms/ipc.rs`, `voicyCore/src/host/{output,target,tmux}.rs`, `voicyCore/src/tts/{mod.rs,engine/phonon.rs}`, `voicyCore/src/stt/postprocess.rs`
  - `voicyCore/src/main.rs`, `voicyCore/src/daemon/{mod,commands,handlers}.rs`, `voicyCore/src/mcp/tools.rs`, `voicyCore/src/comms/remote/ws_server/{actions,panes}.rs`
- **Exact shared API / types:**
  ```rust
  // voicyCore/src/comms/ipc.rs (or voicyCore/src/daemon/protocol.rs)
  #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
  pub struct SpeakPayload {
      pub text: String,
      #[serde(skip_serializing_if = "Option::is_none")] pub voice: Option<String>,
      #[serde(skip_serializing_if = "Option::is_none")] pub volume: Option<f32>,
      #[serde(skip_serializing_if = "Option::is_none")] pub adapter: Option<String>,
      #[serde(default)] pub oneshot: bool,
      #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
      #[serde(skip_serializing_if = "Option::is_none")] pub options: Option<serde_json::Value>,
  }

  // voicyCore/src/host/tmux.rs
  pub struct TmuxPaneInfo { pub id: String, pub label: String, pub command: String, pub active: bool, pub title: String }
  pub fn list_panes_info() -> Result<Vec<TmuxPaneInfo>, String>;
  pub fn resolve_target_or_here(target: &str) -> Result<String, String>;

  // voicyCore/src/host/voices.rs (or tts/voices.rs)
  pub struct VoiceEntry { pub name: String, pub description: String }
  pub fn load_voice_catalog() -> Result<Vec<VoiceEntry>, String>;
  ```
- **Concrete steps:**
  1. Remove unused `ActiveRequestGuard` & `active_req_id` from `voicy_phonon_tts_adapter/src/main.rs` (`461, 467–481, 921, 984, 993`).
  2. Delete dead core items: `paths::get_target_file_path`, `ipc::cleanup_socket`, `output::deliver_text`, `output::format_btw_instruction`, `target::{clear_slot, clear_primary}`, `tmux::{is_tmux_running, is_pane_alive}`, `tts::create_engine`, `phonon::TtsManager::new`, `stt::postprocess::RULES_CONFIG_FILENAME`.
  3. Fix `voicy target clear <slot>` bug: in `main.rs:355`, emit `format!("TARGET:none:SLOT:{}", s)` (matching `commands.rs:125` and `ws_server/actions.rs:226`), and update `mcp/tools.rs:201` from `TARGET::SLOT:` to `TARGET:none:SLOT:`.
  4. In `daemon/commands.rs:309–319`, have `STATUS_FULL` call `get_daemon_status(recorder, worker, ctx)` instead of duplicating the status `if/else` chain.
  5. Deduplicate `SpeakPayload` across `main.rs`, `daemon/handlers.rs`, `mcp/tools.rs`, and `ws_server/actions.rs`.
  6. Unify voice catalog loading (`paths::get_voices_json_paths()`) and tmux pane listing (`tmux::list_panes_info()`, `tmux::resolve_target_or_here()`).
  7. In `daemon/mod.rs:356–361`, spawn a thread for `SPEAK:` (matching `TEST:` and `ADAPTER:*`) so `--oneshot` or `TextPreprocess` adapters never block `STOP_TTS`/`CANCEL`/`STATUS`; wire `TEST:CLOSE` in `commands.rs:handle_test_command`.
- **Behavior-preservation invariants:**
  - `STATUS` & `STATUS_FULL` JSON keys and string values remain backward compatible (`STATUS_FULL` gains accurate `client_listening`/`client_transmitting` states when client mode is active, or preserve `"idle"` if remote widget expects that — verify `ws_server/actions.rs`).
  - `SPEAK:<raw text>` fallback in `handlers.rs:94` remains supported when payload is not JSON.
  - `STOP_TTS`, `TTS_CLEAR_AND_STOP`, and `LIST_VOICES` remain fast/inline on the accept loop while only `SPEAK:` spawns a thread.
- **Lock-ordering safety:** Spawned `SPEAK:` handler only clones `Arc` handles (`pipeline`, `tts_manager`, `shared_state`, `ws_server`), never holding `DaemonContext` mutably across threads.
- **Offline verification:**
  ```bash
  cargo test -p voicy --offline
  ```

---

### Phase 3: Extract `voicy_adapter_sdk` (Deduplicate All Adapter Runtimes)
**Goal:** Move the ~675+ lines of duplicated adapter socket/state/worker/config scaffolding into a dedicated library crate `voicyAdapters/voicy_adapter_sdk` (auto-discovered by `voicyAdapters/*` workspace glob).

- **Files to touch:**
  - Create `voicyAdapters/voicy_adapter_sdk/{Cargo.toml,src/lib.rs}` (deps: `voicy_protocol`, `serde`, `serde_json` — all already in `[workspace.dependencies]`).
  - Migrate `voicyAdapters/template/src/main.rs`
  - Migrate `voicyAdapters/voicy_edge_tts_adapter/src/main.rs`
  - Migrate `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`
  - Migrate `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs`
  - Migrate (or delete in Cleanup) the 5 new pre/post/dispatch adapters.
- **Exact shared API signatures in `voicy_adapter_sdk`:**
  ```rust
  pub struct AdapterContext { /* adapter: Arc<Mutex<Adapter>>, writer: Arc<Mutex<UnixStream>>, active_req_id, cancelled, shutdown, name */ }
  impl AdapterContext {
      pub fn name(&self) -> &str;
      pub fn send(&self, msg: &AdapterMsg) -> io::Result<()>;
      pub fn send_error(&self, req_id: Option<u64>, code: u16, msg: impl Into<String>);
      pub fn send_audio_f32(&self, req_id: u64, sample_rate: u32, samples: Vec<u8>, flags: u8) -> io::Result<()>;
      pub fn check_interrupt(&self, req_id: u64) -> Option<Interrupt>;
      pub fn state(&self) -> AdapterState;
      pub fn active_req_id(&self) -> u64;
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum Interrupt { Cancelled, Shutdown }

  #[derive(Debug, PartialEq, Eq)]
  pub enum TaskOutcome { Completed, Cancelled, Shutdown, Failed(String) }

  pub enum AdapterRequest {
      Text { req_id: u64, text: String, meta: Option<Value> },
      Audio { req_id: u64, audio: AudioFrame, meta: Option<Value> },
      Json { req_id: u64, payload: Value },
  }

  pub trait AdapterHandler: Send + 'static {
      fn on_init(&mut self, _ctx: &AdapterContext, _config: &Value) -> Result<(), String> { Ok(()) }
      fn on_preload(&mut self, _ctx: &AdapterContext) {}
      fn on_unload(&mut self, _ctx: &AdapterContext) {} // called only when state == SUSPEND
      fn on_cancel(&self, _ctx: &AdapterContext, _req_id: u64) {} // called immediately on reader thread
      fn on_halt(&self, _ctx: &AdapterContext) {} // called immediately on reader thread
      fn handle_request(&mut self, ctx: &AdapterContext, req: AdapterRequest) -> TaskOutcome;
  }

  pub fn run_adapter<H: AdapterHandler>(
      default_id: &str,
      stage: AdapterStage,
      handler: H,
  ) -> io::Result<()>;

  // Config / meta helpers:
  pub fn parse_setting<T: serde::de::DeserializeOwned>(map: &serde_json::Map<String, Value>, key: &str) -> Option<T>;
  pub fn parse_value<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<T>;
  pub fn non_empty_str(value: Option<&Value>) -> Option<&str>;
  pub fn trim_non_empty(value: String) -> Option<String>;
  pub fn meta_str<'a>(meta: Option<&'a Value>, key: &str) -> Option<&'a str>; // top-level overrides meta.options
  pub fn meta_option<T: serde::de::DeserializeOwned>(meta: Option<&Value>, key: &str) -> Option<T>;
  pub fn resolve_model_entry<'a, M>(
      models: &'a BTreeMap<String, M>,
      requested: Option<&str>,
      default_model: Option<&str>,
  ) -> Result<(String, &'a M), String>;
  ```
- **Concrete steps:**
  1. Implement `run_adapter` in `voicy_adapter_sdk`: resolves `VOICY_ADAPTER_ID`, connects `voicy_protocol::runtime_dir().join("voicyAdapter.sock")`, sends `Hello`, transitions to `IDLE`, spawns worker thread polling `rx.recv_timeout(25ms)`, handles `Init` (`on_init` + enqueue `Preload`), `Ping` (`BUSY -> Pong -> IDLE`), `Request*` (`BUSY -> handle_request -> IDLE`, sending `Error { code: 499, message: "cancelled" }` on `Cancelled` and `code: 1` on `Failed`), `Cancel` (`cancelled.insert(req_id)` + `on_cancel`), `Suspend` (`IDLE -> SUSPEND` via `transition_if_state`, enqueue `Unload`), `Resume` (`SUSPEND -> IDLE`), and `Halt` (`shutdown.store(true)` + `on_halt`).
  2. Port `edge_tts`: implements `AdapterHandler` (stores `EdgeSettings` + `active_child: Arc<Mutex<Option<Child>>>`; `on_cancel` checks `should_kill_for_cancel(ctx.active_req_id(), req_id)` and kills child; `on_halt` kills child; `handle_request` handles `RequestText` and returns `Failed("Unsupported...")` for others).
  3. Port `phonon_tts` and `whisper_onnx`: implement `AdapterHandler` with `on_init`, `on_preload`, `on_unload`, and `handle_request`. Note `whisper_onnx::on_init` returns `Err(e)` so SDK sends `AdapterMsg::Error { req_id: None, code: 1, message: ... }` (preserving exact validation error behavior).
  4. Port `template` (implementing `AdapterHandler` with `handle_request` returning unsupported error, or keeping `template` minimal if intended as a standalone copy-paste starting point).
- **Behavior-preservation invariants:**
  - `edge_tts` `Suspend` becomes consistent with `phonon_tts` & `whisper_onnx` by guarding `IDLE -> SUSPEND` via `transition_if_state` (already a no-op during `BUSY` because `can_transition_to` rejects `BUSY -> SUSPEND`).
  - `Preload` and `Unload` execute sequentially on the worker thread so heavy `Synth`/`WhisperRecognizer` drop/load never stalls the socket reader loop.
  - `meta_str` preserves exact precedence: `meta[key]` overrides `meta["options"][key]`.
- **Lock-ordering safety:**
  - Strict lock hierarchy in `AdapterContext`: `adapter -> writer`. `AdapterContext::send` ONLY locks `writer` (never called while holding `adapter`).
  - `AdapterContext::state()` reads and **immediately drops** the `adapter` guard BEFORE calling `handler.on_unload(ctx)` so `on_unload` can safely lock `loaded` without ever nesting `adapter -> loaded` (fixes `whisper_onnx:819`).
  - `cancelled` and `active_child` are leaf locks: never acquire `adapter` or `writer` while holding `cancelled` or `active_child`, and drop `active_child` before `thread::sleep`.
- **Offline verification:**
  ```bash
  cargo test -p voicy_adapter_sdk --offline
  cargo test -p voicy_edge_tts_adapter --offline
  cargo test -p voicy_phonon_tts_adapter --offline
  cargo test -p voicy_whisper_onnx_adapter --offline
  ```

---

### Phase 4: Simplify `PlaybackService`, `AdapterManager`, and `PipelineRouter`
**Goal:** Eliminate internal state/stream/sink loop duplication in `voicyCore`, prune unused `AdapterManager` APIs, and standardize logging.

- **Files to touch:**
  - `voicyCore/src/tts/playback.rs`
  - `voicyCore/src/adapters/manager.rs`
  - `voicyCore/src/adapters/pipeline.rs`
  - `voicyCore/src/adapters/adapter_config.rs`
- **Exact shared internal helpers:**
  ```rust
  // playback.rs
  fn sync_sink_pause_and_cancelled(
      sink: &Sink, id: u64, is_paused: &AtomicBool, cancel_before: &AtomicU64, stopped: &AtomicU64
  ) -> bool; // returns true if cancelled/stopped (calls sink.stop())
  fn drain_sink_until_empty(
      sink: &Sink, id: u64, is_paused: &AtomicBool, cancel_before: &AtomicU64, stopped: &AtomicU64
  );

  // manager.rs
  fn spawn_oneshot_locked(&self, name: &str) -> io::Result<u64>; // returns instance_id
  fn with_live_handle_mut<R>(
      &self, id: &str, check_alive: bool, f: impl FnOnce(&mut AdapterHandle) -> io::Result<R>
  ) -> io::Result<R>;

  // pipeline.rs
  fn collect_text_stream(
      manager: &AdapterManager,
      id: &str,
      req_id: u64,
      rx: &Receiver<ResponseEvent>,
      timeout: Duration,
      cancel_poll: Option<&dyn Fn() -> bool>,
  ) -> Result<String, String>;
  fn run_text_stage_adapter(
      &self, stage: AdapterStage, input_raw: &str, builtin: String, skip_stages: &[AdapterStage]
  ) -> Option<String>;
  ```
- **Concrete steps:**
  1. **`playback.rs`**: Extract `sync_sink_pause_and_cancelled` and `drain_sink_until_empty` across the 3 loops (`254–273`, `319–364`, `367–385`). Move `pause_media()` + `play_tts_start_sound()` inside `PlaybackJob::Stream` to execute lazily on the first non-empty `AudioChunk::Samples` (fixing bug #3 in `docs/adapter_integration_review.md`). Remove unused `cancel_job` & `cancelled_before_id`.
  2. **`manager.rs`**:
     - Deduplicate `spawn_by_name` (`1166`) and `ensure_running` (`1202`) (make one call the other or drop `ensure_running`).
     - Extract `spawn_oneshot_locked` and remove the unused `halt_after: HaltAfter` parameter from `request_oneshot_stream` (`1330`), deleting dead `HaltAfter::AfterStream`, `request_oneshot`, `request_oneshot_with_halt_after`, `send_to_stage`, `send_request_to_id`, `send_request_to_stage`, `reload_adapter`, `suspend`, `resume`.
     - Note: keep `println!` in `manager.rs`/`adapter_config.rs`/`pipeline.rs` until the user explicitly requests switching back to `crate::log_*!`.
  3. **`pipeline.rs`**:
     - Merge `collect_text_stream` (`248–303`) and the transcribe loop (`482–561`) into one `collect_text_stream` taking `cancel_poll`.
     - Remove unreachable `StageRoute::Explicit` arm in `stage_primary` (`438`).
     - Extract `run_text_stage_adapter` shared by `postprocess_text` and `preprocess_text_for_adapter`.
- **Behavior-preservation invariants:**
  - `PipelineRouter::transcribe` still polls `canceled_task_id` every `<= 25ms` via `cancel_poll`.
  - `PlaybackJob::Stream` still calls `CompletionNotifier::notify()` on every early return/error/cancel path so `run_tts_stream` never deadlocks on `done_rx.recv()`.
  - `run_tts_stream` still skips empty chunks (`samples.is_empty()`) before pausing media or pushing to rodio.
- **Lock-ordering safety:**
  - `AdapterManager` must NEVER hold `adapters` mutex while calling `send_via_writer` / `write_planned`, `halt_checked` sleeps, `spawn_adapter_with_failures_locked`'s `accept_and_handshake`, or `rx.recv_timeout`.
  - Lock hierarchy remains strictly `spawn_lock -> adapters -> pending` and `adapters -> output_tail`.
- **Offline verification:**
  ```bash
  cargo test -p voicy --offline
  cargo check --workspace --offline
  ```

---

## Keep As-Is / Do Not Over-Abstract

- **`voicyProtocol` wire codecs (`CoreMsg`, `AdapterMsg`, `write_frame`, `read_frame`)**: Clean, zero-dependency, well-tested (`lib.rs:800–1133`). Do not merge `CoreMsg` and `AdapterMsg` or put thread/worker loops directly inside `voicyProtocol` (keep the worker SDK in `voicyAdapters/voicy_adapter_sdk`).
- **Adapter-specific domain engines**:
  - `edge_tts` subprocess pipeline (`run_edge_attempt`, `run_ffmpeg_stream`, `TempFileGuard`, `spawn_stderr_drain`).
  - `phonon_tts` `ptts::Synth` streaming (`build_synth`, `split_sentences`, `resolve_voice`).
  - `whisper_onnx` Sherpa ONNX lifecycle (`resolve_model_files`, `build_recognizer`, `LoadKey` change detection).
- **Built-in Whisper discovery (`voicyCore/src/stt/engine/whisper.rs:86–114`) vs `voicy_whisper_onnx_adapter` (`220–248`)**: Look identical, but `voicyCore`'s built-in `whisper.rs` & `phonon.rs` are scheduled for Phase 7 removal.
- **`voicyCore/src/host/output.rs` vs `voicy_dispatch_adapter`**: Different responsibilities; keep separate.
- **`AdapterManager::plan_send_locked` (`manager.rs:1461–1545`)**: Explicit `match (&msg, state)` transition table is concise and easy to verify for deadlock safety.

---

## Cleanup / Dead-Code List

### Untracked Workspace Bloat (Decide: Delete vs Port to `voicy_adapter_sdk`)
- `voicyAdapters/voicy_audio_pre_adapter/` (**483 lines**) — duplicates `voicyCore/src/stt/preprocess.rs` + template socket loop + local `decode_pcm`/`encode_pcm`.
- `voicyAdapters/voicy_audio_post_adapter/` (**338 lines**) — template socket loop + local `decode_pcm`/`encode_f32_pcm`.
- `voicyAdapters/voicy_text_pre_adapter/` (**268 lines**) — duplicates `voicyCore/src/tts/preprocess.rs::strip_markdown` + template socket loop.
- `voicyAdapters/voicy_text_post_adapter/` (**257 lines**) — duplicates `voicyCore/src/stt/postprocess.rs` (`strip_prefix` + rule engine) + template socket loop.
- `voicyAdapters/voicy_dispatch_adapter/` (**327 lines**) — template socket loop + stdout/JSONL file logger.

### Specific Unused Symbols & Redundant Items
1. `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`: `ActiveRequestGuard` (`467–481`) and `active_req_id` (`461, 921, 984, 993`).
2. `voicyCore/src/adapters/manager.rs`: `send_to_stage`, `send_request_to_id`, `send_request_to_stage`, `suspend`, `resume`, `reload_adapter`, `request_oneshot`, `request_oneshot_with_halt_after`, `HaltAfter::AfterStream`, `ensure_running`.
3. `voicyCore/src/adapters/pipeline.rs`: Dead `StageRoute::Explicit` match arm in `stage_primary` (`438`).
4. `voicyCore/src/tts/playback.rs`: `PlaybackService::cancel_job` (`532–540`), `PlaybackService::cancelled_before_id` (`553–555`).
5. `voicyCore/src/tts/mod.rs` & `engine/phonon.rs`: `tts::create_engine`, `TtsManager::new`.
6. `voicyCore/src/paths.rs`: `get_target_file_path`.
7. `voicyCore/src/stt/postprocess.rs`: `pub const RULES_CONFIG_FILENAME`.
8. `voicyCore/src/comms/ipc.rs`: `cleanup_socket`.
9. `voicyCore/src/host/output.rs`: `format_btw_instruction`, `deliver_text`, `deliver_text_with_mode`.
10. `voicyCore/src/host/target.rs`: `TargetState::clear_slot`, `TargetState::clear_primary`.
11. `voicyCore/src/host/tmux.rs`: `is_tmux_running`, `is_pane_alive`.
12. `voicyCore/src/daemon/worker.rs`: stale `#[allow(dead_code)]` on `model_profile`.
13. `voicyCore/src/daemon/mod.rs`: `#[allow(dead_code)]` on `DaemonContext::adapter_manager`.
