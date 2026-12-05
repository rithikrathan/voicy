# Voicy Low-Power Swarm Execution Plan

> **How to use this document**: Every task **T01–T18** touches **exactly ONE file** and contains verbatim `FIND` / `REPLACE` instructions. Workers MUST NOT reason beyond their task spec, MUST NOT modify any other file, and MUST NOT run `cargo build`, `cargo check`, `cargo clippy`, or `./install.sh`. The coordinator merges, checks with `cargo check` / `cargo clippy`, and commits in **< 1,000-line increments**.

---

## Global Rules for Coordinator & All Workers

1. **Banner Stripping (`agent-audit` branch rule)**: Before editing any bannered file in this branch, delete lines `1..=12` (the `// INFO:` ... `// ---...---` header block, plus its trailing blank line) cleanly so the user can review diffs before restoring banners. Do NOT remove any other comments (`// NOTE:`, `// TODO:`, `// WARN:`) except resolved `// BUG:` comments explicitly listed below.
2. **Scope Locks**:
   - **DO NOT TOUCH** `src/client/remote/` (`ws_server.rs`) — out of scope (`AGENT.md` Section 6).
   - **DO NOT TOUCH** `README.md` — deferred until tagged release.
   - **DO NOT FIX** audio hot-plug sample-rate drift in `src/stt/audio.rs` (`M4` — deferred in `BUGS.md`).
   - **KEEP** `Commands::Speak` and `Commands::StopTts` in `src/main.rs` (intentional).
   - **DO NOT RUN `cargo build`**: Coordinator uses ONLY `cargo check` and `cargo clippy --all-targets`.
3. **Commit Granularity**: Keep every git commit strictly **< 1,000 lines changed**.
4. **Worktree Isolation**: Spawn each worker in its own git worktree (`write-only`). Never run two parallel workers on the same file.

---

## Execution Waves

- **Wave 1 (Parallel Safe — 12 disjoint files)**: `T01` (`usage.rs`), `T02` (`phonon.rs`), `T03` (`sink.rs`), `T04` (`audio.rs`), `T05` (`ipc.rs`), `T06` (`paths.rs`), `T07` (`config.rs`), `T08` (`broadcaster.rs`), `T09` (`status.rs`), `T10` (`preprocess.rs`), `T11` (`whisper.rs`), `T12` (`client/rain/mod.rs`). Merge & run `cargo check`.
- **Wave 2 (Run After Wave 1)**: `T13a` -> commit -> `T13b` -> commit -> `T13c` -> commit (`src/daemon.rs`, sequential single worker!), parallel with `T14` (`output.rs`), `T15` (`main.rs`), `T16` (`postprocess.rs`), `T17` (`sound.rs`).
- **Wave 3 (Coordinator Finalize)**: `T18` (`install.sh`), `cargo check`, `cargo clippy --all-targets`, re-read & re-audit all source files, update `BUGS.md` statuses (`[FIXED]` / `[DEFERRED]`).

---

## Wave 1 Tasks (Independent Single-File Workers)

### T01 — Guard Empty Path Match in `src/utils/usage.rs`
- **File**: `src/utils/usage.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep line 17 (`// NOTE: not that useful yk, maybe remove this later`).
  2. **FIND** (lines 77–80):
     ```rust
                         cur_is_stt =
                             p.contains(&stt_str) || p.contains("sherpa") || p.contains("whisper");
                         cur_is_tts =
                             p.contains(&tts_str) || p.contains("phonon") || p.contains(".gguf");
     ```
     **REPLACE**:
     ```rust
                         cur_is_stt = (!stt_str.is_empty() && p.contains(&stt_str))
                             || p.contains("sherpa")
                             || p.contains("whisper");
                         cur_is_tts = (!tts_str.is_empty() && p.contains(&tts_str))
                             || p.contains("phonon")
                             || p.contains(".gguf");
     ```

### T02 — Fix Double `resume_media()`, Poison Panics & Dead Fields in `src/tts/engine/phonon.rs`
- **File**: `src/tts/engine/phonon.rs` (no banner present)
- **Actions**:
  1. **FIND** (lines 27–37):
     ```rust
     pub struct TtsManager {
         _synth: Arc<Mutex<Synth>>,
         default_voice: Arc<Mutex<String>>,
         _voices_dir: PathBuf,
         current_sink: Arc<Mutex<Option<Arc<Sink>>>>,
     ```
     **REPLACE**:
     ```rust
     pub struct TtsManager {
         default_voice: Arc<Mutex<String>>,
         current_sink: Arc<Mutex<Option<Arc<Sink>>>>,
     ```
  2. In line 7 change `use std::path::{Path, PathBuf};` to `use std::path::Path;`.
  3. **FIND** (lines 292–302):
     ```rust
             Ok(Self {
                 _synth: synth_arc,
                 default_voice: default_voice_arc,
                 _voices_dir: voices_dir,
                 current_sink: current_sink_arc,
     ```
     **REPLACE**:
     ```rust
             Ok(Self {
                 default_voice: default_voice_arc,
                 current_sink: current_sink_arc,
     ```
  4. Replace every `.lock().unwrap()` on `dv_clone`, `cs_clone`, and `self.current_sink` (lines 113, 260, 280, 307, 315, 347, 359) with `.lock().unwrap_or_else(|e| e.into_inner())`.
  5. **FIND** in `clear_and_stop` (lines 359–366):
     ```rust
             let mut guard = self.current_sink.lock().unwrap_or_else(|e| e.into_inner());
             if let Some(sink) = guard.take() {
                 sink.stop();
             }
             self.is_speaking.store(false, Ordering::SeqCst);
             resume_media();
     ```
     **REPLACE** (playback thread solely owns TTS `resume_media()`):
     ```rust
             let mut guard = self.current_sink.lock().unwrap_or_else(|e| e.into_inner());
             if let Some(sink) = guard.take() {
                 sink.stop();
             }
             self.is_speaking.store(false, Ordering::SeqCst);
     ```
  6. Line 456: change `.ends_with(&['.', '!', '?'])` to `.ends_with(['.', '!', '?'])`.

### T03 — Drop Lock Before `playerctl` in `src/client/local/sink.rs`
- **File**: `src/client/local/sink.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. **FIND** `pub fn pause_media()` (lines 32–78) **REPLACE**:
     ```rust
     pub fn pause_media() {
         let should_pause = {
             let mut state = match MEDIA_STATE.lock() {
                 Ok(guard) => guard,
                 Err(poisoned) => poisoned.into_inner(),
             };
             state.ref_count += 1;
             state.ref_count == 1
         };

         if !should_pause {
             return;
         }

         let output = match Command::new("playerctl").arg("-l").output() {
             Ok(out) if out.status.success() => out,
             _ => return,
         };

         let mut newly_paused = Vec::new();
         let text = String::from_utf8_lossy(&output.stdout);
         for line in text.lines() {
             let player = line.trim();
             if player.is_empty() {
                 continue;
             }

             if let Ok(status_out) = Command::new("playerctl")
                 .args(["-p", player, "status"])
                 .output()
             {
                 let status = String::from_utf8_lossy(&status_out.stdout)
                     .trim()
                     .to_lowercase();
                 if status == "playing" {
                     if let Ok(res) = Command::new("playerctl")
                         .args(["-p", player, "pause"])
                         .status()
                     {
                         if res.success() {
                             newly_paused.push(player.to_string());
                         }
                     }
                 }
             }
         }

         if newly_paused.is_empty() {
             return;
         }

         let rollback = {
             let mut state = match MEDIA_STATE.lock() {
                 Ok(guard) => guard,
                 Err(poisoned) => poisoned.into_inner(),
             };
             if state.ref_count > 0 {
                 for p in newly_paused {
                     state.paused_players.insert(p);
                 }
                 Vec::new()
             } else {
                 newly_paused
             }
         };

         for player in rollback {
             let _ = Command::new("playerctl")
                 .args(["-p", &player, "play"])
                 .status();
         }
     }
     ```

### T04 — Skip Chunker Flush on Cancel & Clippy Fix in `src/stt/audio.rs`
- **File**: `src/stt/audio.rs` (NOTE: `sample_rate` caching `M4` is DEFERRED — keep `source_rate = self.sample_rate;` untouched!)
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. Add `is_canceled: Arc<AtomicBool>,` to `pub struct AudioRecorder` (line 20–28), and initialize `is_canceled: Arc::new(AtomicBool::new(false)),` in `AudioRecorder::new` (line 40–48).
  3. At line 75 in `start_streaming`, add right after `self.is_recording.store(true, Ordering::SeqCst);`:
     ```rust
             self.is_canceled.store(false, Ordering::SeqCst);
             let is_canceled_chunker = Arc::clone(&self.is_canceled);
     ```
  4. Line 83: change `16000 as f64 / source_rate as f64` to `16000_f64 / source_rate as f64`.
  5. **FIND** (lines 189–195):
     ```rust
                 // Flush final accumulated chunk on session stop
                 if !active_chunk.is_empty() {
                     // Must have at least 0.25 seconds of speech
                     if active_chunk.len() >= 4000 {
                         let _ = chunk_sender.send(active_chunk);
                     }
                 }
     ```
     **REPLACE**:
     ```rust
                 // Flush final accumulated chunk only when stopped normally
                 if !is_canceled_chunker.load(Ordering::SeqCst) && active_chunk.len() >= 4000 {
                     let _ = chunk_sender.send(active_chunk);
                 }
     ```
  6. In `pub fn cancel(&mut self)` (line 274), add `self.is_canceled.store(true, Ordering::SeqCst);` BEFORE `self.pcm_sender = None;`.

### T05 — Add Fire-and-Forget Socket Writer in `src/client/ipc.rs`
- **File**: `src/client/ipc.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. Append after `send_command_to_path` (line 93):
     ```rust
     // sends a one-way payload without waiting for an EOF response
     pub fn send_fire_and_forget(
         target: Sockets,
         payload: &str,
     ) -> Result<(), Box<dyn std::error::Error>> {
         let socket_path = target.path();
         let mut stream = UnixStream::connect(&socket_path).map_err(|e| {
             format!(
                 "Failed to connect to socket at {}: {}",
                 socket_path.display(),
                 e
             )
         })?;
         stream.set_write_timeout(Some(Duration::from_millis(500)))?;
         stream.write_all(format!("{}\n", payload.trim()).as_bytes())?;
         stream.flush()?;
         let _ = stream.shutdown(std::net::Shutdown::Both);
         Ok(())
     }
     ```

### T06 — Centralize Asset & Rules Paths in `src/paths.rs`
- **File**: `src/paths.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep line 16 comment (`// special ipc for our PROJECT RAIN`) and line 22 comment.
  2. Below `DEFAULT_CONFIG_FILENAME`, add:
     ```rust
     pub const DEFAULT_RULES_FILENAME: &str = "rules.toml";
     pub const DEFAULT_VOICES_FILENAME: &str = "voices.json";
     ```
  3. Append at bottom of `src/paths.rs`:
     ```rust
     pub fn get_rules_path() -> PathBuf {
         get_config_dir().join(DEFAULT_RULES_FILENAME)
     }

     pub fn get_data_assets_dir() -> Option<PathBuf> {
         if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
             if !data_home.is_empty() {
                 return Some(PathBuf::from(data_home).join("voicy").join("assets"));
             }
         }
         std::env::var("HOME")
             .ok()
             .map(|h| PathBuf::from(h).join(".local").join("share").join("voicy").join("assets"))
     }

     pub fn get_voices_json_paths() -> Vec<PathBuf> {
         let mut paths = Vec::new();
         if let Some(dir) = get_data_assets_dir() {
             paths.push(dir.join(DEFAULT_VOICES_FILENAME));
         }
         paths.push(PathBuf::from("assets").join(DEFAULT_VOICES_FILENAME));
         paths
     }

     pub fn get_ui_sound_path(filename: &str) -> PathBuf {
         if let Some(dir) = get_data_assets_dir() {
             let p = dir.join("ui").join(filename);
             if p.exists() {
                 return p;
             }
         }
         PathBuf::from("assets").join("ui").join(filename)
     }
     ```

### T07 — Derive `Default` on `VoicyConfig` in `src/config.rs`
- **File**: `src/config.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep existing `// NOTE:` and `// TODO:` comments.
  2. Change lines 134–158: add `Default` to `#[derive(Debug, Clone, Serialize, Deserialize, Default)]` on `pub struct VoicyConfig`, and delete the manual `impl Default for VoicyConfig { ... }` block.

### T08 — Drop Duplicate Event Socket Constant in `src/client/local/broadcaster.rs`
- **File**: `src/client/local/broadcaster.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. Delete line 21 (`pub const DEFAULT_EVENTS_SOCKET: &str = "voicy-events.sock";`).

### T09 — Print All Slots `0..=9` + `u8` Support in `src/client/local/status.rs`
- **File**: `src/client/local/status.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep line 16 comment (`// need better status stats`); delete fixed line 15 `// TODO:` comment.
  2. Change `use std::collections::HashMap;` to `use std::collections::BTreeMap;` and `slots_map: HashMap<u8, String>` to `BTreeMap<u8, String>`.
  3. **FIND** (lines 84–89):
     ```rust
         println!("  Primary:       {}", target);
         for slot in 1..=10 {
             if let Some(dest) = slots_map.get(&slot) {
                 println!("  Slot {:2}:      {}", slot, dest);
             }
         }
     ```
     **REPLACE** (prints `0..=9` plus any extra `u8` slots sorted, matching 15-char label alignment):
     ```rust
         println!("  Primary:       {}", target);
         for (slot, dest) in &slots_map {
             println!("  Slot {:<2}:       {}", slot, dest);
         }
     ```

### T10 — Fix Range Loop Lints in `src/stt/preprocess.rs`
- **File**: `src/stt/preprocess.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep all user constants and comments (lines 13–17).
  2. **FIND** (lines 114–123):
     ```rust
         let mut is_speech = vec![false; num_frames];
         for i in 0..num_frames {
             let start = i * frame_size;
             let frame = &samples[start..start + frame_size];
             let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
             let rms = (sum_sq / frame_size as f32).sqrt();
             if rms >= config.threshold {
                 is_speech[i] = true;
             }
         }
     ```
     **REPLACE**:
     ```rust
         let mut is_speech = vec![false; num_frames];
         for (flag, frame) in is_speech.iter_mut().zip(samples.chunks_exact(frame_size)) {
             let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
             let rms = (sum_sq / frame_size as f32).sqrt();
             if rms >= config.threshold {
                 *flag = true;
             }
         }
     ```
  3. **FIND** (lines 145–172):
     ```rust
         let mut outer_speech = vec![false; outer_num_frames];

         for i in 0..outer_num_frames {
             let start = i * frame_size;
             let frame = &trimmed_outer[start..start + frame_size];
             let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
             let rms = (sum_sq / frame_size as f32).sqrt();
             if rms >= config.threshold {
                 outer_speech[i] = true;
             }
         }

         let mut keep_mask = vec![false; trimmed_outer.len()];
         let mut silence_run = 0;

         for i in 0..outer_num_frames {
             let start = i * frame_size;
             let end = start + frame_size;
             if outer_speech[i] {
                 silence_run = 0;
                 keep_mask[start..end].fill(true);
             } else {
                 silence_run += 1;
                 if silence_run <= max_pause_frames {
                     keep_mask[start..end].fill(true);
                 }
             }
         }
     ```
     **REPLACE**:
     ```rust
         let mut outer_speech = vec![false; outer_num_frames];

         for (flag, frame) in outer_speech.iter_mut().zip(trimmed_outer.chunks_exact(frame_size)) {
             let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
             let rms = (sum_sq / frame_size as f32).sqrt();
             if rms >= config.threshold {
                 *flag = true;
             }
         }

         let mut keep_mask = vec![false; trimmed_outer.len()];
         let mut silence_run = 0;

         for (i, &speech) in outer_speech.iter().enumerate() {
             let start = i * frame_size;
             let end = start + frame_size;
             if speech {
                 silence_run = 0;
                 keep_mask[start..end].fill(true);
             } else {
                 silence_run += 1;
                 if silence_run <= max_pause_frames {
                     keep_mask[start..end].fill(true);
                 }
             }
         }
     ```

### T11 — Remove Dead Code & Blanket Allow in `src/stt/engine/whisper.rs`
- **File**: `src/stt/engine/whisper.rs` (no banner present)
- **Actions**:
  1. Delete line 1 (`#![allow(dead_code)]`).
  2. Delete unused `pub fn new<P: AsRef<Path>>(model_dir: P) ...` (lines 72–83).

### T12 — Silence `module_inception` Warning in `src/client/rain/mod.rs`
- **File**: `src/client/rain/mod.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. Write `#[allow(clippy::module_inception)]` directly above `pub mod rain;`.

---

## Wave 2 Tasks (Run After Wave 1 Merged)

### T13 — Granular Remediation & Refactor of `src/daemon.rs` (Single Worker, 3 Commits < 1,000 Lines Each)
**Precondition**: Wave 1 merged. Work directly from current `src/daemon.rs` (no banner present). Stop between **T13a**, **T13b**, and **T13c** so Coordinator commits each step individually under 1,000 lines.

#### Step T13a (Bug Fixes & Worker Struct Grouping — Commit 1)
1. Remove unused `use crate::client::rain::rain::RainMessage;` and `Sockets` from line 9 (`use crate::client::ipc;`), remove `use crate::client::ipc::Sockets;` after dropping `TARGET:RAIN`.
2. Replace `SttWorkerTask` and `start_stt_worker` (lines 22–285) with grouped `SttWorkerContext`, `SttSession`, `completed_task_id: Arc<AtomicU64>`, `transcribe_chunk(&[f32], u64, &SttWorkerContext, &mut SttSession)`, and `commit_session(bool, bool, Option<String>, u64, &SttWorkerContext, &mut SttSession)`. Ensure EVERY return branch in `transcribe_chunk` and `commit_session` updates `ctx.completed_task_id.store(task_id, Ordering::SeqCst);`.
3. In `run_daemon`:
   - Add `let completed_task_id = Arc::new(AtomicU64::new(0));` and pass it into `SttWorkerContext`.
   - Fix TTS disabled log: check `if !voicy_cfg.tts.enabled` (`"[voicy] TTS disabled in config.toml."`) before `model_dir.as_os_str().is_empty() || !voicy_cfg.tts.model_dir.exists()`.
   - In `ctrlc::set_handler`: call `sink::force_resume_media();` and remove both `&sock_for_cleanup` and `&broadcaster_for_cleanup`.
   - Right after `Ok(s) => s` in `for stream in listener.incoming()`:
     `let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));`
     `let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));`
   - Delete legacy `if base_cmd == "TARGET:RAIN" { ... }` block (lines 488–499).
   - Move `if recorder.is_recording()` check to the VERY TOP of `"START"` before `slot_opt` lookup or mutating `active_recording_*`.
   - Reset `active_recording_is_dictate = false; active_recording_is_btw = false;` on `STOP`, `TOGGLE` stop, `CANCEL` recording, and `start_streaming` `Err`.
   - In `"CANCEL"` `else if`: trigger cancel if `is_transcribing.load(Ordering::SeqCst) || completed_task_id.load(Ordering::SeqCst) < task_counter.load(Ordering::SeqCst)`.
   - In `"STATUS_FULL"`: call shared `get_daemon_status` helper so `"client_listening"` and `"client_transmitting"` match `"STATUS"`.
   - In `"MODEL:"` `Ok(Ok(reloaded_name))`: save `let new_profile = profile.clone();` before sending `ReloadModel`, then set `model_profile = new_profile;`.
   - In `get_voice_catalog_formatted()`: iterate `for path in crate::paths::get_voices_json_paths()` (no `Option` wrapper -> fixes `clippy::manual_flatten`).
   - Delete resolved bottom `// BUG:` comment block (lines 1252–1256).

#### Step T13b (Extract Command Parsing & Recording Helpers — Commit 2)
1. Extract `ParsedCommand`, `RecordingState`, `WorkerState`, `parse_command()`, `resolve_recording_slot()`, `start_recording()`, `stop_recording()`, `cancel_recording()`, `handle_target_command()`, and `handle_recording_command()`.
2. Wire `TARGET`, `START`, `STOP`, `TOGGLE`, and `CANCEL` inside `run_daemon()` to these functions. Keep exact wire strings and log formats unchanged.

#### Step T13c (Extract Init & Remaining Domain Handlers — Commit 3)
1. Extract `DaemonContext`, `load_daemon_config()`, `initialize_broadcaster()`, `initialize_tts()`, `handle_status_command()`, `handle_client_command()`, `handle_tts_command()`, `handle_model_command()`, `handle_dataset_command()`.
2. Replace `.lock().unwrap()` on `active_target` and `dataset_settings` with `.lock().unwrap_or_else(|e| e.into_inner())`.
3. Shrink `run_daemon()` to initialization + clean dispatch loop.

### T14 — Cleanup Legacy `RAIN` Branch & Lints in `src/client/local/output.rs`
- **File**: `src/client/local/output.rs` (no banner; KEEP lines 1–2 `// WARN: risky!! and vulnerable:`)
- **Actions**:
  1. Line 103 (`press_enter_key`) & line 154 (`type_text`): collapse nested `if` statements (`&&`) to clear `clippy::collapsible_if`.
  2. Remove Channel 0 (`// Channel 0: Special RAIN Target Mode`, lines 311–328) since legacy `voicy target RAIN` is removed.
  3. Add helper `fn format_delivered_text(text: &str, is_btw: bool, is_first: bool) -> String` and reuse it in Channel 1 and Channel 2 (keep fallback branch `if is_btw { format_btw_instruction(text) } else { text.to_string() }` identical).

### T15 — Refactor CLI & Fix `--rain` in `src/main.rs`
- **File**: `src/main.rs` (**Keep `Commands::Speak` and `Commands::StopTts`!**)
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep user comment on line 258 (`// misnomer for using "destination"...`).
  2. Add three helpers below `main()`:
     - `fn send_daemon_command(cmd: &str) -> Option<String>` wrapping `ipc::send_command(Sockets::Voicy, cmd)` + printing error once.
     - `fn build_recording_command(action: &str, dictate: bool, btw: bool, slot: Option<u8>) -> String`.
     - `fn send_speak_command(text: String, voice: Option<String>, volume: Option<f32>)`.
  3. **FIND** `if rain` (lines 237–243) **REPLACE** (direct non-blocking greeting to `RAIN.sock` + future removal reminder):
     ```rust
                 if rain {
                     // TODO: --rain only emits "hala rain!" and is slated for future removal
                     let payload = client::rain::rain::RainMessage::greeting();
                     match ipc::send_fire_and_forget(Sockets::Rain, &payload) {
                         Ok(()) => println!("{}", payload),
                         Err(e) => eprintln!("Error communicating with RAIN socket: {}", e),
                     }
                     return Ok(());
                 }
     ```
  4. In `Commands::Status` (lines 322–326): merge `if short` and `else if json` into `if short || json { println!("{}", r); }` (`clippy::if_same_then_else`).
  5. Move `paths::get_socket_path()` inside `Commands::Daemon`, and remove unused `_socket_path` from `watch_daemon_status()`.

### T16 — Wire `paths::get_rules_path()` in `src/stt/postprocess.rs`
- **File**: `src/stt/postprocess.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12). Keep line 63 (`// TODO: lean how this works`).
  2. Delete unused `pub const RELATIVE_RULES_PATH` and update `config_path()` (`#[cfg(not(test))] crate::paths::get_rules_path()`, preserving `#[cfg(test)]` path).
  3. Line 217: change `format!("/btw")` to `"/btw"`.

### T17 — Wire `paths::get_ui_sound_path()` in `src/utils/sound.rs`
- **File**: `src/utils/sound.rs`
- **Actions**:
  1. Remove the `// INFO:` banner block (lines 1–12).
  2. Delete `const SHARE_ASSETS_SUBDIR` and replace `get_sound_path(filename)` body with `crate::paths::get_ui_sound_path(filename)`.

---

## Wave 3 Tasks (Coordinator Documentation & Audit)

### T18 — Synchronize `install.sh` (Skip `README.md`)
- **File**: `install.sh` (no banner present)
- **Actions**:
  1. Remove lines 78–90 (obsolete Silero VAD model download/check block).
  2. Verify line 149 (`agent_rules.md`) has a clean fallback or optional notice when `agent_rules.md` is absent in repo root.

### Final Coordinator Checklist
1. Never run `cargo build`. Validate ONLY with `cargo check` and `cargo clippy --all-targets` (`0` warnings in `voicy`).
2. Read all modified source files in full after edits and perform a post-fix audit.
3. Update `BUGS.md` statuses (`[FIXED]` / `[DEFERRED]`), keeping every commit cleanly `< 1,000` lines.
