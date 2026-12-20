# Adapter Integration Review & Remaining Work

Date: 2026-12-20
Branch: `development` (Phases 0–6 committed: `38e1ef8`–`ef95773`)

## Status Summary

All core lifecycle, protocol, routing, and standalone adapter crates from [adapter_roadmap.md](./adapter_roadmap.md) are implemented and offline-checked:

- Phase 0 (`38e1ef8`): adapter manager, config, and daemon handler refactor.
- Phase 1 (`a598d9a`, fix `d7033d9`): `Dispatch` stage, `AdapterMode`, extended `adapters.toml` schema, full registry reload.
- Phase 2 (`e1b505c`, fix `f191cde`): binary v1 protocol framing, streaming responses, `Cancel` dropping queued requests.
- Phase 3A (`235f76c`): extracted `strip_markdown` and streaming `PlaybackService`.
- Phase 3B (`9761b3c`, fix `9ed740e`): `PipelineRouter`, daemon stage hooks, CLI flags, active-job TTS cancel, async `Dispatch`, empty-chunk guard.
- Phase 4 (`b0cd3ec`, fix `c3c6ff1`): `voicy_edge_tts_adapter` with streaming PCM, concurrent stderr draining, scoped cancel kill, guarded `Resume`.
- Phase 5 (`8cbfc9b`, fix `8ba431a`): `voicy_phonon_tts_adapter` with streaming PCM, multi-model config, worker-thread `Unload` on `Suspend`.
- Phase 6 (`ef95773`): `voicy_whisper_onnx_adapter` with multi-model config, `int8` discovery, `LoadKey`-scoped reload, `F32LE`/`I16LE` downmix, `16000 Hz` check, `Cancel` code `499`, and worker-thread `Unload` on `Suspend`.

## Seams Verified Clean

- **Wire protocol**: binary v1 magic/version/header/flags (`FLAG_STREAM_CHUNK`, `FLAG_STREAM_END`), `SampleFormat::F32LE`/`I16LE`, and `AudioFrame` match across `voicyProtocol`, `manager.rs`, `template`, and all 3 new adapters.
- **Socket & env**: `VOICY_ADAPTER_ID` and `voicyAdapter.sock` match across core and all 4 adapters (see minor note on empty `XDG_RUNTIME_DIR`).
- **Config -> `Init` JSON**: `AdapterEntry::to_spec()` (`settings`, `models`, `stage`, `mode`, `skip_stages`) matches what `edge_tts`, `phonon_tts`, and `whisper_onnx` parse (including `path`/`model_dir` aliases on both model-backed adapters).
- **Request metadata**: `build_speak_meta` (`voice`, `volume`, `model`, `options`) matches `edge_tts` (`voice`, `rate`, `options`) and `phonon_tts` (`voice`, `model`, `options`), with `volume` applied centrally in `PlaybackService`. `PipelineRouter::transcribe` sends `16000 Hz` mono `F32LE`, matching `whisper_onnx`.
- **Streaming & teardown**: `edge_tts`/`phonon_tts` emit aligned `F32LE` chunks + final `FLAG_STREAM_END` (empty or remainder); `forward_tts_audio` skips empty chunks; `PlaybackService` drains `sink.empty()` before signaling completion; `run_tts_stream` halts `OneShot` instances only after playback completes.
- **Cancellation & suspension**: `STOP_TTS`, `TTS_CLEAR_AND_STOP`, and `CANCEL` propagate to `manager.cancel_request` + `CoreMsg::Cancel` (`499`); `edge_tts` kills/reaps `edge-tts`/`ffmpeg` and cleans temp files on `Cancel`/`Halt`; `phonon_tts` and `whisper_onnx` unload models on the worker thread only when `state == SUSPEND`.

## Integration Bugs to Fix Before Build & Live Test

1. **Recording does not pause/resume adapter TTS when built-in Phonon is absent**
   - File: `voicyCore/src/daemon/recording.rs` (lines 55–57, 103–105, 136–138)
   - Issue: `start_recording`, `stop_recording`, and `cancel_recording` gate `pause_playback`/`resume_playback` on `tts_manager` (`Option<Arc<dyn TtsEngine>>`) instead of calling `ctx.playback` directly.
   - Impact: When built-in Phonon is disabled/missing (or removed in Phase 7), recording will not pause or resume adapter TTS playback (`edge_tts`, `phonon_tts`).
   - Fix: Pass `playback: &PlaybackService` (or call `ctx.playback.pause_playback()` / `resume_playback()` directly) in `recording.rs`.

2. **`SPEAK:` runs synchronously on the main daemon accept loop**
   - File: `voicyCore/src/daemon/mod.rs` (lines 321–326)
   - Issue: `handle_tts_command` runs inline on the socket accept thread (unlike `TEST:` and `ADAPTER:*`, which spawn threads).
   - Impact: `--oneshot` adapter spawn (up to 5s accept timeout) or a `TextPreprocess` adapter call blocks `STOP_TTS`, `CANCEL`, and `STATUS` on the control socket while waiting.
   - Fix: Dispatch `SPEAK:` handling to a worker thread (keeping `STOP_TTS`/`TTS_CLEAR_AND_STOP` fast and non-blocking).

3. **Media pause & start chime fire before first TTS audio chunk**
   - File: `voicyCore/src/tts/playback.rs` (lines 208–212)
   - Issue: `PlaybackJob::Stream` pauses media and plays `play_tts_start_sound()` upon dequeuing the job, before receiving the first non-empty `AudioChunk::Samples`.
   - Impact: If an adapter errors immediately or returns empty audio, media still briefly pauses and the start chime plays.
   - Fix: Defer `pause_media()` and `play_tts_start_sound()` for stream jobs until the first non-empty chunk arrives.

4. **Stage mismatch between `adapters.toml` and `Hello` goes unchecked**
   - Files: `voicyCore/src/adapters/manager.rs` (line 220), `voicyCore/src/adapters/adapter_config.rs` (lines 226–241)
   - Issue: `AdapterManager` stores the `stage` reported in `AdapterMsg::Hello` (`TTS`/`STT`), while `AdaptersConfig::validate()` deduplicates primaries by `entry.stage`.
   - Impact: Registering an adapter with `stage = "Test"` and `is_primary = false` works for explicit `--adapter` testing, but flipping `is_primary = true` without updating `entry.stage` allows duplicate primaries for the same runtime stage.
   - Fix: Warn or reject in `manager.rs` when `reported_stage != entry.stage` (or keep `entry.stage` authoritative for non-`Test` stages and document the rule).

5. **CLI gaps vs existing daemon handlers**
   - Files: `voicyCore/src/main.rs` (lines 37–87), `voicyCore/src/daemon/commands.rs` (lines 378–415)
   - `voicy test close` sends `TEST:CLOSE`, which `handle_test_command` does not handle (returns `"you good bro?"`).
   - `voicy adapter` only exposes `reload` and `reload-config`, not `list`, `start`, or `stop` (already implemented in `handle_adapter_command`).
   - `voicy test speak`, `voicy tts`, and `voicy speak` do not expose `--model` (already accepted by `handle_tts_command` and `PipelineRouter::speak`).
   - `TEST:PING` in `daemon/commands.rs` (lines 384–398) uses a hardcoded 10s timeout, which can trip during initial `Preload` of large Whisper/Phonon models.

6. **Queue bypass window before `StateChanged(BUSY)`**
   - Files: `voicyCore/src/adapters/manager.rs` (`plan_send_locked`, `handle_state_changed`)
   - Issue: After sending a request while `state == IDLE`, the manager stays `IDLE` until the adapter sends `StateChanged(BUSY)`. A concurrent second request can write directly to the socket instead of queuing in `handle.queue`. (Ordered FIFO worker channels in the 3 new adapters prevent execution overlap, so this is low-risk for now.)

## Minor / Deferred Notes

- `voicyCore/src/paths.rs` (lines 12–17): empty `XDG_RUNTIME_DIR=""` does not fall back to `/tmp` (all 3 new adapters handle empty strings by falling back to `/tmp`).
- `voicyAdapters/voicy_edge_tts_adapter/src/main.rs` (lines 1012–1017): `Suspend` uses `transition_adapter_parts` instead of `transition_if_state(IDLE, SUSPEND)` (safe because `can_transition_to` rejects `BUSY -> SUSPEND`, just inconsistent with `phonon_tts` and `whisper_onnx`).
- `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs` (lines 956–970): `Init` validation failure sends `Error { req_id: None }`, which `manager.rs` logs while leaving the adapter `IDLE` with empty config.
- `voicyCore/src/daemon/worker.rs` (lines 273–295): `MODEL:<name>` only reloads built-in `whisper.rs`, not a primary `whisper_onnx` adapter.
- `adapters.toml` paths (`bin_path`, `model_dir`, `path`, `edge_bin`) are passed verbatim with no `~/` expansion; use absolute paths.
- `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`: retains unused `active_req_id` and `ActiveRequestGuard`.

## Remaining Work Checklist

1. Fix the integration bugs listed above (items 1–5).
2. Build binaries (`cargo build --offline` for `voicy` and the 3 new adapters) and configure `adapters.toml` entries with absolute paths (`is_primary = false` initially for side-by-side testing).
3. Live end-to-end verification:
   - `voicy_edge_tts_adapter`: `voicy test speak "<text>" --adapter edge_tts --oneshot` — verify full playback drain, `Halt`, zero leftover `voicy_edge_tts_adapter`/`edge-tts`/`ffmpeg` processes, and mid-stream `Cancel` cleanup.
   - `voicy_phonon_tts_adapter`: side-by-side parity vs built-in `phonon.rs` — streaming latency, voice switching, `Suspend`/`Resume` RSS release, `Cancel`.
   - `voicy_whisper_onnx_adapter`: side-by-side parity vs built-in `whisper.rs` — accuracy, latency, multi-model switching, `Suspend`/`Resume` RSS release, crash auto-restart.
4. Phase 7 cutover & cleanup (after parity confirmed):
   - Flip default primary adapters (`STT`, `TTS`) in `adapters.toml`.
   - Remove `sherpa-rs` and `ptts` dependencies from `voicyCore/Cargo.toml` and delete legacy built-in engines.
   - Build invoker/UI surfaces on top of `PipelineRouter` (GUI overlay, TUI dashboard, web API/dashboard, external app bindings).
