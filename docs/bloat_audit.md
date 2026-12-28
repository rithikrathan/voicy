# Voicy Repository Logic & Feature Bloat Audit

- **Branch**: `feat/multi-adapters` (audited at `caa8a5a`)
- **Scope**: Full read-only audit of `voicyCore/`, `voicyProtocol/`, `voicyAdapters/` (all 19 directories: `template`, 8 original adapters, 10 newly added adapters), `voicyRemote/`, and root workspace manifests/scripts/docs.
- **Note on source changes**: Zero source files were modified.

---

## 1. Executive Summary & Quantified Baseline

### Headline Findings
1. **Six of the 10 newly added adapters are broken at the Unix socket layer**: five (`voicy_transcribe_cpp_adapter`, `voicy_zonos3_tts_adapter`, `voicy_sanotts_adapter`, `voicy_openai_compat_adapter`, `voicy_deepgram_adapter`) delete `voicyAdapter.sock` and bind as a `UnixListener` server instead of connecting as a client; a sixth (`voicy_supertonic_tts_adapter`) deletes `voicyAdapter.sock` immediately before calling `UnixStream::connect` on it.
2. **Severe concurrency/lifecycle bugs in newly added adapters**: `voicy_kokoro_tts_adapter` holds its socket mutex across blocking `recv_core_msg()` (deadlocking worker writes) AND holds its context mutex across blocking Python `read_frame()` (blocking `Cancel`/`Suspend`/`Halt`); `voicy_nano_edge_tts_adapter` and `voicy_vosk_stt_adapter` hold mutexes across blocking worker I/O; `voicy_sanotts_adapter`, `voicy_supertonic_tts_adapter`, `voicy_zonos3_tts_adapter`, and `voicy_deepgram_adapter` execute requests synchronously on the socket reader loop.
3. **Broken CLI / WS control surfaces left over from built-in STT/TTS removal**: `voicy target clear` sends `TARGET:CLR_PRIMARY` / `TARGET:CLR_SLOT`, which `commands.rs` does not handle (it literally sets the target to `"CLR_PRIMARY"` / `"CLR_SLOT"`); `ws_server/actions.rs` `list_models` and `set_model` parse removed string formats and always fail.
4. **High cross-crate logic duplication (~2,000+ removable lines)**: 10+ copies of `get_runtime_dir()`/`voicyAdapter.sock` bootstrap, 3 identical ~53-line adapter runtime/transition blocks (plus ~230+ lines/each of `run_worker`/`main` scaffolding across `edge_tts`, `phonon_tts`, `whisper_onnx`), 6 PCM decode/encode implementations, 3 PCM-to-WAV encoders, 2 WAV parsers, 2 multipart builders, 3 re-implementations of `AdapterState` transition validation, 4 Python worker framing loops (with mixed big- vs little-endian headers), 3 `tmux list-panes` implementations, and verbatim copy-pasted DSP/date/text helpers.
5. **Heavy repository & dependency hygiene bloat**: unused `jni` workspace dep, 5.0 MB orphaned `voicyCore/lib/libsherpa-onnx-c-api.so`, stale `README.md`/`CHANGELOG.md`/`AGENT.md`/`install.sh`, empty `voicyRemote/TODO.md` and `master_slave/mod.rs`, tracked `voicyRemote/tmp/` and `voicyRemote/docs_ignore/`, and duplicate 2,101-line `points.json`.

### Tracked File & Line Count Baseline (`git ls-files`, excluding locks & binaries)

| Area | Files | Lines | Notes |
|---|---:|---:|---|
| `voicyCore/` | 47 | 13,704 | `adapters/` (3,373), `comms/` (3,192), `daemon/` (1,766), `host/` (1,464), `stt/` (904), `main.rs` (803), `tts/` (713), `mcp/` (430), `utils/` (365), `assets/voices.json` (358), `config.rs` (221), `paths.rs` (96), `Cargo.toml` (19) |
| `voicyProtocol/` | 2 | 1,141 | Single `src/lib.rs` (1,134 lines incl. 346 lines of inline tests) |
| `voicyAdapters/` | 43 | 13,741 | 19 crate dirs: `template` (110), 8 original adapters (5,974), 10 new adapters (7,657 incl. 5 Python workers = 674 lines) |
| `voicyRemote/` | 46 | 13,183 | `src-tauri/gen/` (4,514), `public/points.json` (2,102), `src/components/` (1,792), `src/services/` (1,715), `src/App.tsx` (1,399), `docs_ignore/` (587), `src/types/` (344), `docs/` (211), misc config/css/md |
| `docs/` | 7 | 585 | Ignored by `.gitignore:7` (`/docs/`) yet force-tracked in git |
| Root files | 6 | 686 | `Cargo.toml`, `README.md`, `CHANGELOG.md`, `AGENT.md`, `install.sh`, `session.sh` |
| Binary/lock/other | 73 | — | Includes `voicyCore/lib/libsherpa-onnx-c-api.so` (5.0 MB), `Cargo.lock`, `pnpm-lock.yaml`, icons, `voicyRemote/tmp/` PNGs/SVGs |
| **Total tracked text** | **151** | **43,040** | 224 total `git ls-files` entries |

#### Per-Adapter Breakdown (`voicyAdapters/*`)

| Group | Crate | Total Lines (dir) | `main.rs` | `worker.py` | Socket Mode |
|---|---|---:|---:|---:|---|
| Template | `template` | 110 | 100 | — | `connect` |
| Original | `voicy_whisper_onnx_adapter` | 1,490 | 1,479 | — | `connect` |
| Original | `voicy_phonon_tts_adapter` | 1,441 | 1,430 | — | `connect` |
| Original | `voicy_edge_tts_adapter` | 1,325 | 1,315 | — | `connect` |
| Original | `voicy_audio_pre_adapter` | 492 | 483 | — | `connect` |
| Original | `voicy_audio_post_adapter` | 347 | 338 | — | `connect` |
| Original | `voicy_dispatch_adapter` | 336 | 327 | — | `connect` |
| Original | `voicy_text_pre_adapter` | 277 | 268 | — | `connect` |
| Original | `voicy_text_post_adapter` | 266 | 257 | — | `connect` |
| New | `voicy_openai_compat_adapter` | 1,375 | 1,364 | — | **`bind` (BROKEN)** |
| New | `voicy_deepgram_adapter` | 889 | 878 | — | **`bind` (BROKEN)** |
| New | `voicy_vosk_stt_adapter` | 807 | 674 | 123 | `connect` |
| New | `voicy_zonos3_tts_adapter` | 741 | 729 | — | **`bind` (BROKEN)** |
| New | `voicy_elevenlabs_adapter` | 693 | 682 | — | `connect` |
| New | `voicy_sanotts_adapter` | 679 | 521 | 148 | **`bind` (BROKEN)** |
| New | `voicy_kokoro_tts_adapter` | 670 | 520 | 140 | `connect` (deadlocks) |
| New | `voicy_nano_edge_tts_adapter` | 663 | 538 | 115 | `connect` (blocks cancel) |
| New | `voicy_supertonic_tts_adapter` | 648 | 490 | 148 | **`remove_file` + `connect` (BROKEN)** |
| New | `voicy_transcribe_cpp_adapter` | 492 | 474 | — | **`bind` (BROKEN)** |

### Compiler Warnings Baseline (`cargo check --all-targets`)

19 of 22 workspace crates checked directly (3 blocked by missing host system/download deps: `voicy` needs `alsa-sys`, `voicy_whisper_onnx_adapter` needs `sherpa-rs-sys` download, `voicyRemote/src-tauri` needs `glib-2.0`).

**9 distinct warnings observed** across checked crates (14 lines counting binary+test duplicates):

| Crate | File:Line | Warning |
|---|---|---|
| Workspace | `Cargo.toml:33` | `unused workspace dependency 'jni'` |
| `voicy_zonos3_tts_adapter` | `src/main.rs:291` | `unused_mut` on `stream` |
| `voicy_transcribe_cpp_adapter` | `src/main.rs:127` | `unreachable_patterns` (`_` after exhaustive `SampleFormat::{F32LE, I16LE}`) |
| `voicy_transcribe_cpp_adapter` | `src/main.rs:348` | `unused_variables` (`samples` unused when `--features native` is off) |
| `voicy_transcribe_cpp_adapter` | `src/main.rs:36-41` | `dead_code` (`WorkerCommand::{Init, Suspend, Halt, Cancel}` never constructed) |
| `voicy_nano_edge_tts_adapter` | `src/main.rs:2` | `unused_imports` (`std::fs`) |
| `voicy_nano_edge_tts_adapter` | `src/main.rs:12` | `unused_imports` (`recv_adapter_msg`, `send_core_msg`) |
| `voicy_kokoro_tts_adapter` | `src/main.rs:31` | `dead_code` (field `stderr_thread` never read) |
| `voicy_kokoro_tts_adapter` | `src/main.rs:278` | `unused_mut` on `stream` |

`voicy_protocol` and `voicy_phonon_tts_adapter` compile with **0 warnings**.

### Largest Files & Rust Functions

**Largest tracked source files** (excluding binaries, locks, and `points.json`):
1. `voicyCore/src/adapters/manager.rs` — 1,780 lines
2. `voicyRemote/src-tauri/gen/android/app/src/main/java/com/voicy/client/VoicyBridge.kt` — 1,767 lines
3. `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs` — 1,479 lines
4. `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs` — 1,430 lines
5. `voicyRemote/src/App.tsx` — 1,399 lines
6. `voicyAdapters/voicy_openai_compat_adapter/src/main.rs` — 1,364 lines
7. `voicyCore/src/comms/remote/ws_server/dataset.rs` — 1,334 lines
8. `voicyAdapters/voicy_edge_tts_adapter/src/main.rs` — 1,315 lines
9. `voicyRemote/src/services/DaemonClient.ts` — 1,139 lines
10. `voicyProtocol/src/lib.rs` — 1,133 lines
11. `voicyCore/src/adapters/pipeline.rs` — 1,102 lines

**Largest Rust functions** (by brace span):
- `voicyAdapters/voicy_deepgram_adapter/src/main.rs:207-668` — `fn main` (**462 lines**)
- `voicyCore/src/comms/remote/ws_server/messages.rs:47-399` — `fn handle_client_message` (353 lines)
- `voicyCore/src/main.rs:237-569` — `fn main` (333 lines)
- `voicyAdapters/voicy_supertonic_tts_adapter/src/main.rs:137-468` — `fn main` (332 lines)
- `voicyAdapters/voicy_nano_edge_tts_adapter/src/main.rs:126-446` — `fn main` (321 lines)
- `voicyCore/src/tts/playback.rs:119-431` — `fn new` (313 lines)
- `voicyAdapters/voicy_sanotts_adapter/src/main.rs:197-507` — `fn main` (311 lines)
- `voicyAdapters/voicy_vosk_stt_adapter/src/main.rs:306-588` — `fn main` (283 lines)
- `voicyAdapters/voicy_transcribe_cpp_adapter/src/main.rs:151-431` — `fn main` (281 lines)
- `voicyCore/src/daemon/mod.rs:67-331` — `fn run_daemon` (265 lines)
- `voicyAdapters/voicy_openai_compat_adapter/src/main.rs:558-804` — `fn worker_loop` (247 lines)
- `voicyCore/src/stt/audio.rs:54-285` — `fn start_streaming` (232 lines)
- `voicyAdapters/voicy_kokoro_tts_adapter/src/main.rs:263-491` — `fn main` (229 lines)

---

## 2. Logic Bloat & Duplication

Estimated total removable duplication across `voicyCore/` + `voicyAdapters/` if consolidated into shared helpers (e.g., `voicyProtocol` submodules or a small `voicy_adapter_sdk` crate): **~1,900–2,400 lines**.

### 2.1 Adapter Socket Bootstrap, `get_runtime_dir()`, and `VOICY_ADAPTER_ID` (~200–280 removable lines)
Every single one of the 19 crates under `voicyAdapters/` reimplements runtime directory resolution, `voicyAdapter.sock` path construction, `VOICY_ADAPTER_ID` lookup, stream cloning, `Hello`, and initial `LAZY -> IDLE` transition.
- `fn get_runtime_dir()` duplicated in **9** files (plus `voicyCore/src/paths.rs:13-20` = **10 copies**):
  - `voicyAdapters/template/src/main.rs:19-25` (bug: doesn't check `.trim().is_empty()`)
  - `voicyAdapters/voicy_audio_post_adapter/src/main.rs:144-151`
  - `voicyAdapters/voicy_audio_pre_adapter/src/main.rs:278-285`
  - `voicyAdapters/voicy_dispatch_adapter/src/main.rs:55-62`
  - `voicyAdapters/voicy_edge_tts_adapter/src/main.rs:33-39`
  - `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs:36-42`
  - `voicyAdapters/voicy_text_post_adapter/src/main.rs:104-111`
  - `voicyAdapters/voicy_text_pre_adapter/src/main.rs:112-119`
  - `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs:32-38`
- Inline `XDG_RUNTIME_DIR` + `voicyAdapter.sock` parsing duplicated in **all 10** new adapters:
  - `deepgram:220-223`, `elevenlabs:241-244`, `kokoro:267-273`, `nano_edge:130-133`, `openai_compat:352-357`, `sanotts:201-209`, `supertonic:138-143`, `transcribe_cpp:156-163`, `vosk:310-324` (redundant double empty check!), `zonos3:275-280`.
- **Shared helper opportunity**: `voicy_protocol::runtime::connect_adapter(default_id, stage)` could replace ~15–25 lines per adapter AND structurally prevent the `UnixListener::bind` / `remove_file` bugs.

### 2.2 Heavy Adapter Worker Runtime Framework (~650–800 removable lines)
The 3 largest original adapters share nearly identical runtime scaffolding:
- `voicyAdapters/voicy_edge_tts_adapter/src/main.rs`: `lock` (L27), `send_adapter` (L361), `transition_if_state` (L366), `transition_adapter_parts` (L381), `transition_busy` (L395), `check_interrupt` (L414), `send_request_error` (L843), `run_worker` (L856), `main` (L943), plus `ActiveRequestGuard` (L292), `PcmChunker` (L245), `Interrupt`/`TaskOutcome` (L327-348).
- `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs`: `lock` (L30), `send_adapter` (L481), `transition_if_state` (L486), `transition_adapter_parts` (L501), `transition_busy` (L515), `check_interrupt` (L534), `send_request_error` (L806), `run_worker` (L862), `main` (L958), plus `ActiveRequestGuard` (L426), `PcmChunker` (L379), `Interrupt`/`TaskOutcome` (L459-480).
- `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs`: `lock` (L26), `send_adapter` (L581), `transition_if_state` (L586), `transition_adapter_parts` (L601), `transition_busy` (L615), `check_interrupt` (L634), `send_request_error` (L745), `run_worker` (L798), `main` (L895), plus `Interrupt`/`TaskOutcome` (L559-580).
- **Also**: `AdapterState::can_transition_to`/`try_transition` (already in `voicyProtocol/src/lib.rs:46-70`) is reimplemented verbatim in 3 new adapters:
  - `voicyAdapters/voicy_deepgram_adapter/src/main.rs:181-205`
  - `voicyAdapters/voicy_elevenlabs_adapter/src/main.rs:173-198` (divergently allows self-transitions via `_ => self.state == new_state`)
  - `voicyAdapters/voicy_nano_edge_tts_adapter/src/main.rs:73-104`

### 2.3 Audio PCM & WAV Encoding/Decoding (~380–450 removable lines)
- **PCM decode/encode duplicated 6 times** with subtle behavioral differences (channel-0/zero-channel validation, trailing bytes, clamping):
  - `voicyCore/src/adapters/pipeline.rs:139-193` (`encode_f32_le`, `decode_pcm_mono`)
  - `voicyAdapters/voicy_audio_pre_adapter/src/main.rs:232-276` (`decode_pcm`, `encode_pcm`)
  - `voicyAdapters/voicy_audio_post_adapter/src/main.rs:43-71` (`decode_pcm`, `encode_f32_pcm`)
  - `voicyAdapters/voicy_whisper_onnx_adapter/src/main.rs:478-525` (`decode_audio_frame`)
  - `voicyAdapters/voicy_transcribe_cpp_adapter/src/main.rs:94-149` (`convert_audio_to_f32_mono` + `downmix_and_mono`)
  - `voicyAdapters/voicy_vosk_stt_adapter/src/main.rs:193-257` (`convert_audio_to_mono_i16le` — silently clamps `channels=0` via `.max(1)`)
- **PCM-to-WAV encoder duplicated 3 times** (~65 lines each ≈ 130 removable lines):
  - `voicyAdapters/voicy_openai_compat_adapter/src/main.rs:139-204` (`audio_frame_to_wav`)
  - `voicyAdapters/voicy_deepgram_adapter/src/main.rs:91-154` (`convert_audio_to_wav`)
  - `voicyAdapters/voicy_elevenlabs_adapter/src/main.rs:88-158` (`convert_audio_to_wav`)
  - Plus `voicyCore/src/host/output.rs:196-213` converts f32->i16 and delegates to `host/wav_meta.rs`.
- **WAV parser duplicated 2 times** (~45 removable lines; plus `voicyCore/src/host/wav_meta.rs:195-349` already has a full validator):
  - `voicyAdapters/voicy_openai_compat_adapter/src/main.rs:214-274` (`parse_wav`)
  - `voicyAdapters/voicy_zonos3_tts_adapter/src/main.rs:242-272` (`parse_wav_pcm`, ignores `bits_per_sample` and odd chunk padding)
- **Multipart `form-data` builder duplicated 2 times** (~30 removable lines):
  - `voicyAdapters/voicy_openai_compat_adapter/src/main.rs:277-307` (`build_multipart_body`)
  - `voicyAdapters/voicy_elevenlabs_adapter/src/main.rs:594-615` (hardcoded static boundary string)
- **`PcmChunker` duplicated 2 times**:
  - `voicyAdapters/voicy_edge_tts_adapter/src/main.rs:245-279` (byte-based)
  - `voicyAdapters/voicy_phonon_tts_adapter/src/main.rs:379-406` (f32-sample-based)

### 2.4 Python Worker Framing & Subprocess Loop (~160–220 removable lines)
Four TTS Python workers duplicate the exact same JSON-lines-in / `tag(1B) + len(4B) + payload` out protocol, **with incompatible endianness**:
- `voicyAdapters/voicy_kokoro_tts_adapter/python/worker.py:8-13` — **big-endian `>I`** (Rust side `src/main.rs:105` matches `from_be_bytes`)
- `voicyAdapters/voicy_nano_edge_tts_adapter/python/worker.py:13-17` — little-endian `<I`
- `voicyAdapters/voicy_sanotts_adapter/python/worker.py:23-30` — little-endian `<I`
- `voicyAdapters/voicy_supertonic_tts_adapter/python/worker.py:15-30,132-143` — little-endian `<I` (inlines frame writes again at L132-143 instead of calling `send_json`)
- Meanwhile `voicyAdapters/voicy_vosk_stt_adapter/python/worker.py:23-120` uses JSON-lines + raw stdin byte count.
- **Rust side** also duplicates `read_frame()` / `PythonWorker` spawn+kill+send_cmd logic 5 times across `kokoro:34-127`, `nano_edge:17-64`, `sanotts:38-177`, `supertonic:15-135`, and `vosk:41-94`. `kokoro` even adds unnecessary `unsafe fn libc_dup` (`src/main.rs:48-62, 118-127`) when `ChildStdin`/`ChildStdout` already implement `Read`/`Write`.

### 2.5 Duplication Inside `voicyCore/` (~350–450 removable lines)
- **Built-in STT/TTS preprocessor logic duplicated in utility adapters**:
  - `voicyCore/src/stt/preprocess.rs:30-192` ↔ `voicyAdapters/voicy_audio_pre_adapter/src/main.rs:86-230` (near-verbatim!)
  - `voicyCore/src/tts/preprocess.rs:3-54` ↔ `voicyAdapters/voicy_text_pre_adapter/src/main.rs:39-110`
  - `voicyCore/src/stt/postprocess.rs:72-145` ↔ `voicyAdapters/voicy_text_post_adapter/src/main.rs:42-102` (identical `strip_prefix` + `exact`/`starts_with`/`btw` logic)
- **DSP filters & resampler duplicated inside `stt/audio.rs`**:
  - `start_streaming` (`stt/audio.rs:86-142`) duplicates `resample_to_16k` (`stt/audio.rs:460-487`).
  - `start_streaming` (`stt/audio.rs:116-125, 160-165`), `calibrate_ambient_threshold` (`stt/audio.rs:417-438`), and `stt/preprocess.rs:64-84, 181-192` all reimplement the 80 Hz high-pass + 0.97 pre-emphasis filters.
  - 3-format `cpal` F32/I16/U16 input stream builder duplicated between `start_streaming` (`stt/audio.rs:231-280`) and `calibrate_ambient_threshold` (`stt/audio.rs:355-399`).
- **Stream collection & adapter management duplication**:
  - `voicyCore/src/adapters/pipeline.rs:247-303` (`collect_text_stream`), `pipeline.rs:325-381` (`collect_audio_stream`), and `pipeline.rs:508-559` (`transcribe` loop) repeat the same deadline/timeout/cancel/match boilerplate (~110 removable lines).
  - `voicyCore/src/adapters/manager.rs:1357-1402` (`request_oneshot_stream`) and `manager.rs:1407-1462` (`request_oneshot_with_halt_after`) duplicate the 24-line spawn-oneshot block (L1365-1388 vs L1415-1438).
  - `manager.rs:843-864` (`send_request_to_id`) and `pipeline.rs:383-396` (`request_json_adapter`) are identical wrappers.
  - `manager.rs:1184-1187` (`spawn_by_name`) and `manager.rs:1231-1235` (`ensure_running`) are identical (`spawn_by_name_locked` already trims `name` at L1190).
  - `manager.rs:939-953` (`reload_adapter`) and `manager.rs:956-969` (`reload_adapter_with_spec`) duplicate halt+spawn.
- **Host/WS/MCP utility duplication**:
  - `voicyCore/src/utils/logger.rs:79-111` and `voicyCore/src/comms/remote/ws_server/dataset.rs:165-189` copy-paste Howard Hinnant's `civil_from_days` UTC formatter verbatim.
  - `tmux list-panes -a -F` implemented **3 times**: `ws_server/panes.rs:5-42`, `ws_server/panes.rs:63-101`, `mcp/tools.rs:251-293` (plus `host/tmux.rs:27-67`).
  - `desktop_display_env` (`ws_server/keys.rs:23-45`) duplicates `get_wayland_display` + `apply_display_env` (`host/output.rs:32-62`).
  - `normalize_key_for_tmux` (`ws_server/keys.rs:4-21`) duplicates `host/tmux.rs:132-145`.
  - `parse_voices_text` (`ws_server/actions.rs:64-82`) and `parse_voices` (`mcp/tools.rs:166-180`) both re-parse human-readable `LIST_VOICES` text output.
  - `clear`/`null`/`none` normalization duplicated across `main.rs:421-425`, `ws_server/protocol.rs:195-205`, `mcp/tools.rs:244-249`; `resolve_target` duplicated across `main.rs:412-430` and `mcp/tools.rs:230-242` (`mcp` accepts `"this"`, CLI does not).
  - `daemon/commands.rs:312-322` (`STATUS_FULL`) duplicates `get_daemon_status()` (`commands.rs:261-294`) and drops `client_listening`/`client_transmitting`.
  - `daemon/handlers.rs:329-364` (`get_voice_catalog_formatted`) bypasses `paths::get_voices_json_paths()` (ignoring `XDG_DATA_HOME`), whereas `ws_server/actions.rs:42-62` uses `paths::get_voices_json_paths()`.
  - `tts/playback.rs:278-285, 341-348, 390-397` repeat the exact pause/resume/cancel polling snippet 3 times.
  - `utils/sound.rs:36-41, 78-83` duplicate `SoundCue -> filename` mapping.
  - `utils/prompts.rs:16-23` duplicates `stt/postprocess.rs:99, 133-145` prefix stripping (and lacks word-boundary checking, turning `"btwfoo"` into `"/btw foo"`).
  - `host/output.rs:258-296` has telescoping wrappers `deliver_text` (unused!) and `deliver_text_with_mode` around `deliver_text_with_options`.

### 2.6 `voicyProtocol` Missing Shared Helpers
`voicyProtocol/src/lib.rs` (1,134 lines) is clean (0 warnings) and well-tested, but only provides wire framing and `Adapter::transition`. Missing tiny helpers that forced 19x duplication across adapters:
- `get_runtime_dir()` / `default_adapter_socket_path()` / `connect_adapter(default_id, stage)`
- `encode_f32_le` / `decode_pcm_mono` / `decode_pcm_i16le` (or behind an optional `audio` feature/module)
- Note: `Adapter::transition` (`voicyProtocol/src/lib.rs:214-222`) swallows invalid-transition errors via `eprintln!` and returns `Ok(())`, which encourages adapters to bypass it.

---

## 3. Feature Bloat & Redundant Surfaces

### 3.1 Dead / Legacy Dependencies
- `Cargo.toml:33`: `jni = "0.21"` — **unused workspace dependency** (explicit Cargo warning; removed from Android per `voicyRemote/DAEMON_PARITY.md:11`).
- `voicyCore/Cargo.toml:19`: `sha2 = "0.10.9"` — violates `AGENT.md:80` (workspace-only dependencies rule; should live in root `[workspace.dependencies]`).
- `voicyCore/lib/libsherpa-onnx-c-api.so`: **5.0 MB orphaned native binary** committed to git. Nothing in `voicyCore/` links or loads it after STT moved to `voicy_whisper_onnx_adapter`.

### 3.2 Legacy Built-in STT/TTS Remnants & Unused Config Fields
- `voicyCore/src/config.rs`:
  - `ModelProfile` (L10-36), `VoicyConfig::models` (L127), `VoicyConfig::active_model` (L126), `get_active_model_profile()` (L216-220) — **completely unused** (only `main.rs` used to read them before adapter-only mode).
  - `SoundSettings {}` (L99-101, L131) — **empty struct**.
  - `TtsSettings` (L105-121, L132) — `engine`, `enabled`, `model_dir` are dead; only `default_voice` is still emitted in `STATUS_FULL` (`daemon/commands.rs:347`).
  - `share_voices_json_path` / `local_voices_json_path` (L137-153) duplicate `paths::get_voices_json_paths()` (`paths.rs:79-86`).
- `voicyCore/src/main.rs`:
  - `daemon --model-dir` (L80-82, `daemon/mod.rs:54-59`) — no-op flag that only logs a warning.
  - `voicy model [name]` (L225-228, `daemon/handlers.rs:204-212`) — `MODEL:<name>` is a dead stub that only returns an error.
  - `voicy list-voices` (L211, `daemon/handlers.rs:329-364`) — reads static `voicyCore/assets/voices.json` (89 legacy Phonon/PocketTTS voices), NOT active TTS adapter voices.
- `voicyCore/src/daemon/commands.rs:444-447`: `TEST:CLOSE` (CLI `voicy test close`) only prints and replies `closing\n`; it does not close anything.
- `voicyCore/src/comms/rain.rs` + `main.rs:152-154, 374-382` + `commands.rs:72-86` + `ipc.rs:121-123` + `paths.rs:3, 22-24`: **RAIN legacy stub** — comment at `main.rs:375` explicitly states `--rain only emits "hala rain!" and is slated for future removal`.
- `voicyCore/src/comms/master_slave/mod.rs`: 0-byte empty module exported from `comms/mod.rs:7`.
- `voicyCore/src/adapters/interface.rs`: 11-line re-export barrel used only in `daemon/mod.rs:7` and `daemon/commands.rs:5` (other modules import `manager::*` and `voicy_protocol::*` directly).
- `voicyCore/src/tts/playback.rs`: `PlaybackJob::Buffer` (L19-24, L221-287), `enqueue_pcm` (L441-448), `cancel_job` (L539-546), `cancelled_before_id` (L560-562) are **unused** after TTS switched to `StreamPlaybackHandle`.

### 3.3 Unused Public/Internal Functions in `voicyCore/`
Verified via repo-wide `rg` under `voicyCore/src/`:
- `paths.rs:38` `get_target_file_path()` (alias of `get_runtime_target_file_path`)
- `paths.rs:8` `DEFAULT_RULES_FILENAME` vs `stt/postprocess.rs:9` `RULES_CONFIG_FILENAME` (duplicate constant)
- `comms/ipc.rs:66` `cleanup_socket`
- `host/target.rs:91, 96` `clear_slot`, `clear_primary`
- `host/tmux.rs:7, 85` `is_tmux_running`, `is_pane_alive`
- `host/output.rs:258` `deliver_text`
- `stt/audio.rs:325` `get_silence_threshold`
- `adapters/manager.rs`: `send_to_stage` (L667), `request_json_stream` (L774), `send_request_to_stage` (L867), `suspend` (L929), `resume` (L934), `request_oneshot` (L1327), plus unused `halt_after` parameter in `request_oneshot_stream` (`let _ = halt_after;` at L1364).

### 3.4 Duplicate / Overlapping CLI, IPC, and Adapter Surfaces
- **CLI TTS aliases**: `voicy tts <text>`, `voicy speak <text>`, `voicy tts --stop`, `voicy stop-tts`, `voicy tts --queue-free`, and `voicy test speak <text>` (`main.rs:43-58, 168-209`).
- **CLI Adapter subcommand collision**: `voicy adapter list` hits `None if name == "list"` (`main.rs:306`) while `AdapterAction::List` (`main.rs:66, 282`) requires `voicy adapter <dummy-name> list`; `reload-config` is likewise hacked onto positional `name` (`main.rs:301`).
- **WS action aliases**: `ws_server/actions.rs:101, 105, 122` accept 3–4 aliases per action (`stop_tts|stop-tts|tts_stop`, `queue_free|queue-free|tts_clear|clear_tts`, `status|status_full`).
- **Overlapping adapter stage surfaces**:
  - `voicy_text_pre_adapter` (deterministic markdown stripper) and `voicy_text_post_adapter` (deterministic rule engine) duplicate `voicyCore`'s built-in `tts::preprocess` / `stt::postprocess`, AND overlap in stage role with `voicy_openai_compat_adapter` (LLM chat completion for `TextPreprocess`/`TextPostprocess`).
  - `voicy_nano_edge_tts_adapter` and `voicy_sanotts_adapter` and `voicy_supertonic_tts_adapter` all wrap speculative Python package APIs (`onnx_tts`/`nano_tts`, `sanotts.load|TTS`/`stream|synthesize_stream|synth`, `supertonic.TTS`) with identical boilerplate.
  - `voicyRemote/src/components/SilkBackground.tsx` (127 lines) is **completely unused** (only self-reference).
  - `voicyRemote/src/types/voicy.ts:23-28, 42` defines `DaemonMemoryUsage`, which the daemon never emits.
  - `voicyRemote/src/types/voicy.ts` manually mirrors `voicyCore/src/comms/remote/ws_server/protocol.rs` with zero codegen and partial drift (`list_models`, `set_model`, `list_voices`, `dataset_*` exist in Rust `actions.rs` but were removed from `voicyRemote`'s `DaemonAction` union at `voicy.ts:175-186`).

---

## 4. Correctness & Lifecycle Bugs Found During Audit

> [!CAUTION]
> Several bugs below completely prevent newly added adapters and core CLI commands from working.

### Critical Bugs
1. **Six of 10 new adapters break `voicyAdapter.sock` ownership** (Core owns and listens on `voicyAdapter.sock`; adapters must `UnixStream::connect`):
   - `voicyAdapters/voicy_transcribe_cpp_adapter/src/main.rs:166-174, 213` — deletes `voicyAdapter.sock`, binds `UnixListener`, waits in `accept()`.
   - `voicyAdapters/voicy_zonos3_tts_adapter/src/main.rs:285-291` — deletes `voicyAdapter.sock`, binds `UnixListener`, waits in `accept()`.
   - `voicyAdapters/voicy_sanotts_adapter/src/main.rs:211-216` — deletes `voicyAdapter.sock`, binds `UnixListener`, loops on `incoming()`.
   - `voicyAdapters/voicy_openai_compat_adapter/src/main.rs:359-368` — deletes `voicyAdapter.sock`, binds `UnixListener`, loops on `incoming()`.
   - `voicyAdapters/voicy_deepgram_adapter/src/main.rs:225-232` — deletes `voicyAdapter.sock`, binds `UnixListener`, loops on `incoming()`.
   - `voicyAdapters/voicy_supertonic_tts_adapter/src/main.rs:148-151` — **deletes `voicyAdapter.sock` immediately before calling `UnixStream::connect` on it**.
2. **`voicy_kokoro_tts_adapter` deadlocks on its socket mutex AND blocks Cancel/Suspend/Halt**:
   - **Socket deadlock**: `src/main.rs:306-316` holds `state.lock()` across blocking `recv_core_msg(stream_ref)`. Worker thread (`L435, L459, L473, L481`) needs `state_clone.lock()` to send `ResponseAudio`, `Error`, and `StateChanged(IDLE)`. No response can ever be sent until Core sends another message.
   - **Context contention**: `src/main.rs:402` holds `context_clone.lock()` across blocking `worker.read_frame()` (`L424`), blocking `Cancel` (`L367`), `Suspend` (`L344`), and `Halt` (`L357`) until synthesis finishes.
   - **Double error/IDLE on Cancel**: `Cancel` (`L371-377`) sends `Error(499)` + `IDLE` and kills the worker; when the worker unblocks it emits a second `Error` + `IDLE` (`L474-483`).
3. **`voicy target clear [slot]` is broken**:
   - `voicyCore/src/main.rs:392-397` sends `TARGET:CLR_SLOT:SLOT:<s>` and `TARGET:CLR_PRIMARY`.
   - `voicyCore/src/daemon/commands.rs:88-175` only handles `TARGET:RAIN`, `TARGET:CLR_ALL`, and `TARGET:LIST`. Everything else is parsed as a target string — so `voicy target clear` sets primary target to `"CLR_PRIMARY"` and `voicy target clear 2` sets slot 2 to `"CLR_SLOT"`.
4. **`voicy_transcribe_cpp_adapter` won't compile with `--features native` and has dead/broken logic**:
   - `src/main.rs:389`: passes `meta: std::collections::HashMap::new()` (protocol expects `Option<serde_json::Value>`), and `flags: 0` instead of `FLAG_STREAM_END`.
   - `src/main.rs:177-209`: dead worker thread (`_tx` never sent to) holding a separate unused `WorkerState`.
   - `src/main.rs:247-259`: `Suspend` emits `SUSPEND` and immediately transitions back to `IDLE` (never actually suspends).
   - `src/main.rs:326`: `config_model_path_from_meta(&serde_json::json!({}), model_name)` passes an empty JSON object, so model overrides never work.
5. **`voicy_deepgram_adapter` truncates TTS streaming on short TCP reads**:
   - `src/main.rs:592`: `let is_last = n < chunk_buf.len() && carry.is_none();` prematurely emits `FLAG_STREAM_END` on any mid-stream partial read < 8192 bytes.

### High-Severity Lifecycle & Concurrency Bugs
6. **Mutexes held across blocking I/O / synchronous request execution (defeats `Cancel`/`Suspend`/`Halt`)**:
   - `voicy_nano_edge_tts_adapter/src/main.rs:316-421` — holds `state_arc` mutex across worker spawn, load, and blocking `read_frame()` loop; blocks `Cancel`/`Suspend`/`Halt` (`L187, L201, L210`).
   - `voicy_vosk_stt_adapter/src/main.rs:519-526` — holds `manager` mutex across blocking `worker.send_command`; blocks `Cancel` (`L420`), `Suspend` (`L398`), `Halt` (`L412`).
   - `voicy_openai_compat_adapter/src/main.rs:522, 558-804` — sends `WorkerCommand::Cancel` into the same single-threaded worker channel running the blocking HTTP request; also transitions `BUSY -> SUSPEND` (`L479-485`), invalid per `voicy_protocol`.
   - `voicy_sanotts_adapter/src/main.rs:416-488`, `voicy_supertonic_tts_adapter/src/main.rs:260-440`, `voicy_zonos3_tts_adapter/src/main.rs:388-425`, `voicy_deepgram_adapter/src/main.rs:281-666` — run requests synchronously on the socket reader thread, making `Cancel`/`Suspend`/`Halt`/`Ping` completely unreachable during synthesis/transcription.
7. **WebSocket `list_models` / `set_model` silently broken** *(in `ws_server/`, note `AGENT.md:72`)*:
   - `voicyCore/src/comms/remote/ws_server/actions.rs:228-230` parses `"Active STT model:"` / `"Available models:"`, whereas `daemon/handlers.rs:191` emits `"Active primary STT adapter:"` / `"Registered STT adapters:"`.
   - `actions.rs:252` checks `trimmed.starts_with("Successfully switched")`, so `set_model` always returns `false`.
8. **Silent hangs / infinite error loops on socket/worker errors**:
   - `voicy_nano_edge_tts_adapter/src/main.rs:414-416` and `voicy_deepgram_adapter/src/main.rs:578` break silently on read error without sending `Error` or `FLAG_STREAM_END`.
   - `template:49-52`, `voicy_audio_pre_adapter:313-316`, `voicy_audio_post_adapter:177-180`, `voicy_dispatch_adapter:142-145`, `voicy_text_post_adapter:138-141`, `voicy_edge_tts_adapter:995-997`, `voicy_whisper_onnx_adapter:945-948` log and `continue` on `recv_core_msg` `Err`, risking tight spin loops on corrupted streams.
9. **Pending map leaks in `voicyCore/src/adapters/pipeline.rs`**:
   - `collect_text_stream` (`L260, L295`), `collect_audio_stream` (`L339, L373`), and `transcribe` (`L510, L515`) call `cancel_request` on timeout/cancel without calling `remove_pending` (unlike `manager.rs:812, 825, 832`).
   - `manager.rs:495`: if draining a queued message after `IDLE` fails to write, the pending waiter is never failed (hangs until timeout).
10. **Other notable bugs / gaps**:
    - `voicy_supertonic_tts_adapter/src/main.rs:296-304` hardcodes `voice="M1", lang="en", speed=1.05, steps=5`, ignoring `settings` and `meta`, and sends `{"cmd": "load"}` before every single request (`L276-280`).
    - `voicy_nano_edge_tts_adapter/src/main.rs:230-232` silently drops `python_bin` (`let _ = v;`) and `L349-355` hardcodes `speed: 1.0`.
    - `voicy_nano_edge_tts_adapter:182`, `voicy_supertonic_tts_adapter:202`, `voicy_elevenlabs_adapter:274` return hardcoded `Pong` names instead of `adapter_id`.
    - `voicy_sanotts_adapter:113, 448` and `voicy_supertonic_tts_adapter:343, 397-399` emit audio chunks with hardcoded `24000` Hz and only read the actual `sample_rate` from the `E` frame afterward.
    - `voicy_openai_compat_adapter/src/main.rs:1012-1015` assumes the full WAV header fits in a single `read()` of 1024 bytes.
    - `voicy_elevenlabs_adapter/src/main.rs:291-303` emits `Error(499)` + `IDLE` on `Cancel`, and the worker emits a second `IDLE` + `Error`/`ResponseText` (`L339-345, L377-395`).
    - `voicy_zonos3_tts_adapter/src/main.rs:311-315` checks `config.preload` immediately after `from_settings(&Value::Null, ...)`, which is always `false`.
    - `voicy_vosk_stt_adapter/src/main.rs:533-572` forces `IDLE` even if `Suspend` ran during transcription.
    - `voicyCore/src/stt/audio.rs:287-300` accumulates the entire recording in `raw_session_buffer`, which `daemon/recording.rs:101` discards (`let _samples = recorder.stop();`). `audio.rs:359` also locks a `Mutex` inside a real-time `cpal` callback.
    - `voicyCore/src/daemon/handlers.rs:64-90`: malformed JSON passed to `SPEAK:` is silently spoken verbatim as raw text.
    - `voicyCore/src/daemon/commands.rs:384-393` mutates `ctx.voicy_cfg.audio.silence_threshold` AND separately reloads `VoicyConfig::load()` from disk before saving.
    - `voicyCore/src/daemon/commands.rs:83` returns invalid JSON `{"hala rain!"}` and `L77` uses blocking `send_command` (30s timeout) instead of `message_rain`.
    - `voicyCore/src/daemon/commands.rs:418-592`, `manager.rs`, `pipeline.rs`, and `adapter_config.rs` use `println!` instead of `crate::log_*!`, so `voicy log` misses all adapter/pipeline events.
    - `voicyCore/src/host/output.rs:358-362`: desktop dictation fallback skips `postprocess::post_process` when tmux delivery fails.
    - `voicyCore/src/tts/playback.rs:501`: `stopped_job_id` only stores one `u64`, so back-to-back `stop_current()` calls can overwrite the earlier stop.
    - `voicyCore/src/mcp/mod.rs:110` reports version `0.1.0` (`CARGO_PKG_VERSION`) while `voicyCore/src/main.rs:25` hardcodes `1.0.0`.
    - `voicyCore/src/daemon/mod.rs:43`: stale `#[allow(dead_code)]` on actively used `adapter_manager`.
    - `voicyAdapters/voicy_text_pre_adapter/src/main.rs:213-218`: test asserts `!output.contains("block")` on text *outside* a code fence due to `trimmed.starts_with("```")` matching ```` ``` block ````.
    - `voicyAdapters/voicy_nano_edge_tts_adapter/src/main.rs:462, 507`: tests write to fixed `/tmp/voicy_worker_test.py` and `/tmp/test_voicy.sock` (parallel test collision hazard).
    - `voicyCore/src/comms/remote/ws_server/keys.rs:126`: error message omits `ydotool` ("neither wtype nor xdotool is available").

---

## 5. Prioritized Refactor Roadmap

### Tier 1 — Safe / Quick Wins (no behavioral change; low risk for follow-up agent)
- [ ] **Fix the 9 compiler warnings**: remove unused `jni` from `Cargo.toml:33`; remove unused imports/muts/dead variants in `voicy_zonos3_tts_adapter`, `voicy_nano_edge_tts_adapter`, `voicy_kokoro_tts_adapter`, and `voicy_transcribe_cpp_adapter` (plus fix `meta: None` and `FLAG_STREAM_END` under `--features native`).
- [ ] **Move `sha2` to root `[workspace.dependencies]`** (`voicyCore/Cargo.toml:19`) to satisfy `AGENT.md:80`.
- [ ] **Remove provably dead/empty files & unused symbols**:
  - Delete `voicyCore/src/comms/master_slave/mod.rs` (0 bytes) and remove `pub mod master_slave;` in `comms/mod.rs:7`.
  - Remove unused `voicyCore/lib/libsherpa-onnx-c-api.so` (5.0 MB orphan) after confirming no external scripts depend on it.
  - Delete empty `voicyRemote/TODO.md` and unused `voicyRemote/src/components/SilkBackground.tsx`.
  - Remove `#[allow(dead_code)]` on `daemon/mod.rs:43`.
  - Delete duplicate `RULES_CONFIG_FILENAME` (`stt/postprocess.rs:9`), reuse `paths::DEFAULT_RULES_FILENAME`.
  - Remove `let _samples` wasted `raw_session_buffer` accumulation in `stt/audio.rs` (or gate behind a flag if planned for future dataset export — confirm first).
  - Fix stale inline comments/tags (`<question:*>`, `<c1:*>`, `<instruction:1>`, `// patchy work`, `stt/preprocess.rs:5` misleading comment, `stt/audio.rs:1` completed TODO).
- [ ] **Deduplicate pure internal helpers in `voicyCore`** (outside `ws_server/`):
  - Deduplicate `resample_to_16k` and high-pass/pre-emphasis DSP between `stt/audio.rs` and `stt/preprocess.rs`.
  - Deduplicate 3-format `cpal` stream builder in `stt/audio.rs`.
  - Deduplicate `SoundCue -> filename` match in `utils/sound.rs`.
  - Merge `manager.rs:ensure_running` into `spawn_by_name`, `send_request_to_id` with `pipeline.rs:request_json_adapter`, and extract `spawn_oneshot` helper for `manager.rs:1357-1462`.
  - Remove unused `halt_after` arg from `request_oneshot_stream` (`manager.rs:1364`).
  - Route `daemon/handlers.rs:get_voice_catalog_formatted` through `paths::get_voices_json_paths()`.
  - Fix `voicy target clear` handling in `daemon/commands.rs` (accept `CLR_PRIMARY` / `CLR_SLOT`, or stop sending them in `main.rs`).
  - Fix `STATUS_FULL` (`daemon/commands.rs:312-322`) to call `get_daemon_status()`.
  - Fix `pipeline.rs` missing `remove_pending` calls on timeout/cancel (expose `pub(crate) fn remove_pending` on `AdapterManager`).
  - Extract shared stream-collect loop in `pipeline.rs` (`collect_text_stream`, `collect_audio_stream`, `transcribe`).
  - Extract pause/resume/cancel poll helper in `tts/playback.rs`.

### Tier 2 — Medium Refactors (internal behavior preserved; fixes broken new adapters)
- [ ] **Introduce shared adapter helper module or tiny crate** (e.g., `voicyProtocol` optional modules or `voicyAdapters/common` helper crate):
  - `get_runtime_dir()`, `default_adapter_socket_path()`, `connect_adapter(default_id, stage)` -> eliminates 19x bootstrap boilerplate AND fixes all 6 broken `bind`/`remove_file` adapters.
  - `pcm` helpers (`decode_pcm_mono`, `encode_f32_le`, `convert_to_mono_i16le`, `PcmChunker`).
  - `wav` helpers (`encode_pcm16_wav`, `parse_wav_header`).
  - `multipart` helper (`build_multipart_body`).
  - Shared `worker` runtime (`AdapterRuntime`, `transition_if_state`, `send_request_error`, `ActiveRequestGuard`, `run_worker`) -> removes ~650–800 lines across `edge_tts`, `phonon_tts`, `whisper_onnx` and lets all new adapters share a deadlock-free reader/worker pattern!
- [ ] **Fix concurrency & protocol bugs in the 10 new adapters**:
  - Convert `transcribe_cpp`, `zonos3`, `sanotts`, `openai_compat`, `deepgram` from `UnixListener::bind` to `UnixStream::connect`; remove `fs::remove_file(&socket_path)` in `supertonic`.
  - Fix `kokoro` socket deadlock (clone write stream separately from reader) and move `worker.read_frame()` / cancellation off the locked `AdapterContext` mutex; remove `unsafe fn libc_dup`.
  - Run `sanotts`, `supertonic`, `zonos3`, `deepgram`, and `openai_compat` requests on dedicated worker threads (or separate cancel channel) so `Cancel`/`Suspend`/`Halt` work during blocking I/O.
  - Fix `deepgram` short-read `is_last` bug (`L592`), `nano_edge` ignored `python_bin` & silent EOF, `supertonic` hardcoded voice/lang/speed/steps & per-request `load`, hardcoded `Pong` names, and sample-rate reporting before `E` frame.
- [ ] **Standardize Python worker framing protocol**:
  - Extract a single tiny helper or document a unified little-endian `<I` framing contract; migrate `kokoro/python/worker.py` from `>I` to `<I` (with matching Rust update).
- [ ] **Switch adapter/pipeline `println!` calls to `crate::log_*!`** so `voicy log` captures lifecycle events.
- [ ] **Fix `install.sh`** to install Python `worker.py` scripts, cover desired adapters, stop referencing missing `voicyCore/assets/ui/*` / `agent_rules.md`, and remove hardcoded `/mnt/sda4` paths (or document env overrides).
- [ ] **Consolidate `tmux list-panes` and display-env helpers** in `voicyCore/src/host/` (note: updating `ws_server/` callers requires sign-off per `AGENT.md:72`).

### Tier 3 — Structural / Breaking Proposals (**Requires User Sign-Off**)
- [ ] **`voicyCore/src/comms/remote/ws_server/` changes** (explicitly excluded by `AGENT.md:72` without user permission):
  - Fix `actions.rs` `list_models` / `set_model` parsing (or remove them in parity with `voicyRemote`).
  - Deduplicate `civil_from_days` (`dataset.rs` ↔ `utils/logger.rs`), `desktop_display_env` (`keys.rs` ↔ `host/output.rs`), `normalize_key_for_tmux`, `list_tmux_panes`, and `parse_voices_text`.
  - Remove dead `DaemonMemoryUsage` from `voicyRemote/src/types/voicy.ts` and consider generating TS types from Rust (`ts-rs` / JSON Schema).
  - Refactor monolithic `ws_server/messages.rs:handle_client_message` (353 lines) and `dataset.rs` (1,334 lines).
- [ ] **Remove legacy CLI/IPC/config surfaces** (breaking for external scripts/configs):
  - Remove `ModelProfile`, `SoundSettings`, dead `TtsSettings` fields, `share_voices_json_path`/`local_voices_json_path` from `config.rs`.
  - Remove `--rain` / `TARGET:RAIN` / `comms/rain.rs` / `Sockets::Rain`.
  - Remove `--model-dir` no-op flag and `MODEL:<name>` stub.
  - Consolidate `tts` / `speak` / `stop-tts` / `test speak`, and fix `adapter list` / `reload-config` subcommand structure.
  - Decide whether `voicy_text_pre_adapter` and `voicy_text_post_adapter` should remain separate crates (replacing built-in `voicyCore` functions) or live as optional rules vs `voicy_openai_compat_adapter`.
  - Decide whether `voicyCore/src/tts/playback.rs` should drop `PlaybackJob::Buffer` / `enqueue_pcm` / `cancel_job`.
  - Align `voicy --version` (`1.0.0` vs Cargo `0.1.0`).
- [ ] **Consolidate `voicyRemote/` oversized files & assets**:
  - Split `App.tsx` (1,399 lines), `DaemonClient.ts` (1,139 lines), and `VoicyBridge.kt` (1,767 lines).
  - Remove or gitignore `voicyRemote/tmp/` and rename/move `voicyRemote/docs_ignore/`.
  - Deduplicate `voicyRemote/public/points.json` vs `voicyRemote/src-tauri/gen/android/app/src/main/assets/points.json` (copy at build time).

---

## 6. Repository Hygiene & Documentation Drift

| File / Path | Issue |
|---|---|
| `.gitignore:7` | Ignores `/docs/`, yet 7 files (`docs/plan.md`, `docs/adapter_integration_review.md`, `docs/adapters/*`, 585 lines) are tracked in git — new docs are silently hidden unless `git add -f` is used. |
| `AGENT.md:72, 80-81` | Out of date: says adapters are **"gRPC subprocess binaries"** (actually custom 18-byte binary Unix socket framing); says `proto` instead of `voicyProtocol`; says `src/comms/remote/ws_server.rs` (moved to `voicyCore/src/comms/remote/ws_server/`); `voicyCore/Cargo.toml:19` violates workspace-only deps rule with `sha2 = "0.10.9"`. |
| `README.md` | Completely pre-adapter: claims "Zero cloud lock-in: Runs 100% locally on CPU", documents removed `config.toml` keys (`timeout_seconds`, `typing_delay_ms`, `type_to_active_window`, `[tts]`, `active_model`), links missing `assets/banner.png`, and references missing `assets/ui/` (also gitignored by `assets/*.mp3`). |
| `CHANGELOG.md:14, 34, 45, 122` | Stale even in `[Unreleased]`: says `voicyProtocol` uses newline-delimited JSON `send_msg`/`recv_msg` (now binary v1 18-byte framing), claims inline unit tests were removed (346 lines remain), cites `src/daemon.rs`, and omits `PipelineRouter`, built-in STT/TTS removal, `voicyRemote`, and all 19 adapters. |
| `install.sh:52, 79, 132, 136, 146, 159, 198` | Hardcodes `/mnt/sda4/models/...`; builds/installs only 4 of 19 adapters and omits Python `worker.py` scripts; copies non-existent `agent_rules.md` and `voicyCore/assets/ui/*`; advertises broken `voicy target clear`. |
| `session.sh` & `voicyRemote/session.sh` | Hardcode personal paths (`/mnt/sda4/projects/...`), personal agent session UUIDs, and `--dangerously-skip-permissions`; `voicyRemote/session.sh:13` runs `select-window -t "$SESSION:editor"` for a window that does not exist. |
| `voicyCore/assets/voices.json` | 89 legacy Phonon/PocketTTS voices baked into core; no dynamic voice discovery from active TTS adapter. |
| `voicyCore/src/comms/remote/ws_server/mod.rs:2` | Stale comment referencing `src/daemon.rs`. |
| `voicyRemote/TODO.md` | 0-byte empty file. |
| `voicyRemote/docs_ignore/` | 5 tracked markdown files (587 lines) in a folder named `docs_ignore/`. |
| `voicyRemote/tmp/` | 10 tracked temporary icon-generation PNG/SVG files. |
| `voicyRemote/public/points.json` | Exact byte-for-byte duplicate (2,101 lines, MD5 `99bd5d6282c36347024e59b430f4bc91`) of `voicyRemote/src-tauri/gen/android/app/src/main/assets/points.json`. |
| `voicyRemote/src/types/voicy.ts:5` | Stale comment referencing `voicy/src/client/remote/ws_server.rs`. |
| `voicyRemote/docs/prompt.md:12, 69-70` | Stale `/mnt/sda4/projects/...` and `src/client/remote/ws_server.rs` paths. |
| `voicyCore/src/comms/master_slave/mod.rs` | 0-byte empty placeholder module. |
| `voicyCore/lib/libsherpa-onnx-c-api.so` | 5.0 MB orphaned binary left in git. |
