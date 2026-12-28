# Voicy Performance & Flame Graph Plan

Scope: Profile and verify the pure adapter-only `voicy` runtime (post-Phase 7 cutover) across `voicy` core and each adapter binary individually.

## 1. Environment & Tooling

Already installed and verified on this host:
- `perf` 7.2.3-1 (`/usr/bin/perf`) — verified working with `perf record -e cycles -F 99 --call-graph dwarf` at `kernel.perf_event_paranoid = 2` and `kernel.kptr_restrict = 0`.
- `hotspot` (`/usr/bin/hotspot`) — GUI viewer for `perf.data` (interactive flame graph, caller/callee, top-down, bottom-up, timeline).
- `patchelf` (`/usr/bin/patchelf`) — used to patch `rpath` on installed binaries.

Optional tools (not currently installed):
- `cargo-flamegraph` / `inferno` (`cargo install flamegraph`) — standalone interactive SVGs viewable in a browser.
- `samply` (`cargo install samply`) — opens profiles in the Firefox Profiler UI.
- `heaptrack` — heap allocation flame graphs and leak tracking.
- `valgrind` (Massif/Callgrind) — deterministic heap/instruction profiling.

Kernel / symbol settings:
- User-space CPU flame graphs work as-is (`kernel.perf_event_paranoid = 2`).
- Lower to `1` or `-1` (`sudo sysctl kernel.perf_event_paranoid=1`) only if kernel frames are needed.
- `[profile.release]` in `Cargo.toml` currently has `opt-level = 3`, `lto = true`, `codegen-units = 1`, `panic = "abort"` without debug symbols. For symbolicated flame graphs with optimized codegen, add a separate profile (or pass Cargo env vars):
  ```toml
  [profile.profiling]
  inherits = "release"
  debug = "line-tables-only"
  ```
  (Use `debug = true` if full inline/source attribution is needed in `hotspot`; strip only the final non-profiling install if desired.)

## 2. Standard Capture Workflow

Output directory: `docs/perf/<timestamp>/` (keep `perf.data` out of git).

Attach to a running process (idle or under driven workload):
```bash
perf record -F 99 --call-graph dwarf,16384 -p <PID> -o docs/perf/<name>.perf.data -- sleep <secs>
```

Or launch directly:
```bash
perf record -F 99 --call-graph dwarf,16384 -o docs/perf/<name>.perf.data -- <bin> [args]
```

Inspect:
- GUI: `hotspot docs/perf/<name>.perf.data`
- CLI summary: `perf report --stdio --no-children -i docs/perf/<name>.perf.data | head -n 60`
- Optional collapsed stacks (when `inferno` is installed): `perf script -i docs/perf/<name>.perf.data | inferno-collapse-perf | inferno-flamegraph > docs/perf/<name>.svg`

For every scenario, record alongside the `perf.data` file:
- Wall latency (cold start, first byte/chunk, total request, IPC RTT)
- Process RSS (`VmRSS` / `VmHWM` from `/proc/<PID>/status`) at idle, loaded, suspended, and resumed
- CPU% (`utime + stime`), thread count, open FDs (`/proc/<PID>/fd`)
- Binary size (`ls -lh`) and shared library linkage (`ldd`)

## 3. Code Inspection & Profiling Matrix

### A. `voicy` Daemon Core (Pure Adapter-Only)
Verify before profiling:
- `ldd` shows zero links to `libsherpa-onnx-c-api.so`, `libonnxruntime.so`, or `ptts`/`xn`.
- Binary size dropped substantially from the pre-cutover debug build (205.5 MB).
- `voicy daemon` boots with primary `STT` + `TTS` adapters and serves `ADAPTER:LIST`, `STATUS_FULL`, `LIST_VOICES`, `MODEL`.

Scenarios & target symbols:
1. **Idle baseline (30 s)**
   - Inspect: `AdapterManager::start_idle_watchdog` / `tick_idle_timeouts` (`voicyCore/src/adapters/manager.rs:L169`, `L1068`), `ws_server` accept/broadcast loop, main Unix socket accept loop (`voicyCore/src/daemon/mod.rs`).
   - Watch for: busy-spin polling, excessive mutex lock traffic, idle wakeups > 1/s, lingering memory growth.
2. **IPC & Binary v1 Framing overhead**
   - Inspect: `write_frame` / `read_frame` / `pack_payload` / `unpack_payload` / `encode_audio_frame` / `decode_audio_frame` (`voicyProtocol/src/lib.rs`), `send_via_writer` / `spawn_reader_thread` / `write_planned` (`voicyCore/src/adapters/manager.rs:L358`, `L638`, `L1621`).
   - Watch for: lock contention on `writer` or `adapters` mutex, per-frame heap allocations, redundant copies.
3. **Audio capture, preprocessing, and playback**
   - Inspect: `AudioRecorder` (`voicyCore/src/stt/audio.rs:L21`), `process_audio` (`voicyCore/src/stt/preprocess.rs:L30`), `PipelineRouter::preprocess_audio` / `encode_f32_le` / `decode_pcm_mono` (`voicyCore/src/adapters/pipeline.rs:L139`, `L148`, `L438`), `PlaybackService` (`voicyCore/src/tts/playback.rs:L114`), `sink::pause_media` / `resume_media` (`voicyCore/src/host/sink.rs:L20`, `L96`), `sound::play_cue` (`voicyCore/src/utils/sound.rs:L117`).
   - Watch for: blocking calls holding locks, unnecessary sample format conversions, start-chime delay, playback stutter or underruns, `pause_media`/`resume_media` firing on empty audio.
4. **Recording & TTS concurrency / cancellation**
   - Inspect: `start_recording` / `stop_recording` / `cancel_recording` (`voicyCore/src/daemon/recording.rs:L40`, `L92`, `L124`), `SPEAK:` thread spawn (`voicyCore/src/daemon/mod.rs`), `cancel_stt` / `cancel_tts_current` / `cancel_tts_all` (`voicyCore/src/adapters/pipeline.rs:L771`, `L787`, `L803`), `handle_tts_command` (`voicyCore/src/daemon/handlers.rs`).
   - Watch for: daemon socket stalls during TTS synthesis, zombie threads after cancel, delayed `STOP_TTS` / `TTS_CLEAR_AND_STOP` response.

### B. `template` Adapter (Baseline IPC Floor)
Scenarios:
- `Init` -> `IDLE` cold start time and RSS floor.
- 100× `Ping`/`Pong` round-trip latency (p50/p95/p99) via both direct socket and `voicy test ping --name <id>`.
- `Suspend` -> `Resume` -> `Halt` cycle time and exit code.
Purpose: isolates `voicyProtocol` + `AdapterManager` overhead from model inference compute.

### C. `voicy_whisper_onnx_adapter` (Primary `STT`)
Verify before profiling:
- Installed binary has `rpath` resolving `libsherpa-onnx-c-api.so` and `libonnxruntime.so` via `$ORIGIN/../lib/voicy` without `LD_LIBRARY_PATH`.
Scenarios & target symbols:
1. **Cold `Init` & model load**: latency and peak RSS for `distil-small.en` (and `small.en`).
2. **Steady-state transcription** (real speech WAV from `test_wavs/` + 5 s silence):
   - Inspect: `decode_audio_frame` (`voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs:L478`), `resolve_model` (`L358`), sherpa-onnx/ONNX encoder vs decoder CPU share, thread count (`num_threads = 4`).
   - Record: Real-Time Factor (RTF = inference_time / audio_duration), CPU% across threads, IPC decode share vs ONNX compute share.
3. **Cancel & `Suspend`/`Resume` lifecycle**:
   - Record: RSS loaded vs suspended (verify model memory is actually released) vs reloaded, and recovery latency on next transcription.

### D. `voicy_phonon_tts_adapter` (Primary `TTS`)
Scenarios & target symbols:
1. **Cold `Init` & voice preload**: latency and peak RSS for `/mnt/sda4/models/phonon-31m-en`.
2. **Streaming synthesis** (short sentence + multi-sentence paragraph):
   - Inspect: `run_tts_stream` / `forward_tts_audio` / `apply_audio_postprocess` (`voicyCore/src/adapters/pipeline.rs:L820`, `L853`, `L885`), `PhononConfig` / `WorkerContext` (`voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`), `ptts` synthesis kernels vs PCM chunking/framing.
   - Record: TTFA (time to first audio chunk), total synthesis RTF, chunk inter-arrival jitter, bytes/chunks emitted.
3. **Missing-voice fallback & error policy**:
   - Send nonexistent voice under `fallback` (confirm single warning + default voice `"Alba"` audio) and under `error` (confirm clean error without hang/state corruption).
4. **Cancel & `Suspend`/`Resume` lifecycle**:
   - Verify immediate halt of in-flight stream, RSS drop on `Suspend`, clean reload on `Resume`.

### E. `voicy_edge_tts_adapter` (Non-Primary `OneShot` `TTS`)
Scenarios & target symbols:
1. **Full `OneShot` cycle** (spawn -> `edge-tts` -> `ffmpeg` MP3-to-PCM decode -> stream -> `Halt` -> reap):
   - Inspect: `WorkerContext`, `terminate_active_child` (`voicyAdapters/voicy_edge_tts_adapter/src/main.rs:L431`), `drain_reader_capped`, `PcmChunker`.
   - Record: spawn latency, network TTFA, `ffmpeg` decode CPU share, total duration, orphan/zombie check (`ps`/`/proc`) after `Halt`.
2. **Cancel mid-stream**:
   - Confirm both `edge-tts` and `ffmpeg` children are killed cleanly within timeout and no temp files/FDs leak.
3. **Missing-voice retry (`fallback`)**:
   - Confirm one-time retry with default voice `en-US-AvaNeural` succeeds cleanly.

### F. End-to-End Integrated Daemon Flows
1. `voicy speak` through primary `phonon_tts` (and `voicy test speak --adapter edge_tts --oneshot`).
2. `voicy tts --stop` and `voicy tts --queue-free` during active playback.
3. Recording start/stop/cancel while TTS is speaking (verify playback pauses/resumes without stalling).
4. `voicy adapter list`, `start`, `stop`, `reload` under load.

## 4. Hotspot Triage Thresholds

Flag for follow-up if observed:
- Idle `voicy` CPU > 1% or idle wakeups indicating polling loops.
- `template` `Ping`/`Pong` IPC p95 > 5 ms.
- Framing/IPC copy overhead > 5% of active STT/TTS CPU samples.
- `Suspend` failing to drop RSS noticeably on `whisper_onnx` or `phonon_tts`.
- Any orphan child process, leaked FD, or deadlocked socket after `Cancel` / `OneShot` `Halt`.
- `voicy` core binary still linking ONNX/sherpa/ptts libraries.
- `voicy_whisper_onnx_adapter` failing to launch without `LD_LIBRARY_PATH`.
