# Voicy Codebase Audit Report

**Audit Date**: 2026-12-05  
**Audited Branches**: `development` (`f8d0425`), `trash` (`f8d0425` + working tree), `refactor-daemon` (`5df4757`)  
**Scope**: All 30 Rust source files (`5,523` lines), `Cargo.toml`, `install.sh`, `AGENT.md`, `README.md` (`src/client/remote/` inspected read-only and excluded from remediation per `AGENT.md` Section 6).

---

## 1. Executive Summary & Verification Baseline

- **Baseline Compilation (`cargo clippy --all-targets`)**:
  - `development` / `trash`: Exits `0` with **13 warnings** in `bin "voicy"` (**14** in test target).
  - `refactor-daemon`: Exits `0` with **15 warnings** in `bin "voicy"` (**16** in test target).
- **Automated Tests (`cargo test`)**:
  - **7 passed, 0 failed**: 5 unit tests in `src/stt/postprocess.rs` and 2 filesystem-dependent unit tests in `src/utils/sound.rs`.
  - Zero test coverage exists for `daemon`, `ipc`, `config`, `paths`, `target`, `status`, `sink`, `output`, `usage`, `audio`, `preprocess`, `main`, or `phonon`.

---

## 2. Cross-Branch Diff Analysis

| Branch | Head Commit | Diff vs `development` | Assessment |
| :--- | :--- | :--- | :--- |
| **`development`** | `f8d0425` (`origin/development`) | Baseline | Stable head; `src/daemon.rs` (`1,251` lines) contains a monolithic 927-line `run_daemon()` function and 10-argument `start_stt_worker()`. |
| **`trash`** | `f8d0425` + dirty index/tree | Zero committed diffs; uncommitted edits in `session.sh` (tmux windows) and 4 staged `// BUG:` lines in `src/daemon.rs` (`1,256` lines) | Effectively identical to `development` except for local staged review notes and tmux launch script adjustments. |
| **`refactor-daemon`** | `5df4757` (*refactor: needs review*) | **Only `src/daemon.rs` changed** (`+1,186 / -1,003`, `1,434` lines) | Experimental structural refactor introducing `ParsedCommand`, `RecordingState`, `WorkerState`, `DaemonContext`, and dedicated `handle_*_command` functions. Preserves all runtime bugs from `development` and introduces 2 additional `clippy::too_many_arguments` warnings (`transcribe_chunk` 9 args, `commit_session` 12 args). |
| **`agent-audit`** | Branched from `f8d0425` | Tracks `AUDIT_REPORT.md`, `BUGS.md`, `plan.md`, and `voicy-audit-report.pdf` | Clean working branch for remediation without touching `development` or `trash`. |

---

## 3. Bugs Discovered

### High Severity

#### H1: Blocking 30s Read & Legacy `TARGET:RAIN` Routing Mismatch
- **Locations**: `src/client/ipc.rs:78-93`, `src/daemon.rs:488-499`, `src/client/local/output.rs:312-328`, `src/main.rs:237-243`
- **Details**:
  - `ipc::send_command(Sockets::Rain, &payload)` delegates to `send_command_to_path`, which sets a 30-second read timeout and calls `stream.read_to_string(&mut response)` waiting for EOF. One-way JSON notifications to `RAIN.sock` block the caller for up to 30 seconds whenever a peer listener keeps the Unix stream open.
  - Legacy `voicy target RAIN` (`TARGET:RAIN` inside `daemon.rs`) is obsolete old code; `voicy target --rain` (`src/main.rs:237`) is the proper flag for sending the `"hala rain!"` greeting directly to `Sockets::Rain` (`RAIN.sock`), and even `--rain` is slated for future removal. Currently `--rain` sends literal `"TARGET:RAIN"` via blocking `send_command` instead of `RainMessage::greeting()` via non-blocking write.

#### H2: `TtsManager::clear_and_stop()` Double-Resumes Media During Active STT Recording
- **Locations**: `src/tts/engine/phonon.rs:197-214, 355-369`, `src/client/local/sink.rs:82-98`
- **Details**: `clear_and_stop()` calls `sink::resume_media()` directly, while the playback thread separately maintains `media_is_paused: bool` and also calls `sink::resume_media()` once playback drains/stops. Calling `resume_media()` twice decrements `MEDIA_STATE.ref_count` an extra time, unpausing external media players (e.g., Spotify) even while active STT dictation holds a pause lock.

#### H3: Empty `tts.model_dir` Corrupts `tts_model_memory_mb`
- **Locations**: `src/utils/usage.rs:65-80`
- **Details**: With empty default `tts.model_dir` (`PathBuf::new()`), `tts_str` evaluates to `""`. Because `str::contains("")` is always `true` in Rust, every non-STT mapping in `/proc/self/smaps` is misclassified as TTS memory and summed into `tts_model_memory_mb`.

#### H4: Single-Threaded IPC Accept Loop Freezes on Stalled Clients
- **Locations**: `src/daemon.rs:447-464` (`development`), `1354-1371` (`refactor-daemon`)
- **Details**: `listener.incoming()` runs synchronously on the main daemon thread without calling `set_read_timeout` or `set_write_timeout` on accepted `UnixStream` connections. A client connecting without sending `\n` freezes `START`, `STOP`, `CANCEL`, and `STATUS` indefinitely.

---

### Medium Severity

#### M1: `START` Mutates `active_recording_target` While Recording + Stale Mode Flags
- **Locations**: `src/daemon.rs:615-679, 681-797, 799-827, 942-943`
- **Details**:
  - `"START"` executes `resolve_recording_slot` and assigns `active_recording_target` before checking `if recorder.is_recording()`. Calling `START` while already recording returns `already_recording` while silently overwriting the live session's target.
  - `active_recording_is_dictate` and `active_recording_is_btw` are never cleared on `STOP`, `CANCEL`, or `start_streaming` failure, causing `voicy status` (`src/client/local/status.rs:35-41`) to display the previous recording's mode when idle.

#### M2: `STATUS_FULL` Stale `model_profile` Path & Missing Client States
- **Locations**: `src/daemon.rs:829-864, 905-961, 1037-1109`
- **Details**:
  - `MODEL:<name>` updates `active_model_name` and `voicy_cfg.active_model` without updating `model_profile`, leaving `STATUS_FULL` reporting memory from the startup model directory.
  - `STATUS_FULL` duplicates status logic without checking `"client_listening"` or `"client_transmitting"` states handled by `STATUS`.

#### M3: `CANCEL` Race on Queued/Preprocessing Tasks & Chunker Flush on Cancel
- **Locations**: `src/daemon.rs:815-824`, `src/stt/audio.rs:189-195, 274-284`
- **Details**:
  - When `recorder.is_recording()` is `false`, `CANCEL` only cancels if `is_transcribing.load(Ordering::SeqCst)` is `true`. If chunks or `CommitSession` sit in `rx` or audio preprocessing, `is_transcribing` is `false`, so `CANCEL` replies `idle` and lets typing + `Enter` execute.
  - In `AudioRecorder::cancel()`, dropping `pcm_sender` wakes `pcm_rx.recv()` and exits the loop, but lines 190–195 still flush `active_chunk` to Whisper because no cancellation flag guards the final flush.

#### M4: Audio Sample Rate Cached Once at Daemon Boot `[DEFERRED]`
- **Locations**: `src/stt/audio.rs:38-70`
- **Details**: `AudioRecorder::new` captures `self.sample_rate` once at startup while `start_streaming` queries `device.default_input_config()` per recording (updating `channels` only). Deferred because current workflow uses a single recording source; tracked in `BUGS.md`.

#### M5: Blocking Subprocess Locks & Mutex Poison Panics
- **Locations**: `src/client/local/sink.rs:33-78`, `src/tts/engine/phonon.rs:113, 260, 280, 307, 315, 347, 359`, `src/client/remote/ws_server.rs:137-157, 210-212`
- **Details**:
  - `sink::pause_media()` holds `MEDIA_STATE` across blocking `playerctl` invocations.
  - `phonon.rs` calls `.lock().unwrap()` 7 times on `default_voice` and `current_sink`.
  - `ws_server.rs` (out of scope per `AGENT.md` Section 6) holds `clients` lock across blocking reads/writes and does not share `input_lock` with local worker delivery.

---

### Low Severity & Tooling Drift

#### L1: Ctrl+C Socket/Media Cleanup & Disabled TTS Log
- **Locations**: `src/daemon.rs:391-420, 432-438, 1210-1213`
- **Details**: `ctrlc::set_handler` calls `sink::resume_media()` instead of `force_resume_media()`, and exits via `std::process::exit(0)` without unlinking `voicy-events.sock`. When `tts.enabled == false` and `model_dir` is empty, initialization prints `Phonon TTS model not found at . TTS disabled.`.

#### L2: Hidden Slot `0` in `voicy status` Output
- **Locations**: `src/client/local/status.rs:71-89`, `src/main.rs:250`
- **Details**: `print_status` iterates only `1..=10`, omitting slot `0` even though number-row targets use `0..=9` (and `TargetState` supports any `u8` 0..=255).

#### L3: Dead Preprocessing Switches & Installer Drift
- **Locations**: `src/stt/preprocess.rs:13-17`, `install.sh:78-90, 149`, `README.md:134-157`
- **Details**: `preprocess.rs` keeps hardcoded `ENABLE_*` constants (`ENABLE_PRE_EMPHASIS = true` contradicting its `// Off by default` comment). `install.sh` still downloads obsolete `silero_vad.onnx` and references `agent_rules.md`. (`README.md` updates deferred until tagged release.)

---

## 4. Modularity & Code Quality Findings

1. **Monolithic `daemon.rs` Structure (`development`/`trash`)**:
   - `run_daemon()` spans 927 lines with deeply nested branches, duplicated `START`/`STOP`/`TOGGLE` recording flows, duplicated `DATASET:*` mutations, and a 10-argument `start_stt_worker`.
   - `refactor-daemon` validates the structural separation pattern (`DaemonContext`, `RecordingState`, `WorkerState`, `handle_*_command`), but needs parameter bundling (`SttWorkerContext`, `SttSession`) to eliminate 3 `clippy::too_many_arguments` warnings.
2. **CLI Dispatch Repetition (`src/main.rs`)**:
   - `main()` repeats `ipc::send_command(Sockets::Voicy, ...)` error handling 17 times and duplicates `Start`/`Toggle` flag building and `Tts`/`Speak` JSON formatting (`Commands::Speak` and `Commands::StopTts` are intentionally kept). `watch_daemon_status` polls `STATUS` every 100 ms with an unused `_socket_path`.
3. **Output Formatting Duplication (`src/client/local/output.rs`)**:
   - `deliver_text_with_mode` duplicates `is_btw` / `is_first` / `postprocess::post_process` checks across delivery branches.
4. **Fragmented Path Resolution Outside `src/paths.rs`**:
   - `rules.toml` (`postprocess.rs`, ignoring `$XDG_CONFIG_HOME`), UI sound assets (`sound.rs`), and `voices.json` (`daemon.rs`) re-implement path lookups instead of calling `crate::paths`. `broadcaster.rs` duplicates `DEFAULT_EVENTS_SOCKET`.
5. **Clippy Warnings (`13`–`15` total) & Dead Code**:
   - `clippy::module_inception` (`src/client/rain/mod.rs:13`)
   - `clippy::too_many_arguments` (`src/daemon.rs`)
   - `clippy::if_same_then_else` (`src/main.rs:322`)
   - `clippy::derivable_impls` (`src/config.rs:146`)
   - `clippy::collapsible_if` (`src/client/local/output.rs:103, 154`)
   - `clippy::manual_flatten` (`src/daemon.rs:1228`)
   - `clippy::needless_range_loop` (`src/stt/preprocess.rs:115, 147, 160`)
   - `clippy::unnecessary_cast` (`src/stt/audio.rs:83`)
   - `clippy::needless_borrows_for_generic_args` (`src/tts/engine/phonon.rs:456`)
   - `clippy::useless_format` (`src/stt/postprocess.rs:217`)
   - `#![allow(dead_code)]` masking unused `WhisperEngine::new` (`src/stt/engine/whisper.rs:1, 72`); unused `_synth`/`_voices_dir` (`src/tts/engine/phonon.rs:28, 30`).
