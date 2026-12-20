# Changelog

All notable changes to the Voicy project since commit `159b1a88` (2026-11-23) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added
- **Shared Adapter Protocol (`voicyProtocol`)**:
  - Added a workspace `voicy_protocol` crate defining `Adapter`, `AdapterStage`, `AdapterState`, `CoreMsg`, and `AdapterMsg`, plus newline-delimited JSON `send_msg`/`recv_msg` framing.
  - Added `is_primary` to `Adapter`, made `AdapterStage` hashable for stage registries, and added a `DEAD` adapter state.
- **Adapter Lifecycle Manager (`voicyCore/src/adapters/manager.rs`)**:
  - Spawns adapter subprocesses, performs the `Hello`/`Init` handshake, and registers adapters by stage with primary adapters ordered first.
  - Routes `CoreMsg::Request`/`Ping` to adapters with correlated responses, request timeouts, queuing while `BUSY`, and automatic `Resume` from `SUSPEND`.
  - Validates adapter-reported state transitions and drains queued messages when an adapter returns to `IDLE`.
  - Runs an idle watchdog (50 s default) that suspends idle adapters with empty queues.
  - Captures adapter stdout/stderr with prefixed logs and a 20-line crash tail, logs exit status/signal and buffered output on unexpected death, fails pending request waiters, and restarts failed adapters up to a configurable limit (3 default) while retaining consecutive failure counts.
  - Added `suspend`, `resume`, `halt`, `halt_all`, `reload_adapter`, `send_to_id`, `send_to_stage`, `send_request_to_id`, and `send_request_to_stage` APIs.
- **Adapter Control CLI & Daemon IPC**:
  - Added `voicy adapter <name> reload`, sending `ADAPTER:<name>:RELOAD` over the control socket; the daemon halts and respawns the named adapter, resetting its failure count and replying `ok` or `error: <err>`.
  - Added `voicy test ping` / `voicy test close` and a separate adapter IPC socket (`$XDG_RUNTIME_DIR/voicyAdapter.sock`) with `Sockets::Adapter`/`get_adapter_path()`.

### Changed
- **Workspace Layout**:
  - Relocated the core crate to `voicyCore/`, added `voicyProtocol/` to the workspace, and converted adapter crates into standalone binaries under `voicyAdapters/`.
  - Migrated the template adapter (`voicyAdapters/template`) to the shared protocol, including explicit `BUSY`/`IDLE` transitions around requests and `SUSPEND`/`Resume` resource handling.
  - Moved adapter socket handling out of the daemon's blocking accept loops into `AdapterManager`; `TEST:PING` now routes to the Test-stage adapter through the manager, and shutdown halts all adapters and removes the adapter socket.

### Removed
- Removed the inline protocol unit tests from `voicyProtocol/src/lib.rs`.

---

## [1.0.0] - 2026-12-14

### Added
- **Model Context Protocol Server (`voicy mcp`)**:
  - Added stdio JSON-RPC MCP server in `src/mcp/` exposing `speak`, `stop_tts`, `queue_free`, `list_voices`, `get_status`, `list_targets`, `set_target`, and `list_tmux_panes`.
  - Added case-insensitive voice validation against daemon `LIST_VOICES` with canonical normalization and structured `isError` responses.
- **Live Daemon Log Streaming (`voicy log`)**:
  - Replaced file/stderr logging with zero-buffer live subscriber streaming over daemon `LOG_STREAM` IPC (`src/utils/logger.rs`, `src/daemon.rs`).
  - Added `voicy log [FILE]` with `--head <N>`, `--tail <N>` (rolling terminal redraw), and `-l/--level <error|warn|info|debug>` filtering.
- **Ambient Noise Floor Auto-Calibration (`voicy calibrate`)**:
  - Added `calibrate_ambient_threshold()` in `src/stt/audio.rs` (16 kHz resample, 80 Hz high-pass, 0.97 pre-emphasis, P90 30 ms RMS $\times 2.2$ clamped to `0.008..=0.08`) and live `CALIBRATE[:ms]` daemon IPC command persisting `audio.silence_threshold`.
- **WebSocket Pane Names (`src/comms/remote/ws_server.rs`)**:
  - Exposed resolved tmux pane names (`target_name` in `STATUS_UPDATE`, `pane_names` map in `TARGETS_UPDATE`, and `title` in `list_tmux_panes`).

### Changed
- **CLI Help & Flags (`src/main.rs`)**:
  - Fixed `voicy start --dictate` / `-b, --btw` flags, added `about`/`long_about`/`after_help` examples 
  - `set_slot` no longer clears slots; `voicy target clear <primary|slot_number>` handles clearing targets.
  - Renamed `TtsEngine::clear_and_stop` to `queue_free`.
- **Module Banners**:

### Fixed
- **Silence Trimming & Streaming VAD (`src/stt/preprocess.rs`, `src/stt/audio.rs`)**:
  - Reordered `process_audio()` to run high-pass $\to$ peak normalize $\to$ pre-emphasis $\to$ `trim_silence` so saved dataset audio is properly trimmed.
  - Updated `start_streaming()` to compute 30 ms RMS on an 80 Hz high-pass + 0.97 pre-emphasis filtered copy with carried filter state while preserving raw audio chunks.

### Refactored
- **RAIN & IPC Socket Communication**:
  - Consolidated socket paths under `ipc::Sockets`, stripped duplicate `RainBroadcaster` thread/socket logic from `rain.rs`, and routed `TARGET:RAIN` payloads through `ipc::send_command`.

---

## [1.0.0 (insecure, unoptimized, untested)] - 2026-11-29

### Added
- **Audio Preprocessing Workbench (`trash/`)**:
  - Interactive Python workbench with Gradio UI (`trash/app.py`), waveform comparisons, real-time gain staging, and playback volume enforcement.
  - Automated noise signature analyzer (`trash/noise_analyzer.py`) computing noise floor RMS, speech SNR, spectral rumble ratio below 80 Hz, and advisory parameters.
  - Speech pause distribution analyzer (`trash/analyze_pauses.py`) analyzing 3,000+ real voice dataset pauses to establish optimal pause thresholds.
- **Dynamic Silence Trimming & Pause Compression (`src/stt/preprocess.rs`)**:
  - Configurable RMS silence trimming with `SilenceTrimConfig` (threshold, frame size, padding).
  - Internal pause compression reducing dead air between words/clauses down to `max_pause_ms` (default 340ms) without clipping sentence boundaries.
- **Configurable Audio Settings (`src/config.rs`)**:
  - Added `frame_ms`, `pad_ms`, `compress_internal`, and `max_pause_ms` to `AudioSettings` with defaults matching real-world speech benchmarks.
  - Linked audio settings dynamically into `daemon.rs` STT worker pipeline.
- **Centralized Prompt Architecture (`src/utils/prompts.rs`)**:
  - Unified agent prompt wrappers, `/btw` instructions, command macro prompts, and `VOICY_SUFFIX` into a dedicated module.
  - Helper functions: `format_btw_instruction()`, `format_repeat_prompt()`, and `format_log_command_prompt()`.
- **First-Chunk Only Macro Triggering**:
  - Added `is_first` chunk tracking in `daemon.rs` and `output.rs`.
  - Prefix macros (e.g., `log`, `status`, `repeat`) evaluate only on the initial audio chunk of an utterance, allowing subsequent streaming chunks to pass as raw text without false triggers mid-sentence.
- **Rule Engine `mtime` In-Memory Caching (`src/stt/postprocess.rs`)**:
  - High-performance file timestamp (`mtime`) caching for `~/.config/voicy/rules.toml`.
  - Replaced repetitive disk reads with metadata checks, serving rules from memory and hot-reloading upon file modification.
- **Licensing & Header Standardization**:
  - Added GNU General Public License Version 3 (`LICENSE`, GPL-3.0-only) to repository.
  - Added file header banners with version and license across modules.
- **Production `.gitignore`**:
  - Ignore patterns for model weights (`*.onnx`, `*.gguf`), agent directories (`.gemini/`, `.agents/`, `scratch/`, `trash/`), and audio temporary caches.

### Refactored
- **Modularized Utilities (`src/utils/`)**:
  - Consolidated `prompts.rs`, `sound.rs`, and `usage.rs` into `src/utils/` module with clean root re-exports.
- **Clean Naming & Module Structure**:
  - Renamed `src/stt/audio_preprocessor.rs` $\to$ `src/stt/preprocess.rs`.
  - Renamed `src/stt/post_processor.rs` $\to$ `src/stt/postprocess.rs`.
  - Standardized module declarations across subdirectories with dedicated `mod.rs` files.

### Changed
- **Punctuation Normalization**:
  - Trailing punctuation trimming (`.`, `?`, `!`, `,`) before single-word command checks, preventing transcription punctuation artifacts from failing exact rule matches.
- **Rule Struct Consolidation**:
  - Merged identical `ExactRule` and `PrefixRule` definitions into a unified `Rule` struct.

---

## [0.2.0] - 2026-11-25

### Added
- **Modular Engine Architecture**:
  - Extracted speech-to-text engines behind the `SttEngine` trait (`src/stt/engine/whisper.rs`).
  - Extracted text-to-speech engines behind the `TtsEngine` trait (`src/tts/engine/phonon.rs`).
  - Dynamic factory constructors (`create_engine`) allowing multi-backend provider support.
- **Daemon Loop Modularization**:
  - Extracted daemon worker threads, audio forwarding, catalog formatting, and task handling from `main.rs` into `src/daemon.rs`.
- **Media Player Auto-Pause & Resume**:
  - Integrated `playerctl` media tracking in `src/client/local/sink.rs`, pausing external media during speech synthesis or dictation and cleanly resuming playback upon finish.
- **Hardware & Model Memory Profiling**:
  - Detailed `/proc/self/status` RSS reporting and in-memory mapped GGUF/ONNX weights tracking (`src/usage.rs`).
- **Target Slots 1–10**:
  - Multi-target routing persistence across reboots via `$XDG_RUNTIME_DIR`.

---

## [0.1.0] - 2026-11-23 (`159b1a88`)

### Added
- Automatic audio dataset collection with embedded RIFF INFO `INAM` metadata.
- Text-to-speech pause and resume during active speech-to-text recording.
- Live STT model hot-reloading via IPC (`voicy model <name>`).
- Independent runtime toggles for audio recording and text transcription logging.
