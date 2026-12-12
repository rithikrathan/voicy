# Fragmentation Plan

## Phase A — Decouple & Fragment `src/comms/remote/ws_server.rs` (1,077 lines)

1. **Move host & TTS responsibilities out of `comms/remote`:**
   - **`src/host/output.rs`**: Move `send_desktop_key`, `split_key_for_desktop`, and `split_key_for_ydotool` from `src/comms/remote/ws_server.rs`, reusing `apply_display_env` (removes duplicate `desktop_display_env`).
   - **`src/host/tmux.rs`**: Move `list_tmux_panes` and `normalize_key_for_tmux` from `src/comms/remote/ws_server.rs`.
   - **`src/tts/mod.rs`**: Extract a shared `voices.json` catalog helper backed by `VoicyConfig`, replacing `load_voices_json` / `parse_voices_text` in `src/comms/remote/ws_server.rs` and `get_voice_catalog_formatted` in `src/daemon.rs`.

2. **Split `src/comms/remote/` into focused files:**
   - `protocol.rs`: `ClientInMessage`, `DaemonOutMessage`, `default_true`, payload & snapshot JSON helpers (`payload_str`, `payload_u8`, `payload_bool`, `snapshot_json`).
   - `actions.rs`: `handle_client_message`, `dispatch_action`, `resolve_target`, `ipc`, `broadcast_targets`, `current_snapshot`, `dataset_flags_from_status` (or parse `STATUS_FULL` JSON directly).
   - `ws_server.rs`: `WsServer`, `SharedDaemonState`, WebSocket accept/client threads, `send_to_client`, `broadcast_msg`.
   - Update `src/comms/remote/mod.rs` to wire them and preserve public exports (`WsServer`, `SharedDaemonState`, `DaemonOutMessage`, etc.).

3. **Verify:** Run `cargo check`.

---

## Phase B — Fragment `src/daemon.rs` (1,487 lines) into `src/daemon/`

1. **Convert `src/daemon.rs` → `src/daemon/` directory module:**
   - `mod.rs`: `DaemonContext`, `load_daemon_config`, `initialize_tts`, `run_daemon` accept loop and dispatch.
   - `worker.rs`: `SttWorkerTask`, `RecordingState`, `WorkerState`, `start_stt_worker`, `transcribe_chunk`, `commit_session`, `start_recording`, `stop_recording`, `cancel_recording`, `resolve_recording_slot`.
   - `commands.rs`: `ParsedCommand`, `parse_command`, `get_daemon_status`, and `handle_target_command`, `handle_recording_command`, `handle_status_command`, `handle_client_command`, `handle_tts_command`, `handle_model_command`, `handle_dataset_command`.

2. **Verify:** Run `cargo check` and `cargo build`.

---

## Constraints

- Do not add `// INFO:` banners to newly created files unless instructed.
- Preserve existing `// <question>` / `// <c1:...>` tags in `daemon.rs` and `// <instruction>` tag in `src/config.rs`.
