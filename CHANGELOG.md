# Changelog

All notable changes to the Voicy project since commit `159b1a88` (2026-11-23) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added
- **Module Banners**: Standardized `// INFO:` header banners across `comms`, `rain`, `stt`, `tts`, `prompts.rs`, `sound.rs`, `config.rs`, and `main.rs`.

### Refactored
- **RAIN & IPC Socket Communication**: Consolidated socket paths under `ipc::Sockets`, stripped duplicate `RainBroadcaster` thread/socket logic from `rain.rs`, and routed `TARGET:RAIN` payloads cleanly through `ipc::send_command`.

### Changed
- **`target.rs`**: `set_slot` no longer clears slots; `voicy target clear <primary|slot_number>` now handles clearing targets.
- **`tts/mod.rs`, `phonon.rs`, `daemon.rs`**: Renamed `TtsEngine::clear_and_stop` to `queue_free`.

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
