# Changelog

All notable changes to the Voicy project since commit `159b1a88` (2026-11-23) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added
- **Documentation Overhaul**:
  - Rewrote the root `README.md` with numbered sections covering overview, requirements, installation, configuration, models and voices, the adapter catalog, usage, the remote client and MCP server, development, and troubleshooting.
  - Rewrote `docs/adapters/README.md` as the adapter guide (architecture, lifecycle, configuration, adding models, writing adapters) and added a `README.md` to every crate under `voicyAdapters/`, each documenting its stage, requirements, settings keys with defaults, model setup, example configuration, runtime behaviour, and build command.
  - Replaced the placeholder body of `install.sh` with the deferred one-command installer notice (`curl -fsSL https://raw.githubusercontent.com/rithikrathan/voicy/master/install.sh | bash`); the full installer implementation is deferred to the first release.
  - Added the agent setup prompt placeholder as `AGENT.md` section 9, also deferred for release.
  - Updated `docs/Installation_note.md` to point at the README installation section with the corrected Whisper adapter RUNPATH.
- **Branch Cleanup (`refactor/cleanup`)**: removed merged and superseded branches (`TTS_rework`, `STT_rework`, `pluginArchitecture`, `feat/client-dataset-contract`, `feat/multi-adapters`, `agent-audit`, `rust-rewrite`) locally and on the remote; retained `development`, `master`, `experimental`, `legacy`, and `v1.0.0_prototype`.
- **Shared Adapter Protocol & Helpers (`voicyProtocol`)**:
  - Workspace `voicy_protocol` crate defining `Adapter`, `AdapterStage`, `AdapterState`, `AdapterMode`, `SampleFormat`, `AudioFrame`, `CoreMsg`, and `AdapterMsg` over binary v1 framing (18-byte little-endian header starting with `VP`, `MAX_PAYLOAD_LEN` 16 MiB).
  - Added `voicyProtocol/src/helpers.rs` (re-exported from `lib.rs`, zero new dependencies): `get_runtime_dir()`, `adapter_socket_path()`, `adapter_id()`, `parse_stage_str()`, `parse_adapter_stage()`, `connect_adapter_socket()`, `decode_pcm_mono_f32()`, `decode_pcm_mono_i16()`, `encode_mono_i16_le_bytes()`, `encode_mono_i16_wav()`, `parse_wav_header()`, `align_i16_chunk()`, `flush_i16_carry()`, `make_multipart_boundary()`, `build_multipart_wav()`, and `read_tagged_frame_le()`.
  - Inline protocol unit tests cover framing, roundtrips, error rejection, stage modes, runtime helpers, PCM/WAV, multipart boundaries, and client socket connections.
- **Adapter Lifecycle Manager & Pipeline (`voicyCore/src/adapters/`)**:
  - `AdapterManager` spawns adapter subprocesses, performs `Hello`/`Init` handshakes, validates `AdapterState` transitions, queues requests while `BUSY`, auto-resumes from `SUSPEND`, enforces idle timeouts (50 s default) and restart limits (3 default), and captures prefixed crash tails.
  - Added `PipelineRouter` (`pipeline.rs`) for cross-stage Listen (STT) and Speak (TTS) orchestration and TOML configuration (`adapter_config.rs`).
- **Adapter Catalog (`voicyAdapters/*`)**:
  - Added 10 new adapters:
    - Cloud/API (multi-stage via `--stage` or `VOICY_ADAPTER_STAGE`): `voicy_openai_compat_adapter` (`STT`, `TTS`, `TextPreprocess`, `TextPostprocess`), `voicy_deepgram_adapter` (`STT`, `TTS`), and `voicy_elevenlabs_adapter` (`STT`, `TTS`).
    - Python-worker local adapters: `voicy_kokoro_tts_adapter`, `voicy_nano_edge_tts_adapter`, `voicy_sanotts_adapter`, `voicy_supertonic_tts_adapter`, and `voicy_vosk_stt_adapter`.
    - Heavy/native local adapters: `voicy_zonos3_tts_adapter` (`server`/`cli` modes) and `voicy_transcribe_cpp_adapter` (optional `--features native` ggml bindings).
  - Existing core adapters: `template`, `voicy_whisper_onnx_adapter`, `voicy_phonon_tts_adapter`, `voicy_edge_tts_adapter`, `voicy_audio_pre_adapter`, `voicy_audio_post_adapter`, `voicy_text_pre_adapter`, `voicy_text_post_adapter`, and `voicy_dispatch_adapter`.
- **Adapter Control CLI, Documentation & Audit**:
  - Added `voicy adapter <name> reload` (`ADAPTER:<name>:RELOAD`), `voicy adapter list`, `voicy test ping`, `voicy test close`, and dedicated `$XDG_RUNTIME_DIR/voicyAdapter.sock`.
  - Added `docs/adapters/` guides, `docs/adapters/adapters.example.toml`, and `docs/bloat_audit.md`.

### Changed
- **Workspace Layout & Standardization**:
  - Relocated core crate to `voicyCore/`, shared framing/helpers to `voicyProtocol/`, standalone adapter binaries to `voicyAdapters/`, and remote client to `voicyRemote/`.
  - Standardized all four Python TTS workers (`kokoro`, `nano_edge`, `sanotts`, `supertonic`) on little-endian `<I` length-prefixed `tag(1B) + len_le(4B) + payload` framing.
  - Refactored all 10 new adapters onto `voicy_protocol::helpers` with reader/writer socket splits, per-request cancellation tokens, and lock-free subprocess `kill()`/`wait()` on `Cancel`, `Suspend`, and `Halt`.
  - Refreshed `README.md`, `AGENT.md`, `install.sh`, and `docs/adapters/*` to match actual configuration schemas and CLI behavior.

### Fixed
- **Adapter Socket Ownership**: Converted `voicy_openai_compat_adapter`, `voicy_deepgram_adapter`, `voicy_sanotts_adapter`, `voicy_zonos3_tts_adapter`, and `voicy_transcribe_cpp_adapter` from `remove_file` + `UnixListener::bind` to `connect_adapter_socket()`, and removed the `fs::remove_file` call before connect in `voicy_supertonic_tts_adapter`.
- **Adapter Concurrency & Protocol Bugs**:
  - `voicy_openai_compat_adapter`: handled `Cancel`/`Suspend` out-of-band without queuing behind blocking HTTP calls, eliminated invalid `BUSY -> SUSPEND` transition, and fixed streaming WAV header reads spanning multiple TCP chunks.
  - `voicy_deepgram_adapter`: fixed premature `FLAG_STREAM_END` on short TCP reads and moved HTTP calls off the socket reader thread.
  - `voicy_elevenlabs_adapter`, `voicy_nano_edge_tts_adapter`, `voicy_supertonic_tts_adapter`: fixed hardcoded `Pong` names and duplicate `Error`+`IDLE` emissions on `Cancel`.
  - `voicy_nano_edge_tts_adapter`: honored `python_bin` and `speed` settings, reported worker read errors, and fixed temp-file collisions in tests.
  - `voicy_sanotts_adapter` & `voicy_supertonic_tts_adapter`: moved synthesis off the reader thread, propagated worker `sample_rate` from `load`/`E` frames, passed configured `voice`/`lang`/`speed`/`steps` in `supertonic`, and reused loaded workers instead of reloading on every request.
  - `voicy_vosk_stt_adapter`: released worker mutex across blocking I/O and stopped overwriting `SUSPEND` with `IDLE`.
  - `voicy_kokoro_tts_adapter`: eliminated socket and context deadlocks, removed `unsafe fn libc_dup`, and migrated worker framing from `>I` to `<I`.
  - `voicy_zonos3_tts_adapter`: moved server/CLI synthesis off the reader thread and fixed dead preload check before `Init`.
  - `voicy_transcribe_cpp_adapter`: removed dead worker thread, kept `SUSPEND` state while dropping model handles, passed full `Init` config for `meta.model` overrides, fixed `--features native` types (`meta: None`, `flags: FLAG_STREAM_END`), and cleared compiler warnings.
- **Core IPC & Pipeline Leaks (`voicyCore`)**:
  - Handled `TARGET:CLR_PRIMARY` and `TARGET:CLR_SLOT` in `voicyCore/src/daemon/commands.rs` so `voicy target clear [slot]` clears targets instead of setting literal `"CLR_PRIMARY"` / `"CLR_SLOT"`.
  - Exposed `AdapterManager::remove_pending` (`pub(crate)`) and called it after `cancel_request` on timeout/cancel in `voicyCore/src/adapters/pipeline.rs`.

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
