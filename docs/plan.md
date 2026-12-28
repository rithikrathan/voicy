# Voicy Pipeline & Adapter Architecture

## 1. Workspace Structure & Dependency Policy

Voicy is organized as a single Cargo workspace at the repository root:

- **`voicyCore/` (`voicy`)**: Lightweight daemon and CLI microkernel owning audio hardware I/O (`cpal`, `rubato`, `rodio`), `playerctl` sink control, `tmux` and Wayland/X11 host dispatch, local Unix IPC, remote WebSocket server (`voicyRemote`), MCP server (`voicy mcp`), configuration/logging/dataset capture, and the adapter supervisor.
- **`voicyAdapters/`**: Directory of independent adapter crates (`voicy_whisper_onnx`, `voicy_phonon_tts`, `voicy_edge_tts`, and third-party/user adapters), each in its own subdirectory with its own `Cargo.toml` and `src/`.
- **`voicyProtocol/`**: Shared workspace `rlib` crate containing the `.proto` definitions, generated gRPC types, manifest schema, and stage contracts (`serde`, `tonic`, `prost` only — no ML or audio dependencies).
- **`voicyRemote/`**: Tauri desktop/Android remote client (`voicyRemote/src-tauri`).

### Workspace-Only Dependencies
All `[dependencies]` and `[build-dependencies]` across `voicyCore`, `voicyAdapters/*`, `voicyProtocol`, and `voicyRemote/src-tauri` are declared in root `Cargo.toml` under `[workspace.dependencies]` and referenced via `{ workspace = true }`. This maintains a single `Cargo.lock` and prevents version or feature drift across workspace crates.

---

## 2. Two-Direction Pipeline & Stage Contracts

Data flows through two independent directional pipelines. `voicyCore` owns hardware and host OS side effects at the edges, while adapters implement pure data-transform stages in the middle.

Each adapter declares a single stage kind and receives only that stage's typed input and returns only that stage's typed output. Adapters never access `tmux` targets, audio devices, sockets, or other stages' state.

### Direction 1: User to Daemon (Listen / Input Pipeline)

Converts microphone or remote audio into delivered text or commands.

| Stage | Name | Input | Output | Owner / Adapter Kind |
|---|---|---|---|---|
| 1 | **Capture** | Mic stream (`cpal`) or `voicyRemote` WS audio | Raw mono PCM (`samples: Vec<f32>`, `sample_rate: u32`) | `voicyCore` |
| 2 | **`AudioPre` (`audio_pre`)** | Raw PCM + `sample_rate` + noise floor / calibration state | Cleaned/trimmed `Vec<AudioChunk>` + speech/VAD metadata | `voicyCore` DSP or 0..N chained `AudioPre` adapters |
| 3 | **`Stt` (`stt`)** | Single `AudioChunk` + model/language/options | Transcript `text` + optional `language` / confidence | 1 active `Stt` adapter (e.g. `voicy_whisper_onnx`) |
| 4 | **`TextPost` (`text_post`)** | Raw `text` + `is_first` + mode (`/btw`, `dictate`, normal) + target context | Normalized/rewritten `text` + optional `MacroIntent` | `voicyCore` rules (`rules.toml`) or 0..N chained `TextPost` adapters |
| 5 | **Dispatch** | Final `text` / intent + target slot state | `tmux send-keys`, `wtype`/`ydotool`, clipboard, dataset WAV+text log, WS events | `voicyCore` |

### Direction 2: Daemon to User (Speak / Output Pipeline)

Converts agent, MCP, CLI, or remote text into spoken audio.

| Stage | Name | Input | Output | Owner / Adapter Kind |
|---|---|---|---|---|
| 1 | **Ingest** | Speech request (`text`, `voice`, `volume`, interrupt/queue policy, source) | Queued speech job | `voicyCore` (IPC / MCP / WS) |
| 2 | **`TextPre` (`tts_pre`)** | Raw `text` + source context + `voice` + options | Ordered `Vec<SpeakChunk>` (speakable text + voice/prosody hints) | `voicyCore` or 0..N chained `TextPre` adapters (e.g. markdown/code cleanup, sentence chunker) |
| 3 | **`Tts` (`tts`)** | Single `SpeakChunk` + `voice` + options | Synthesized PCM (`samples: Vec<f32>`, `sample_rate: u32`, `channels: u16`) | 1 active `Tts` adapter (e.g. `voicy_phonon_tts`, `voicy_edge_tts`) |
| 4 | **`AudioPost` (`audio_post`)** | Synthesized PCM + `target_volume` + options | Processed PCM (`samples`, `sample_rate`, `channels`) | `voicyCore` or 0..N chained `AudioPost` adapters (gain, resample, fade) |
| 5 | **Playback** | Processed PCM + lookahead queue + sink state | Speaker playback (`rodio`), `playerctl` pause/resume, or streamed audio to `voicyRemote` | `voicyCore` |

### Stage Cardinality & Cancellation
- **`Stt` and `Tts`**: Exactly **1 active adapter** per request.
- **`AudioPre`, `TextPost`, `TextPre`, `AudioPost`**: **0..N chained adapters** executed sequentially where each adapter's output feeds the next.
- **Cancellation**: Every stage invocation carries `request_id`. Calling `voicy cancel` or `voicy tts --stop` / `--queue-free` cancels the active request across any in-flight adapter stage.

---

## 3. Subprocess Isolation, Lifecycles & Hotswapping

### Why Subprocesses Instead of `cdylib` / `dylib`
Adapters run as isolated **subprocess binaries** rather than in-process `.so` plugins loaded via `dlopen`:
1. **True Memory Reclamation**: On Linux, `dlclose()` frequently fails to unload C++/ML libraries (`onnxruntime`, `sherpa-onnx`, `thread_local` arenas), leaking worker threads and RSS across swaps. Killing a subprocess returns 100% of RAM and VRAM immediately.
2. **Safe Live Rebuilds**: Overwriting an `.so` mapped into `voicyd` risks `SIGBUS` or executing stale code. Subprocess binaries can be rebuilt/replaced on disk and respawned while `voicyd` keeps WebSocket clients, `tmux` targets, and audio devices open.
3. **Zero-Downtime Hotswap (Blue/Green)**: During a primary adapter swap, `voicyCore` spawns the new adapter process, waits until it reports ready, switches routing, and then shuts down the old process.
4. **Crash & Dependency Isolation**: A crash or OOM inside an adapter cannot take down `voicyd`, and adapters with conflicting native libraries or non-Rust runtimes (e.g. Python) cannot collide.

### Adapter Lifecycle Modes

1. **Primary Adapter (0 or 1 per stage, persistent)**
   - Spawned when `voicyd` starts and kept warm in memory with model weights loaded.
   - Serves all default requests for its stage with zero cold-start latency.
   - Replaced via runtime hotswap (`voicy adapter swap <stage> <name>`) or config reload.

2. **Secondary / One-Shot Adapters (0..N per stage, on-demand)**
   - Not started at daemon boot; consume zero idle RAM.
   - Triggered per request by explicit CLI/MCP/WS overrides or daemon routing rules (e.g. calling `voicy_edge_tts` for a single utterance or running an LLM `TextPost` rewrite only for `/btw`).
   - Lifecycle: `voicyCore` spawns the subprocess -> executes one stage request -> shuts down and reaps the process immediately after completion.

---

## 4. Communication Transport: gRPC over Unix Domain Sockets

`voicyCore` and adapter subprocesses communicate via **gRPC (`tonic` + `prost`) over per-adapter Unix Domain Sockets** (`$XDG_RUNTIME_DIR/voicy/adapters/<instance>.sock`).

- **Protocol Contract (`voicy_adapter.proto`)**:
  - `Describe`: Returns `AdapterManifest` (name, stage, version, capabilities, supported options/voices).
  - `Health`: Readiness / model-loaded status for startup and blue/green hotswap verification.
  - Typed stage RPCs (`ProcessAudioPre`, `Transcribe`, `ProcessTextPost`, `ProcessTextPre`, `Synthesize`, `ProcessAudioPost`) supporting streaming PCM `bytes` and gRPC cancellation.
- **Design Notes**:
  - Choosing gRPC enables language-agnostic adapters (Rust, Python, C++, Go) using the same `.proto` contract and provides native bidirectional streaming for continuous STT and lookahead TTS.
  - Because `voicyCore` currently uses synchronous threads and `std::os::unix::net`, `voicyCore` bridges gRPC calls through a dedicated `tokio` runtime handle, and `tonic-build` requires `protoc` at build time.

---

## 5. Runtime Discovery, Core Flags & Routing Rules

### Plugin Discovery Without Core PRs
Adapter names and flags are never hardcoded in `voicyCore`. Third-party or user-built adapters work without modifying `voicyCore`:
- `voicyCore` scans `~/.local/lib/voicy/adapters/` (plus `target/{debug,release}/` in development) for adapter manifests (`manifest.toml`) or executes `<binary> --describe`.
- Discovered adapters, their stages, and their supported options are exposed dynamically through `voicy adapter list`, `voicy mcp`, and `voicyRemote`.

### Generic Core CLI Flags
`voicyCore` keeps a static, adapter-agnostic CLI surface:
- **Listen (`start`, `toggle`)**:
  - `--stt <adapter>`
  - `--audio-pre <adapter>` (repeatable)
  - `--text-post <adapter>` (repeatable)
  - `-o, --opt <key=val>` (repeatable)
- **Speak (`tts`, `speak`)**:
  - `-a, --adapter <adapter>`
  - `--text-pre <adapter>` (repeatable)
  - `--audio-post <adapter>` (repeatable)
  - `-o, --opt <key=val>` (repeatable)
- **Adapter Management (`voicy adapter`)**:
  - `voicy adapter list` — list discovered adapters by stage and lifecycle
  - `voicy adapter status` — inspect active primary processes, PIDs, and loaded models
  - `voicy adapter swap <stage> <name>` — zero-downtime primary hotswap
  - `voicy adapter reload` — rescan adapter manifests without restarting `voicyd`

### Per-Stage Routing Resolution Order
1. Explicit request override (`--adapter`, `--stt`, MCP/WS parameters).
2. Matching daemon rule from `[[adapters.rules]]` (matching on mode such as `/btw` or `dictate`, target slot, voice name, text characteristics, or `on_primary_error` fallback).
3. Stage's running **primary** adapter (`[adapters.primary]`).
4. Built-in `voicyCore` pass-through or fallback engine.

---

## 6. Side-by-Side Migration Strategy

To avoid breaking the active `voicy` daemon during implementation:
1. **Preserve Built-In Engines First**: Keep `voicyCore`'s built-in `whisper.rs` (`sherpa-rs`) and `phonon.rs` (`ptts`) intact and set as the default behavior.
2. **Trait Adapters**: Wrap external gRPC adapters behind `voicyCore`'s existing `SttEngine` and `TtsEngine` traits, with pre/post stage hooks defaulting to built-in `preprocess.rs` and `postprocess.rs`.
3. **Opt-In Parity Testing**: Test new adapters via `--adapter` / `--stt` flags (starting with `voicy_edge_tts` one-shot calls, then `voicy_phonon_tts` and `voicy_whisper_onnx`) while daily-driver usage continues running on built-in engines.
4. **Cutover After Parity**: Once latency, lookahead playback, model hot-reload, cancellation, `voicy mcp`, and `voicyRemote` reach full parity, switch default config primaries to the adapters and remove `sherpa-rs` and `ptts` from `voicyCore`.

---

## 7. Build Outputs & Prebuilt Distribution

- **Local Workspace Builds**: All Cargo artifacts output to root `target/{debug,release}/` (`voicy` binary + adapter binaries). `cargo build --release --workspace --exclude app` builds core and all adapters in one command without building the Tauri `app` crate.
- **Installed Layout**: `install.sh` installs `voicy` to `~/.local/bin/voicy` (`rpath` set to `$ORIGIN/../lib/voicy:$ORIGIN`), shared libraries (`libsherpa-onnx-c-api.so`, `libonnxruntime.so`) to `~/.local/lib/voicy/`, and adapter binaries + manifests to `~/.local/lib/voicy/adapters/`.
- **Cross-PC Prebuilt Releases (GitHub Actions)**:
  - A single binary cannot cover all PCs due to CPU architecture (`x86_64` vs `aarch64`), Linux `glibc` version, and native `.so` dependencies (`sherpa-onnx`, `alsa-lib`), which prevent pure static `musl` builds from loading dynamic native libraries cleanly.
  - CI builds on an older LTS Linux runner matrix (e.g. `ubuntu-22.04` for `x86_64` and `aarch64`) without `-C target-cpu=native` (to avoid `SIGILL` on older CPUs), and packages `voicy`, adapter binaries, `sherpa-onnx` `.so` libraries, `voicyCore/assets/`, and a prebuilt install script into per-architecture `.tar.gz` archives on GitHub Releases.
