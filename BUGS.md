# Voicy Audit Bug & Technical Debt Tracker

> **Purpose**: Git-tracked persistent ledger of all bugs, deferred items, user decisions, and code quality tasks from the 2026-12-05 audit (`development`, `trash`, `refactor-daemon`). Survives context compaction across sessions.  
> **Status Legend**: `[OPEN]` | `[DEFERRED]` | `[OUT OF SCOPE]` | `[FIXED]`

---

## Verification Log

- **2026-12-10**: Re-audited every `AUDIT_REPORT.md` finding against the current tree. Fully fixed items verified and pruned from this ledger: **H1–H4**, **M1–M3**, **L1–L3**, **Q1–Q4**. `cargo clippy --all-targets` reports **0 warnings**; `cargo test` passes **7/7**. **M5 (Partial) is retained below.**

---

## Partially Fixed (Retained)

### [FIXED] M5 (Partial) — Mutex Blocking & Poison Panics (`sink.rs`, `phonon.rs`, `daemon.rs`)
- **Files**: `src/host/sink.rs:33-78`, `src/tts/engine/phonon.rs:113, 260, 280, 307, 315, 347, 359`
- **Problem**: `pause_media()` holds `MEDIA_STATE` across blocking `playerctl` spawns; `phonon.rs` calls `.lock().unwrap()`.
- **Status**: Local portions appear addressed, but the item is retained as partially fixed pending confirmation; the `ws_server.rs` portion remains tracked separately as out of scope below.
- **Resolution Plan**: Release `MEDIA_STATE` lock before running `playerctl` (with rollback check if resumed concurrently); replace `.lock().unwrap()` with `.unwrap_or_else(|e| e.into_inner())`.

---

## Deferred & Out-of-Scope Items

### [DEFERRED] M4 — Audio Input Sample Rate Cached Once at Daemon Startup
- **File**: `src/stt/audio.rs:38-70`
- **Reason Deferred**: User operates with a single recording source; dynamic device sample-rate hot-swap is not currently needed.
- **Future Fix Note**: Replace `let source_rate = self.sample_rate;` inside `AudioRecorder::start_streaming()` with `let source_rate = config.sample_rate().0; self.sample_rate = source_rate;`.

### [OUT OF SCOPE] M5 (WS Server) — `src/comms/remote/ws_server.rs` Lock Across I/O & Unshared `input_lock`
- **File**: `src/comms/remote/ws_server.rs:137-157, 210-212, 226`
- **Reason**: Strictly excluded per `AGENT.md` Section 6 (coupled to external `voicyClient`). Do not modify without explicit user instruction.

### [DEFERRED TO RELEASE] `README.md` Config Example Sync
- **File**: `README.md:134-157`
- **Reason Deferred**: User explicitly requested skipping `README.md` updates until performing a tagged release.
