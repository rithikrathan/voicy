# Voicy Adapter Architecture, Binary Protocol & Migration Roadmap

## 0. Current Review Status (OpenCode Refactor)

Reviewed OpenCode's refactor across `adapter_config.rs`, `interface.rs`, `manager.rs`, `daemon/commands.rs`, and `daemon/mod.rs` (`cargo check --offline -p voicy` passes, lock order `spawn_lock -> adapters -> (output_tail | pending)` with leaf `writer` lock is deadlock-free, review tags and `println!` preserved).

Sent `FIX_ROUND_REFACTOR` to OpenCode (`%2`) and verified all 5 fixes directly against the files (`cargo check --offline -p voicy` passes in 0.80s):
1. `manager.rs` (`write_planned`): passes `instance_id: u64` and guards `resume_sent = false` with `handle.instance_id == instance_id`.
2. `manager.rs` (`handle_state_changed`): drains consecutive queued `CoreMsg::Ping` frames plus at most one non-`Ping` (`Request`) on `IDLE`.
3. `manager.rs` (`ping_id`, `fail_waiters`): rejects `ping_id` immediately with `BrokenPipe` when `permanently_failed || !is_alive()`; clears `self.queue` in `fail_waiters`.
4. `manager.rs` (`handle_adapter_dead`): kills and waits `child_still_running` on EOF for `SpawnMode::OneShot` too.
5. `daemon/commands.rs` (`handle_test_command`): uses `strip_prefix("TEST:").unwrap_or(line).trim()`.

Phase 0 is complete (uncommitted; ready to commit when approved).

---

## 1. Pipeline Stage Implementation Plan

Grounded in [pipeline.md](file:///mnt/sda4/projects/voicy/docs/pipeline.md). Key constraints: **no chaining** (at most 1 adapter per stage), stages can be disabled/skipped, and `Capture`, `Ingest`, and `Playback` remain daemon-only.

### Stage Matrix

| Direction | Stage | Owner | Mode | Default Built-In Behavior (`voicyCore`) | Adapter Role |
|---|---|---|---|---|---|
| Listen 1 | `Capture` | Daemon | None | `cpal` mic / `voicyRemote` WS raw PCM capture & storage | None |
| Listen 2 | `AudioPreprocess` | Hybrid | `extend` / `override` | `stt::preprocess::process_audio` | `extend` transforms default output; `override` replaces it |
| Listen 3 | `STT` | Adapter | Adapter-only (Primary) | Removed after cutover | Model/endpoint interface; launched at daemon start |
| Listen 4 | `TextPostprocess` | Hybrid | `extend` / `override` | `stt::postprocess::post_process` (`rules.toml`) | `extend` transforms default output; `override` replaces it |
| Listen 5 | `Dispatch` | Hybrid | `extend`-only | `tmux`, dictate, focused window, `voicyRemote`, future web API, GUI overlay preview/confirm | Adds extra destinations/behaviors on top of default |
| Speak 1 | `Ingest` | Daemon | None | IPC, MCP, WS, socket, future web API/dashboard, TUI dashboard, external app API bindings | None |
| Speak 2 | `TextPreprocess` | Hybrid | `extend` / `override` | `strip_markdown` + sentence/text cleanup | `extend` transforms default output; `override` replaces it |
| Speak 3 | `TTS` | Adapter | Adapter-only (Primary) | Removed after cutover | Model/endpoint interface; launched at daemon start; supports streaming |
| Speak 4 | `AudioPostprocess` | Adapter | Adapter-only (disabled by default) | None (`TTS` streams straight to `Playback`) | Optional realtime PCM post-processing |
| Speak 5 | `Playback` | Daemon | None | `rodio` speaker output + `playerctl` pause/resume + lookahead queue | None |

### `voicyProtocol` Stage Enum Updates
- Add `Dispatch` to `AdapterStage` alongside existing `Test`, `AudioPreprocess`, `STT`, `TextPostprocess`, `TextPreprocess`, `TTS`, `AudioPostprocess`.
- Do **not** add `Capture`, `Ingest`, or `Playback` to `AdapterStage` (daemon-only).
- Keep `Test` for side-by-side adapter smoke testing until all real stages cut over.
- Add `AdapterMode` (`Extend`, `Override`) as an optional field in `AdapterEntry` (valid only on `AudioPreprocess`, `TextPostprocess`, `Dispatch` [`Extend` only], `TextPreprocess`; rejected on `STT`, `TTS`, `AudioPostprocess`).

---

## 2. Routing Requests, Data & Invokers

### Invokers
All invokers feed the same daemon pipeline surface (never talking directly to adapters):
- Existing: CLI (`voicy`), local Unix socket IPC, MCP (`voicy mcp`), WebSocket (`voicyRemote`).
- Planned: Web API / web dashboard, TUI dashboard, external app API bindings, GUI overlay bubble (preview/confirm hook between `TextPostprocess` and `Dispatch`).

### Resolution Precedence (Per Stage Request)
1. **Explicit target**: caller passes `adapter_id` (plus optional `spawn_mode = Auxiliary | OneShot`, `model`, `voice`, `options`). Routes directly to that adapter, bypassing the stage primary.
2. **Stage policy / skip check**: if stage is disabled or listed in the active adapter's `skip_stages`, pass data straight through (or return error for `STT`/`TTS` if disabled).
3. **Active Primary**: route to the stage's enabled primary adapter (`is_primary = true`).
4. **Built-in Fallback**: for `extend`/`override` stages without an enabled adapter, run the built-in `voicyCore` implementation. For adapter-only `STT`/`TTS` during migration, fall back to built-in `whisper.rs`/`phonon.rs` only while side-by-side flag is active.

### `PipelineRouter` Module (`voicyCore/src/adapters/pipeline.rs`)
- Decouples `daemon/worker.rs` and `daemon/handlers.rs` from `AdapterManager` internals.
- **Listen path (`run_listen_pipeline`)**:
  - `Capture` produces raw PCM (`f32` samples + `sample_rate`).
  - `AudioPreprocess`: run `preprocess::process_audio` -> if `extend`, send to adapter; if `override`, send raw PCM straight to adapter; if disabled/none, use default output.
  - `STT`: send PCM frame to selected `STT` adapter (primary or explicit `adapter_id`), receive transcript text + optional metadata (`language`, `model`, `confidence`).
  - `TextPostprocess`: run `postprocess::post_process` -> if `extend`, send to adapter; if `override`, send raw transcript straight to adapter.
  - Optional preview gate: emit event to GUI overlay bubble if enabled and wait for confirm/edit/cancel.
  - `Dispatch`: run `output::deliver_text_with_mode` (default targets) and, if a `Dispatch` adapter is active (`extend`), forward final text + target metadata.
- **Speak path (`run_speak_pipeline`)**:
  - `Ingest` assigns a `request_id` and normalizes `SpeakJob` (`text`, `voice`, `volume`, `adapter_id`, `spawn_mode`, `model`, `options`, `source`, interrupt/queue policy).
  - `TextPreprocess`: run `strip_markdown` + cleanup -> if `extend`, send to adapter; if `override`, send raw text straight to adapter.
  - `TTS`: stream request to selected `TTS` adapter; as PCM chunks arrive on the `request_id` stream, forward immediately to `AudioPostprocess` (if enabled) or straight to `Playback` (default) so speech begins before full synthesis finishes.
  - `AudioPostprocess` (when enabled): streams PCM chunks in and out with matching `request_id` to preserve realtime playback.
  - `Playback`: owns `rodio` sink, lookahead buffer, and `playerctl` pause/resume.

### Cancellation & One-Shot Lifetime
- Every pipeline invocation carries a unique `request_id: u64`.
- `voicy cancel`, `voicy tts --stop`, `TTS_CLEAR_AND_STOP`, or GUI reject sends `Cancel { req_id }` to the active adapter(s) and bumps the playback cancellation watermark.
- **One-shot completion mode**: add `halt_after` policy (`AfterStream` vs `AfterPlayback`):
  - For synthesis-only testing (e.g., `voicy_edge_tts_adapter` one-shot test): wait until adapter sends `EndOfStream` **and** `Playback` finishes draining the chunks for that `request_id`, then issue `Halt` and reap the child. This avoids cutting off audio or tearing down mid-playback while guaranteeing zero resident RAM afterwards.

---

## 3. Binary Protocol Design (`voicyProtocol`)

Replace newline-delimited JSON with a compact binary framing protocol over the existing Unix Domain Socket. Zero external schema compiler required (no `protoc`).

### Frame Format (Little-Endian, Fixed 18-Byte Header)
- `magic`: `[u8; 2]` = `b"VP"`
- `version`: `u8` = `1`
- `flags`: `u8`
  - bit 0 (`0x01`): `STREAM_END` (final chunk for `req_id`)
  - bit 1 (`0x02`): `STREAM_CHUNK` (intermediate streaming chunk for `req_id`)
  - bit 2 (`0x04`): `HAS_META` (payload starts with `u32` metadata byte length + UTF-8 JSON metadata, followed by raw body bytes)
- `msg_type`: `u16`
- `req_id`: `u64` (`0` for non-request lifecycle messages)
- `payload_len`: `u32` (capped at `16 MiB` to prevent OOM on corrupt frames)
- `payload`: `[u8; payload_len]`

### Message Types
- **Core -> Adapter (`0x0100..`)**:
  - `0x0101` `Init` (JSON config bytes: `settings`, `models`, `active_model`, `mode`, `stage`)
  - `0x0102` `Ping` (empty)
  - `0x0103` `Suspend` (empty)
  - `0x0104` `Resume` (empty)
  - `0x0105` `Halt` (empty)
  - `0x0106` `Cancel` (`req_id` in header)
  - `0x0107` `RequestText` (optional metadata + UTF-8 text body)
  - `0x0108` `RequestAudio` (optional metadata + binary audio header + raw PCM bytes)
  - `0x0109` `RequestJson` (generic fallback for `Test` / custom payloads)
- **Adapter -> Core (`0x0200..`)**:
  - `0x0201` `Hello` (`stage: u8`, `proto_version: u8`, `id_len: u16`, UTF-8 `id`)
  - `0x0202` `StateChanged` (`state: u8`)
  - `0x0203` `Pong` (UTF-8 `name`)
  - `0x0204` `ResponseText` (optional metadata + UTF-8 text body)
  - `0x0205` `ResponseAudio` (optional metadata + binary audio header + raw PCM bytes; supports `STREAM_CHUNK` + `STREAM_END`)
  - `0x0206` `ResponseJson` (generic fallback for `Test` / custom payloads)
  - `0x0207` `Error` (`code: u16`, UTF-8 `message`)

### Binary Audio Header (Inside `RequestAudio` / `ResponseAudio` Body)
- `sample_rate: u32`
- `channels: u16`
- `sample_format: u8` (`1 = F32LE`, `2 = I16LE`)
- `reserved: u8` (`0`)
- `samples: [u8]` (raw interleaved PCM bytes; zero float-to-JSON conversion)

### Why This Design
- Eliminates JSON float array overhead (~5-10x smaller & dramatically faster for 16kHz/24kHz PCM).
- Native streaming via `req_id` + `STREAM_CHUNK` / `STREAM_END` flags for realtime TTS and `AudioPostprocess`.
- Keeps `Init` and per-request optional metadata flexible as small JSON blobs so adding adapter-specific options never forces wire-format breaks.
- `AdapterManager` replaces `pending: HashMap<u64, Sender<Result<Value, String>>>` with streaming-capable `ResponseEvent` (`Chunk(Frame)`, `Done(Frame)`, `Err(String)`) using bounded `sync_channel` for backpressure.

### Migration Approach
Do a single clean protocol bump inside Phase 2 across `voicyProtocol`, `voicyCore/src/adapters/manager.rs`, and `voicyAdapters/template` so we do not maintain dual JSON + binary codecs. Verify `alpha`/`beta` template ping/suspend/resume/halt before building the real adapters.

---

## 4. Adapter-Specific & Model Configuration (`adapters.toml`)

Keep `voicyCore/src/config.rs` focused on daemon/audio/dataset/WS/output/GUI settings. Move all adapter lifecycle, routing, model registry, and runtime config into `adapters.toml`, passing `settings` + `models` + `active_model` opaquely to each adapter via `Init` (so `voicyCore` never hardcodes Whisper, Phonon, or Edge fields).

### Proposed `AdapterEntry` Schema
```toml
[[adapters]]
name = "whisper-fast"
bin_path = "/path/to/voicy_whisper_onnx_adapter"
stage = "STT"                 # Test | AudioPreprocess | STT | TextPostprocess | Dispatch | TextPreprocess | TTS | AudioPostprocess
# mode = "extend"             # extend | override (omitted for STT, TTS, AudioPostprocess)
is_primary = true
enabled = true
skip_stages = []              # e.g. ["AudioPostprocess"]
idle_timeout_secs = 50
max_failures = 3
request_timeout_secs = 60
args = []                     # optional extra CLI args
env = {}                      # optional extra env vars (e.g. API key env references)

[adapters.settings]
provider = "cpu"
num_threads = 4
default_model = "small-int8"
# Adapter-specific keys live here:
#   whisper_onnx: provider, num_threads, tail_paddings, debug, default_language
#   phonon_tts:   default_voice, temperature, seed, cfg_coef, max_tokens_per_chunk
#   edge_tts:     edge_bin, voice, rate, max_retries, append_flush, ffmpeg_bin

[adapters.models.small-int8]
path = "/path/to/sherpa-onnx-whisper-small.en"
encoder = "small.en-encoder.int8.onnx"
decoder = "small.en-decoder.int8.onnx"
tokens = "small.en-tokens.txt"
language = "en"
num_threads = 4

[adapters.models.medium-en]
path = "/path/to/sherpa-onnx-whisper-medium.en"
language = "en"
num_threads = 6
```

### Key Config Capabilities
- **Per-adapter model registry**: one adapter binary can hold multiple named models (`[adapters.models.<alias>]`) — local file paths **or** remote API model IDs/endpoints.
- **Per-request overrides**: callers can pass `model`, `voice`, `language`, or adapter options in request metadata without restarting the adapter.
- **Two ways to run multiple models**:
  1. Single adapter process with multiple entries in `[adapters.models.*]` (switch model on request / reload).
  2. Two `[[adapters]]` entries with different `name`s pointing to the same `bin_path` (already supported today, isolated memory/lifecycle).
- **Config validation**:
  - `voicyCore` validates universal fields (`name`, `bin_path`, `stage`, `mode` compatibility, single primary per stage, timeout > 0).
  - Each adapter crate deserializes and validates its own typed `Settings` + `ModelConfig` structs on `Init`, returning `Error` + failing startup cleanly on missing files/invalid keys.
- **Hot config reload**: add `ADAPTER:RELOAD_CONFIG` / `voicy adapter reload <name>` to re-read `adapters.toml` from disk instead of reusing stale cached `handle.spec`.

---

## 5. Recreating the 3 Adapters (Side-by-Side First)

Naming convention: `voicy_<name < 15 chars>_adapter`.
- `voicyAdapters/voicy_whisper_onnx_adapter` (`whisper_onnx` = 12 chars)
- `voicyAdapters/voicy_phonon_tts_adapter` (`phonon_tts` = 10 chars)
- `voicyAdapters/voicy_edge_tts_adapter` (`edge_tts` = 8 chars)

All 3 initially register with `stage = "Test"` and `is_primary = false` (side-by-side testing while built-in `whisper.rs` and `phonon.rs` keep working untouched).

### A. `voicy_whisper_onnx_adapter`
- Source to port: [whisper.rs](file:///mnt/sda4/projects/voicy/voicyCore/src/stt/engine/whisper.rs).
- Config: `settings` (`provider`, `num_threads`, `tail_paddings`, `debug`, `default_model`) + `models.<alias>` (`path`, optional `encoder`/`decoder`/`tokens`, `language`, `num_threads`).
- Reuse `int8`-preferring file auto-discovery for `encoder`/`decoder`/`tokens`.
- Protocol: `Init` loads `default_model` (or lazy-loads on first request) -> transitions `IDLE`; `RequestAudio` (16kHz PCM) -> `BUSY` -> `ResponseText` (+ metadata `{language, model}`) -> `IDLE`.
- `Suspend`: drops `WhisperRecognizer` to free RAM/VRAM; `Resume` reloads active model.
- `Cancel`: checks cancellation flag before/after inference (note: `sherpa_rs` transcribe call itself is synchronous).

### B. `voicy_phonon_tts_adapter`
- Source to port: [phonon.rs](file:///mnt/sda4/projects/voicy/voicyCore/src/tts/engine/phonon.rs) (synthesis **only**).
- **Split cleanly out of `phonon.rs`**:
  - Stays in `voicyCore`: `strip_markdown` (`TextPreprocess`), `rodio` speaker sink (`Playback`), `playerctl` pause/resume (`Playback`).
  - Moves to adapter: `ptts::checkpoint::read_config`, `Synth::builder`, `.safetensors` voice registration, speech synthesis.
- Config: `settings` (`default_model`, `default_voice`, `temperature`, `seed`, `cfg_coef`, `max_tokens_per_chunk`) + `models.<alias>` (`model_dir`, `config_file`, `model_file`, `tokenizer_file`, `default_voice_file`, `voices_dir`).
- Protocol: `RequestText` (+ metadata `{voice, model, ...}`) -> streams `ResponseAudio` (`F32LE` PCM chunks with `STREAM_CHUNK` flag) as sentences/chunks finish -> final `STREAM_END` frame -> `IDLE`.
- `Cancel`: stops generating remaining chunks for `req_id` immediately and sends `STREAM_END` or `Error(cancelled)`.
- `Suspend`: drops `Synth` weights; `Resume` reloads.

### C. `voicy_edge_tts_adapter` (One-Shot Test Target)
- Reference implementation: [main.rs](file:///mnt/sda4/projects/mcp/edge-tts-mcp/src/main.rs).
- **Split cleanly**:
  - Stays in `voicyCore`: `strip_markdown` (`TextPreprocess`), `playerctl` pause/resume, audio playback (`Playback`).
  - Moves to adapter: calling `~/.local/bin/edge-tts` with retry/backoff, optional `append_flush`, temp file cleanup, and decoding MP3 -> raw PCM via `ffmpeg` stdout pipe (`-f f32le -ac 1 -ar 24000 pipe:1`) so `voicyCore` stays pure PCM and `AudioPostprocess` works uniformly.
- Config: `settings` (`edge_bin`, `ffmpeg_bin`, `voice`, `rate`, `max_retries`, `retry_backoff_ms`, `append_flush`, `output_sample_rate`).
- Protocol: `RequestText` -> executes `edge-tts` (retries on transient network error) -> streams decoded PCM chunks via `ResponseAudio` (`STREAM_CHUNK` ... `STREAM_END`) -> cleans up temp files -> `IDLE`.
- **One-shot verification plan**:
  - Register in `adapters.toml` with `is_primary = false`, invoke via `voicy test edge-tts --oneshot "<text>"` (or `ADAPTER:edge_tts:ONESHOT` / `SPEAK` with explicit `adapter_id = "edge_tts"` and `spawn_mode = OneShot`).
  - Confirm full flow: spawn -> `Hello` -> `Init` -> `IDLE` -> `RequestText` -> `BUSY` -> PCM streamed into daemon `Playback` -> `STREAM_END` -> audio finishes speaking completely -> `Halt` -> process reaped (`ps` confirms zero leftover `voicy_edge_tts_adapter` or `edge-tts`/`ffmpeg` children).
  - Verify `Cancel` mid-synthesis terminates the child `edge-tts`/`ffmpeg` subprocess and cleans temp files.

---

## 6. Full Timeline (Phases 0–7)

- **Phase 0 — Close Out Refactor Fixes** (*complete, uncommitted*)
  - Finish `FIX_ROUND_REFACTOR` on `%2`, run `cargo check --offline -p voicy`, review diff.
  - Optional commit checkpoint once user approves.
- **Phase 1 — Config Schema & Stage Definitions** (~1 session)
  - Update `voicyProtocol` stage enum (`Dispatch`) and `AdapterMode` (`Extend`, `Override`).
  - Extend `voicyCore/src/adapters/adapter_config.rs` with `mode`, `skip_stages`, `request_timeout_secs`, `args`, `env`, `settings`, `models`, and disk-rereading reload.
  - Validate rules (`mode` only on hybrid stages; unique primary per stage).
- **Phase 2 — Binary Protocol (`voicyProtocol` v1) & Manager Streaming** (~1.5–2 sessions)
  - Implement binary frame codec (encoder/decoder, header, flags, max frame cap, PCM header) + unit tests in `voicyProtocol`.
  - Update `AdapterManager` to use binary frames, `ResponseEvent` streaming with bounded `sync_channel`, `Cancel`, and `halt_after` one-shot completion hook.
  - Update `voicyAdapters/template` to binary protocol and test `alpha`/`beta` (`Ping`, `Suspend`, `Resume`, `Halt`, parallel runs).
- **Phase 3 — `PipelineRouter` & Daemon Stage Hooks** (~1.5–2 sessions)
  - Extract `strip_markdown` into shared `voicyCore/src/tts/preprocess.rs`.
  - Split `rodio` + `playerctl` playback service out of `phonon.rs` so any TTS adapter can feed PCM streams into `Playback`.
  - Build `voicyCore/src/adapters/pipeline.rs` implementing Listen & Speak resolution (`extend`/`override`, skipping, adapter-only, direct `adapter_id`, cancellation).
  - Add generic CLI test/routing flags (`voicy test ... --adapter <name> --oneshot`, `ADAPTER:RELOAD_CONFIG`).
- **Phase 4 — `voicy_edge_tts_adapter` & One-Shot End-to-End Test** (~1 session)
  - Create `voicyAdapters/voicy_edge_tts_adapter` (lightest dependency footprint, fastest proof of binary streaming + `Playback` + `OneShot` teardown).
  - Test `OneShot` mode end-to-end (speak full sentence -> wait playback drain -> `Halt` -> verify zero leftover processes) and mid-stream `Cancel`.
- **Phase 5 — `voicy_phonon_tts_adapter` & Side-by-Side TTS Parity** (~1.5 sessions)
  - Create `voicyAdapters/voicy_phonon_tts_adapter`, port `ptts` synthesis + voice registry + model config.
  - Test side-by-side against built-in `phonon.rs`: latency, lookahead/realtime streaming, voice switching, `Suspend`/`Resume` RAM release, `Cancel`.
- **Phase 6 — `voicy_whisper_onnx_adapter` & Side-by-Side STT Parity** (~1.5 sessions)
  - Create `voicyAdapters/voicy_whisper_onnx_adapter`, port `sherpa-rs` + multi-model config.
  - Test side-by-side against built-in `whisper.rs`: accuracy, latency, switching between 2 Whisper ONNX models, `Suspend`/`Resume` RAM release, crash auto-restart.
- **Phase 7 — Cutover, Cleanup & Future Invoker Surfaces** (~1–2 sessions)
  - Flip defaults to primary adapters (`STT`, `TTS`), remove `sherpa-rs` and `ptts` dependencies from `voicyCore/Cargo.toml` and delete legacy built-in engines once parity is confirmed.
  - Build out invoker/UI surfaces on top of `PipelineRouter`: GUI overlay preview/confirm gate, TUI dashboard, web API/dashboard, and external app bindings.

---

## 7. Multi-Agent Delegation Plan

Suggested split to maximize parallelism without merge conflicts or Cargo lock contention:

- **Coordinator (this agent — Gemini Hydrogen / Helium)**:
  - Owns architecture decisions, task specs, cross-crate contract reviews, final `git diff` checks, and offline `cargo check` gates. Does not edit files when workers own them.
- **Worker 1 — OpenCode (`%2`, primary writer for `voicyCore` & `voicyProtocol`)**:
  - Best for sequential, tightly coupled edits: `FIX_ROUND_REFACTOR`, Phase 1 config schema, Phase 2 binary protocol + `AdapterManager` + `template`, Phase 3 `PipelineRouter`.
  - Compact after every task finish (`ic msg -nf %2 "/compact"`).
- **Worker 2 — Adapter Builder Subagent(s) (isolated crates under `voicyAdapters/*`, run in parallel after Phase 2)**:
  - Once `voicyProtocol` binary framing and `Init` config format are frozen, `voicy_edge_tts_adapter`, `voicy_phonon_tts_adapter`, and `voicy_whisper_onnx_adapter` touch **disjoint directories** — safe to run in parallel (one agent per adapter crate, or separate git worktrees if modifying root `Cargo.toml` is needed; note workspace already has `members = ["voicyAdapters/*"]`, so only new `[workspace.dependencies]` entries touch root `Cargo.toml`!).
  - Do offline checking per crate; avoid concurrent `cargo build` writing to the same `target/` lock (use separate `CARGO_TARGET_DIR` or serialize builds).
- **Worker 3 — Fresh Reviewer Subagent (`adapter_reviewer`, Hydrogen High)**:
  - Restricted strictly to the diff / touched files after each phase: checks lock ordering, wire bounds/EOF handling, error propagation, process reaping, config validation, and preserved review tags.
  - Never allowed to scan the whole repo; spawned fresh or compacted after each review.
- **Optional Worker 4 — Test / Verification Runner**:
  - After Phase 4/5/6 builds finish, runs explicit side-by-side manual/CLI test scripts (one-shot `edge_tts` playback + PID check, `alpha`/`beta` concurrency, `Suspend`/`Resume` RSS check, crash-restart count check) and reports concrete results back to Coordinator.
