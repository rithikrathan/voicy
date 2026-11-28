# Changelog

All notable changes to the Voicy project since commit `159b1a88` (2026-11-23) are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.0.0 (insecure, unoptimized)] - 2026-11-28

### Added
- **Centralized Prompt Architecture (`src/prompts.rs`)**:
  - Unified all agent prompt wrappers, `/btw` instructions, command macro prompts, and `VOICY_SUFFIX` into a single module.
  - Reusable helper functions: `format_btw_instruction()`, `format_repeat_prompt()`, and `format_log_command_prompt()`.
- **First-Chunk Only Macro Triggering**:
  - Added `is_first` chunk tracking in `daemon.rs` and `output.rs`.
  - Prefix macros (such as `log`, `status`, `repeat`) now only evaluate on the initial chunk of an utterance. Subsequent streaming chunks stream as raw text, preventing mid-speech silence breaks from triggering false command macros.
- **Rule Engine `mtime` In-Memory Caching (`src/stt/post_processor.rs`)**:
  - Implemented high-performance file timestamp (`mtime`) caching for `~/.config/voicy/rules.toml`.
  - Replaced repetitive disk reads with nanosecond metadata checks, serving rules from memory and hot-reloading instantly upon file modification.
- **Natural Language Intent Routing Specification**:
  - Documented edge micro-model classification architecture using quantized sub-100M encoder models (`all-MiniLM-L6-v2`) for battery-conscious intent parsing without rigid regex rules.
- **Production `.gitignore`**:
  - Comprehensive ignore patterns covering model weights (`*.onnx`, `*.gguf`), local agent and session directories (`.gemini/`, `.agents/`, `scratch/`, `trash/`), temporary audio caches, and editor swap files.

### Changed
- **Punctuation Normalization**:
  - Restored trailing punctuation trimming (`.`, `?`, `!`, `,`) before single-word command checks, preventing Whisper transcription artifacts (e.g., `"Status."`) from failing exact matches.
- **Rule Data Structure Consolidation**:
  - Merged identical `ExactRule` and `PrefixRule` definitions into a unified `Rule` struct.
- **Licensing & Header Standardization**:
  - Updated all codebase headers and metadata to **GNU General Public License Version 3 (GPL-3.0-only)**.
  - Cleaned repository URLs to canonical format `rithikrathan/voicy.git`.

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
