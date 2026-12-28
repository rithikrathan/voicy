<h1 align="center">voicy</h1>

<p align="center">
  <strong>Modular, adapter-based verbal interaction daemon (STT, TTS, text/audio pipelines) for Linux</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL_v3-blue.svg" alt="License: GPL v3"></a>
  <img src="https://img.shields.io/badge/Rust-2021-orange.svg?logo=rust" alt="Rust Version">
  <img src="https://img.shields.io/badge/Platform-Linux%20(Wayland%2FX11)-informational.svg?logo=linux" alt="Platform Linux">
</p>

<p align="center">
  <a href="https://github.com/rithikrathan/voicyClient"><strong>Mobile Client (voicyClient)</strong></a> &bull;
  <a href="https://github.com/rithikrathan/mcp/tree/main/voicy-tts-mcp"><strong>MCP Server (voicy-tts-mcp)</strong></a> &bull;
  <a href="docs/adapters/README.md"><strong>Adapter Guide</strong></a>
</p>

---

## What is Voicy?

Voicy is a Linux voice daemon built around an out-of-process, adapter-only pipeline (`voicyCore` + `voicyProtocol` + `voicyAdapters/*`). Speech-to-text (STT), text-to-speech (TTS), audio pre/post-processing, text pre/post-processing, and dispatch all run as isolated subprocess binaries communicating over a binary v1 Unix domain socket protocol (`$XDG_RUNTIME_DIR/voicyAdapter.sock`).

- **Local-first by default, cloud-optional**: Run 100% offline with local Whisper ONNX, `transcribe.cpp`, Vosk, Phonon, Kokoro, Nano Edge TTS, Sano TTS, Supertonic, or Zonos-3 adapters — or plug in OpenAI-compatible (OpenAI, Groq, Ollama, LM Studio, vLLM, OpenRouter), Deepgram, or ElevenLabs API adapters.
- **Full memory release on suspend**: Local model adapters unload weights (killing and reaping worker subprocesses or dropping native model handles) when transitioning to `SUSPEND` or `HALT`.
- **Direct text routing**: Inject transcriptions straight into targeted `tmux` panes, focused Wayland/X11 windows (`wtype`, `ydotool`, `xdotool`), or the system clipboard.
- **Continuous speech & lookahead TTS**: Energy-valley chunking slices long recordings at natural pauses; pipelined TTS streams PCM chunks as they are synthesized.
- **Media player auto-pause & `/btw` macros**: Automatically pauses/resumes media players via `playerctl` and supports agent prompt formatting.

---

## Workspace Layout

| Path | Description |
|---|---|
| `voicyCore/` | Core daemon (`voicy`), CLI, audio capture/playback, `PipelineRouter`, `AdapterManager`, MCP server, and remote WS server |
| `voicyProtocol/` | Shared binary v1 Unix socket framing (`CoreMsg` / `AdapterMsg`), `AdapterState` machine, and `helpers` (runtime, socket client, PCM/WAV, multipart, LE worker framing) |
| `voicyAdapters/` | Standalone adapter binaries (`template`, 8 core/original adapters, and 10 local/API adapters) |
| `voicyRemote/` | Tauri desktop/mobile remote client |
| `docs/adapters/` | Adapter architecture, configuration reference, and `adapters.example.toml` |

See [docs/adapters/README.md](docs/adapters/README.md) for the complete adapter catalog, `settings.*` keys, and multi-stage setup.

---

## System Dependencies

```bash
# Arch Linux
sudo pacman -S alsa-lib pipewire clang playerctl wl-clipboard wtype python

# Ubuntu / Debian
sudo apt-get install libasound2-dev libclang-dev playerctl wl-clipboard python3
```

Optional desktop typing tools:
- `wtype` (Wayland wlroots / Hyprland / Sway)
- `ydotool` (Generic Linux / GNOME Wayland)
- `xclip` / `xdotool` (X11 desktops)

---

## Quickstart

### 1. Build & Start Daemon

```bash
cargo build --release -p voicy
./target/release/voicy daemon
```

### 2. Configure Adapters (`~/.config/voicy/adapters.toml`)

Copy and customize [docs/adapters/adapters.example.toml](docs/adapters/adapters.example.toml) into `~/.config/voicy/adapters.toml`. Each `[[adapters]]` entry uses `name`, `bin_path`, `stage`, `is_primary`, `enabled`, optional `args`/`env`, `[adapters.settings]`, and `[adapters.models.<alias>]`.

### 3. Dictate, Target & Speak

```bash
# Recording control
voicy start
voicy stop
voicy toggle
voicy toggle --btw
voicy toggle --dictate

# Target routing
voicy target here
voicy target clear           # Clear primary target
voicy target clear 2         # Clear slot 2
voicy target clra            # Clear primary and all slots
voicy target list

# Speech synthesis
voicy tts "System online."
voicy tts "All tests passed." --voice Alba
voicy tts --stop
voicy tts --queue-free

# Adapter management & logs
voicy adapter list
voicy adapter <name> reload
voicy status
voicy log --tail 50
```

---

## Daemon Configuration (`~/.config/voicy/config.toml`)

```toml
ws_port = 9099
ws_auth_token = ""

[audio]
sample_rate = 16000
silence_threshold = 0.015
frame_ms = 30
pad_ms = 100
compress_internal = true
max_pause_ms = 340

[output]
copy_to_clipboard = true

[dataset]
audio_enabled = false
audio_dir = "~/.local/share/voicy/dataset/audio"
text_enabled = false
embed_transcript = true
```

> Adapter models, voices, API base URLs, and `api_key_env` references are configured in `~/.config/voicy/adapters.toml`, not `config.toml`.

---

## License

This project is licensed under the **GNU General Public License Version 3** ([GPL-3.0-only](LICENSE)).
