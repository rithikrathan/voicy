# Voicy Audit Bug & Technical Debt Tracker

> **Purpose**: Git-tracked persistent ledger of all bugs, deferred items, user decisions, and code quality tasks from the 2026-12-05 audit (`development`, `trash`, `refactor-daemon`). Survives context compaction across sessions.  
> **Status Legend**: `[OPEN]` | `[DEFERRED]` | `[OUT OF SCOPE]` | `[FIXED]`

---

## Active Bugs (In Scope)

### [FIXED] H1 — Blocking 30s IPC Read & Legacy `TARGET:RAIN` Path
- **Files**: `src/client/ipc.rs:78-93`, `src/main.rs:237-243`, `src/daemon.rs:488-499`, `src/client/local/output.rs:312-328`
- **Problem**: `ipc::send_command(Sockets::Rain, ...)` blocks in `read_to_string()` for up to 30s waiting for EOF. `voicy target RAIN` (`TARGET:RAIN` in `daemon.rs`) is legacy code; `--rain` is the proper path and only sends `"hala rain!"` (and will itself be removed later — add a reminder comment).
- **Resolution Plan**:
  - Add `ipc::send_fire_and_forget(Sockets::Rain, &str)` in `src/client/ipc.rs`.
  - Remove `TARGET:RAIN` special handler from `src/daemon.rs` and remove Channel 0 (`target == "RAIN"`) from `src/client/local/output.rs` (since `voicy target RAIN` is obsolete old code).
  - Update `voicy target --rain` in `src/main.rs` to send `RainMessage::greeting()` via `ipc::send_fire_and_forget(Sockets::Rain, &payload)` with a `// TODO: remove --rain in future release` reminder comment.

### [FIXED] H2 — `TtsManager::clear_and_stop()` Unpauses Media During Active STT Recording
- **Files**: `src/tts/engine/phonon.rs:197-214, 355-369`, `src/client/local/sink.rs:82-98`
- **Problem**: `clear_and_stop()` calls `sink::resume_media()` directly, while the TTS playback thread independently tracks `media_is_paused` and also calls `sink::resume_media()`. Extra `resume_media()` decrements drop `MEDIA_STATE.ref_count` to `0` and resume Spotify mid-dictation.
- **Resolution Plan**: Remove `resume_media()` from `clear_and_stop()` so the playback thread solely owns TTS media pause/resume state.

### [FIXED] H3 — Empty `tts.model_dir` Corrupts `tts_model_memory_mb`
- **Files**: `src/utils/usage.rs:65-80`
- **Problem**: `p.contains("")` is always `true` in Rust; default empty `tts.model_dir` sums every non-STT `/proc/self/smaps` region into `tts_model_memory_mb`.
- **Resolution Plan**: Apply standard guard: `(!stt_str.is_empty() && p.contains(&stt_str))` and `(!tts_str.is_empty() && p.contains(&tts_str))`.

### [FIXED] H4 — Single-Threaded IPC Loop Freezes on Stalled Clients
- **Files**: `src/daemon.rs:447-464`
- **Problem**: Accepted `UnixStream` handles have no read/write timeouts; a stalled client hangs the entire daemon IPC loop.
- **Resolution Plan**: Apply standard fix: call `stream.set_read_timeout(Some(Duration::from_secs(2)))` and `stream.set_write_timeout(Some(Duration::from_secs(5)))` on accept.

### [FIXED] M1 — `START` Overwrites Target While Already Recording + Stale Mode Flags
- **Files**: `src/daemon.rs:615-679, 681-797, 799-827, 942-943`
- **Problem**: `START` mutates `active_recording_target` before checking `recorder.is_recording()`. Also `is_dictate` / `is_btw` never reset on `STOP`, `CANCEL`, or `start_streaming` failure, misleading `voicy status`.
- **Resolution Plan**: Check `recorder.is_recording()` FIRST in `START` before slot lookup or state mutation; reset `is_dictate`, `is_btw`, and `target_override` on `STOP`, `CANCEL`, and `start_streaming` `Err`.

### [FIXED] M2 — `STATUS_FULL` Uses Stale Model Path & Omits Client States
- **Files**: `src/daemon.rs:829-864, 905-961, 1037-1109`
- **Problem**: `MODEL:<name>` hot-swap does not update `model_profile`, leaving `STATUS_FULL` memory stats pointing at startup model; `STATUS_FULL` omits `"client_listening"` and `"client_transmitting"` from `STATUS`.
- **Resolution Plan**: Reuse `get_daemon_status()` in `STATUS_FULL`, and update `model_profile` on successful `ReloadModel`.

### [FIXED] M3 — `CANCEL` Misses Queued/Preprocessing Tasks & Chunker Flushes on Cancel
- **Files**: `src/daemon.rs:815-824`, `src/stt/audio.rs:189-195, 274-284`
- **Problem**: `CANCEL` checks only `is_transcribing` when not recording, missing tasks queued in `rx` or preprocessing. `AudioRecorder::cancel()` still lets chunker flush `active_chunk` to Whisper.
- **Resolution Plan**: Add `completed_task_id: Arc<AtomicU64>` to `WorkerState` so `CANCEL` catches `completed_task_id < task_counter` as well as `is_transcribing`; add `is_canceled: Arc<AtomicBool>` in `AudioRecorder` to skip final flush in `cancel()`.

### [FIXED] M5 (Partial) — Mutex Blocking & Poison Panics (`sink.rs`, `phonon.rs`, `daemon.rs`)
- **Files**: `src/client/local/sink.rs:33-78`, `src/tts/engine/phonon.rs:113, 260, 280, 307, 315, 347, 359`
- **Problem**: `pause_media()` holds `MEDIA_STATE` across blocking `playerctl` spawns; `phonon.rs` calls `.lock().unwrap()`.
- **Resolution Plan**: Release `MEDIA_STATE` lock before running `playerctl` (with rollback check if resumed concurrently); replace `.lock().unwrap()` with `.unwrap_or_else(|e| e.into_inner())`.

### [FIXED] L1 — Ctrl+C Socket/Media Cleanup & Disabled TTS Startup Log
- **Files**: `src/daemon.rs:391-420, 432-438`
- **Problem**: Ctrl+C calls `resume_media()` instead of `force_resume_media()` and leaks `voicy-events.sock`. Disabled TTS with empty path logs `Phonon TTS model not found at . TTS disabled.`.
- **Resolution Plan**: Call `sink::force_resume_media()` and unlink both sockets in `ctrlc` handler; check `!voicy_cfg.tts.enabled` first in TTS initialization.

### [FIXED] L2 — Slot `0` Omitted from Status Output (`0..=9` + `u8` Support)
- **Files**: `src/client/local/status.rs:71-89`
- **Problem**: Loop `for slot in 1..=10` omits num-key slot `0` (and ignores arbitrary `u8` slots if stored).
- **Resolution Plan**: Print slots `0..=9` cleanly in sorted order, plus any additional populated `u8` slots `>= 10` (`u8` 0..=255 storage preserved).

### [FIXED] L3 — Stale `install.sh` Silero VAD / `agent_rules.md` Steps & `preprocess.rs` Loops
- **Files**: `src/stt/preprocess.rs`, `install.sh:78, 134-139`
- **Resolution Applied**: Removed obsolete `silero_vad.onnx` check/download from `install.sh`, guarded missing `agent_rules.md`, refactored `preprocess.rs` frame detection helper and iterator loops while keeping user comments (`ENABLE_PRE_EMPHASIS` comment kept untouched). (**`README.md` deliberately skipped until tagged release.**)

---

## Modularity, Quality & Architecture Items

### [FIXED] Q1 — Massive Structural Refactor & Cleanup of `src/daemon.rs`
- **Note**: `refactor-daemon` is experimental; implement full clean refactor directly on `agent-audit` with `SttWorkerContext` / `SttSession` so every function stays cleanly modular with zero `too_many_arguments` warnings.

### [FIXED] Q2 — CLI Helper Deduplication & Clippy Cleanups (`src/main.rs`)
- **Note**: **`Commands::Speak` and `Commands::StopTts` are intentional and MUST be kept.** Deduplicate repeated IPC call/error boilerplate and fix `clippy::if_same_then_else`.

### [FIXED] Q3 — Centralize XDG Asset & Rules Paths (`src/paths.rs`, `postprocess.rs`, `sound.rs`, `broadcaster.rs`)
- Move `rules.toml`, UI sound paths, and `voices.json` path helpers into `src/paths.rs` honoring `$XDG_CONFIG_HOME` / `$XDG_DATA_HOME`. Remove duplicate `DEFAULT_EVENTS_SOCKET` in `broadcaster.rs`.

### [FIXED] Q4 — Resolve All Remaining Clippy Lints & Dead Code
- Fix `module_inception`, `derivable_impls`, `collapsible_if`, `manual_flatten`, `needless_range_loop`, `unnecessary_cast`, `needless_borrows_for_generic_args`, `useless_format`.
- Drop `#![allow(dead_code)]` + unused `WhisperEngine::new` (`whisper.rs`); drop `_synth` / `_voices_dir` (`phonon.rs`).

---

## Deferred & Out-of-Scope Items

### [DEFERRED] M4 — Audio Input Sample Rate Cached Once at Daemon Startup
- **File**: `src/stt/audio.rs:38-70`
- **Reason Deferred**: User operates with a single recording source; dynamic device sample-rate hot-swap is not currently needed.
- **Future Fix Note**: Replace `let source_rate = self.sample_rate;` inside `AudioRecorder::start_streaming()` with `let source_rate = config.sample_rate().0; self.sample_rate = source_rate;`.

### [OUT OF SCOPE] M5 (WS Server) — `src/client/remote/ws_server.rs` Lock Across I/O & Unshared `input_lock`
- **File**: `src/client/remote/ws_server.rs:137-157, 210-212, 226`
- **Reason**: Strictly excluded per `AGENT.md` Section 6 (coupled to external `voicyClient`). Do not modify without explicit user instruction.

### [DEFERRED TO RELEASE] `README.md` Config Example Sync
- **File**: `README.md:134-157`
- **Reason Deferred**: User explicitly requested skipping `README.md` updates until performing a tagged release.
