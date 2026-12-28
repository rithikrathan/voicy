# Voicy

Voicy is a local voice interface daemon for Linux. It records speech, transcribes it with pluggable speech-to-text adapters, delivers the text to a tmux pane, a desktop window, or the clipboard, and speaks text back through pluggable text-to-speech adapters. Every pipeline stage runs as an isolated adapter subprocess, so models can be swapped, updated, or crashed without restarting the daemon.

## Table of Contents

1. Overview
2. Requirements
3. Installation
4. Configuration
5. Models and Voices
6. Adapters
7. Usage
8. Remote Client and MCP Server
9. Development
10. Troubleshooting

## 1. Overview

### 1.1 How Voicy works

The daemon has two pipelines.

- Listen pipeline: microphone capture, audio preprocessing, speech-to-text, text postprocessing, dispatch. The result is typed into the active target or delivered to the focused window.
- Speak pipeline: text preprocessing, text-to-speech, audio postprocessing, playback through the speakers or to a connected remote client.

### 1.2 Design principles

- Adapters are separate binaries. Each adapter handles exactly one stage, or a documented set of stages for multi-stage adapters. Killing an adapter process fully releases its memory, including model weights and VRAM.
- The core owns the hardware and the host. Audio devices, tmux targets, clipboard access, and media player control stay in the core. Adapters only transform data.
- Local first, cloud optional. The default setup runs entirely offline. Cloud adapters are opt-in and read API keys from environment variables, never from config files.
- One primary per stage. Speech-to-text and text-to-speech each have exactly one primary adapter. Preprocessing, postprocessing, and dispatch stages chain zero or more adapters in registration order.

### 1.3 Workspace layout

| Path | Contents |
| --- | --- |
| `voicyCore/` | The `voicy` daemon and CLI, audio capture and playback, the adapter supervisor, the pipeline router, the MCP server, and the remote WebSocket server. |
| `voicyProtocol/` | The shared wire protocol: binary framing over Unix sockets, adapter state machine, stage definitions, and helper functions for PCM, WAV, multipart bodies, and worker framing. |
| `voicyAdapters/` | Standalone adapter binaries. Each directory contains a `Cargo.toml`, a `main.rs`, and a `README.md` documenting its settings. |
| `voicyRemote/` | The Tauri desktop and mobile remote client. |
| `docs/adapters/` | The adapter architecture guide, per-group references, and `adapters.example.toml`. |

## 2. Requirements

### 2.1 System packages

Arch Linux:

```bash
sudo pacman -S alsa-lib pipewire clang playerctl wl-clipboard wtype python
```

Debian and Ubuntu:

```bash
sudo apt-get install libasound2-dev libclang-dev playerctl wl-clipboard python3
```

### 2.2 Toolchain

- Rust, stable, with Cargo. Install from https://rustup.rs.
- A C and C++ toolchain, needed by native dependencies and by the optional transcribe.cpp native build.

### 2.3 Optional tools

- `wtype` for typing on wlroots compositors such as Sway and Hyprland.
- `ydotool` for typing on generic Wayland desktops such as GNOME.
- `xdotool` and `xclip` for X11 desktops.
- `ffmpeg`, required by the Edge TTS adapter.
- `tmux`, required only for tmux pane targeting.

### 2.4 Python packages

Python packages are needed only by the adapters that use them. Each adapter README lists its own requirements; in summary: `edge-tts`, `kokoro-onnx`, `vosk`, `sanotts`, `onnxruntime`, `safetensors`, and `numpy`.

## 3. Installation

### 3.1 One-command installation

The one-command installer downloads everything, builds the core and all adapters, downloads the default models, installs binaries and Python workers, and registers the user service:

```bash
curl -fsSL https://raw.githubusercontent.com/rithikrathan/voicy/master/install.sh | bash
```

Status: the install script is currently a placeholder. The full installer is deferred to the first release. Until then, use the manual installation in section 3.2.

### 3.2 Manual installation from source

Build the core and every adapter:

```bash
git clone https://github.com/rithikrathan/voicy.git
cd voicy
cargo build --release -p voicy -p voicy_whisper_onnx_adapter -p voicy_phonon_tts_adapter -p voicy_edge_tts_adapter -p voicy_audio_pre_adapter -p voicy_audio_post_adapter -p voicy_text_pre_adapter -p voicy_text_post_adapter -p voicy_dispatch_adapter -p voicy_openai_compat_adapter -p voicy_deepgram_adapter -p voicy_elevenlabs_adapter -p voicy_zonos3_tts_adapter -p voicy_transcribe_cpp_adapter -p voicy_kokoro_tts_adapter -p voicy_nano_edge_tts_adapter -p voicy_sanotts_adapter -p voicy_supertonic_tts_adapter -p voicy_vosk_stt_adapter
```

For faster builds, `cargo build --release` in the workspace root builds the default members, which are the core and all adapters. The transcribe.cpp adapter needs `--features native` for real inference; without the feature it returns error 501 on requests.

Install the binaries:

```bash
mkdir -p ~/.local/bin ~/.local/lib/voicy/adapters ~/.local/share/voicy/models ~/.config/systemd/user ~/.config/voicy
install -m 755 target/release/voicy ~/.local/bin/voicy
install -m 755 target/release/voicy_*_adapter ~/.local/bin/
```

Python-worker adapters (`kokoro`, `nano_edge`, `sanotts`, `supertonic`, `vosk`) resolve their `python/worker.py` next to the executable. Install each one into its own directory and link it into `~/.local/bin`:

```bash
for name in voicy_kokoro_tts_adapter voicy_nano_edge_tts_adapter voicy_sanotts_adapter voicy_supertonic_tts_adapter voicy_vosk_stt_adapter; do
  mkdir -p ~/.local/lib/voicy/adapters/$name/python
  install -m 755 target/release/$name ~/.local/lib/voicy/adapters/$name/$name
  install -m 644 voicyAdapters/$name/python/worker.py ~/.local/lib/voicy/adapters/$name/python/worker.py
  ln -sf ~/.local/lib/voicy/adapters/$name/$name ~/.local/bin/$name
done
```

The Whisper ONNX adapter loads `libsherpa-onnx-c-api.so`. Copy the shared libraries produced by the sherpa-rs build cache into `~/.local/lib/voicy`, and set the binary RUNPATH so it finds them without `LD_LIBRARY_PATH`:

```bash
cp "$(dirname "$(find ~/.cache/sherpa-rs -name libsherpa-onnx-c-api.so | head -n 1)")"/*.so ~/.local/lib/voicy/
patchelf --set-rpath '$ORIGIN/../lib/voicy:$ORIGIN' ~/.local/bin/voicy_whisper_onnx_adapter
```

### 3.3 Register the user service

Create `~/.config/systemd/user/voicyd.service`:

```ini
[Unit]
Description=Voicy voice daemon
After=pipewire.service sound.target graphical-session.target
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart=%h/.local/bin/voicy daemon
Restart=on-failure
RestartSec=1
PassEnvironment=WAYLAND_DISPLAY XDG_RUNTIME_DIR

[Install]
WantedBy=default.target
```

Then enable and start it:

```bash
systemctl --user daemon-reload
systemctl --user enable --now voicyd.service
systemctl --user status voicyd.service
```

To run the daemon in the foreground instead, run `voicy daemon` directly.

### 3.4 Verify the installation

```bash
voicy status
voicy adapter list
voicy test ping
voicy log --tail 50
```

`voicy status` prints one of `idle`, `recording`, `transcribing`, `typing`, `speaking`, `client_listening`, or `client_transmitting`.

## 4. Configuration

Voicy reads two files from `~/.config/voicy/` (or `$XDG_CONFIG_HOME/voicy/` when set).

### 4.1 File layout

| File | Purpose |
| --- | --- |
| `~/.config/voicy/config.toml` | Daemon settings: audio, output, dataset capture, remote server. |
| `~/.config/voicy/adapters.toml` | Adapter registrations, models, voices, and API settings. |
| `~/.local/share/voicy/models/` | Downloaded model files (convention; adapters accept any absolute path). |
| `~/.local/share/voicy/dataset/` | Optional captured audio and transcripts. |
| `$XDG_RUNTIME_DIR/voicy.sock` | Daemon control socket, created at runtime. |
| `$XDG_RUNTIME_DIR/voicyAdapter.sock` | Adapter socket, owned by the core. Adapters connect to it; never bind or delete it. |

### 4.2 Daemon configuration

`config.toml` is created with defaults on first save. The recognised keys are:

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

| Key | Default | Description |
| --- | --- | --- |
| `ws_port` | `9099` | Port of the remote WebSocket server. |
| `ws_auth_token` | empty | Token required by remote clients. Empty disables the check. |
| `audio.sample_rate` | `16000` | Capture sample rate in hertz. |
| `audio.silence_threshold` | `0.015` | Energy threshold for speech detection. |
| `audio.frame_ms` | `30` | Analysis frame size in milliseconds. |
| `audio.pad_ms` | `100` | Silence padding kept around speech, in milliseconds. |
| `audio.compress_internal` | `true` | Compress long internal pauses in recordings. |
| `audio.max_pause_ms` | `340` | Maximum internal pause retained, in milliseconds. |
| `output.copy_to_clipboard` | `true` | Also copy finished transcriptions to the clipboard. |
| `dataset.audio_enabled` | `false` | Save recorded audio to the dataset directory. |
| `dataset.audio_dir` | `~/.local/share/voicy/dataset/audio` | Dataset audio directory. |
| `dataset.text_enabled` | `false` | Save transcripts to a text log. |
| `dataset.embed_transcript` | `true` | Embed the transcript alongside saved audio. |

Run `voicy calibrate` to measure the ambient noise floor and update `silence_threshold`.

### 4.3 Adapter configuration

Copy `docs/adapters/adapters.example.toml` to `~/.config/voicy/adapters.toml` and edit it. Each `[[adapters]]` entry has these fields:

| Field | Required | Description |
| --- | --- | --- |
| `name` | yes | Unique identifier used to address the adapter. Reported to the core as `VOICY_ADAPTER_ID`. |
| `bin_path` | yes | Absolute path to the adapter binary. Tilde expansion is not performed; use absolute paths. |
| `stage` | yes | One of `Test`, `AudioPreprocess`, `STT`, `TextPreprocess`, `TextPostprocess`, `Dispatch`, `TTS`, `AudioPostprocess`. |
| `is_primary` | yes | Primary adapters receive default requests for their stage. Only one primary is allowed per stage; text and audio chain stages may register several non-primary adapters. |
| `enabled` | yes | Disabled entries are ignored and never spawned. |
| `args` | no | Extra command line arguments, for example `["--stage", "STT"]` for multi-stage adapters. |
| `env` | no | Extra environment variables for the adapter process. |
| `settings` | no | Adapter-specific settings. See each adapter README for its keys. |
| `models.<alias>` | no | Named model entries for adapters that support several models. |

Rules worth knowing:

- Exactly one enabled primary per `STT` and `TTS` stage is the supported configuration. The daemon warns on duplicates.
- Chain stages (`AudioPreprocess`, `TextPreprocess`, `TextPostprocess`, `AudioPostprocess`, `Dispatch`) run every enabled adapter in registration order. Registering none means the built-in core behaviour is used.
- Naming an adapter explicitly (`voicy tts --adapter <name>`, request metadata) routes to that adapter regardless of primaries.
- Changes to `adapters.toml` apply after restarting the daemon or running `voicy adapter reload-config`.

### 4.4 Secrets

API keys are never stored in config files. API adapters take an `api_key_env` setting naming an environment variable, for example `OPENAI_API_KEY`, `DEEPGRAM_API_KEY`, or `ELEVENLABS_API_KEY`. Export the variable in your shell profile or pass it through the systemd unit environment.

### 4.5 Environment variables

| Variable | Used by | Description |
| --- | --- | --- |
| `XDG_RUNTIME_DIR` | Core and all adapters | Directory holding the control and adapter sockets. Falls back to `/tmp` when unset or blank. |
| `VOICY_ADAPTER_ID` | All adapters | Overrides the adapter name reported in the handshake. Set by the core per registration. |
| `VOICY_ADAPTER_STAGE` | Multi-stage adapters | Selects the stage when `--stage` is not passed. |
| `VOICY_PYTHON_BIN` | Python-worker adapters | Default Python executable. |
| `VOICY_KOKORO_WORKER`, `VOICY_NANO_EDGE_WORKER`, `VOICY_SANOTTS_WORKER`, `VOICY_SUPERTONIC_WORKER`, `VOICY_VOSK_WORKER` | Respective Python adapters | Override the worker script path. |

## 5. Models and Voices

### 5.1 Adding speech-to-text models

Whisper ONNX: download a sherpa-onnx Whisper release, extract it under `~/.local/share/voicy/models/`, and add one `adapters.models` entry per model directory:

```toml
[adapters.models."distil-small.en"]
path = "/home/user/.local/share/voicy/models/sherpa-onnx-whisper-distil-small.en"
```

Set `default_model` in settings to pick the startup model, or pass `model` per request. Adding another model later is one more entry; the adapter loads it on demand and drops the previous handles.

Transcribe.cpp: download a GGUF model file, point `model_path` at it, and build the adapter with `--features native` (GPU features: `vulkan`, `cuda`, `metal`, `openmp`).

Vosk: download and extract a model from https://alphacephei.com/vosk/models, run `pip install vosk`, and set `model_dir`.

Cloud STT: no local files. Set `base_url`, `model`, and `api_key_env` as documented in the OpenAI-compatible, Deepgram, and ElevenLabs adapter READMEs.

### 5.2 Adding text-to-speech models and voices

Phonon: download the Phonon model files from Hugging Face (`gradium/phonon-31m-en`) into `~/.local/share/voicy/models/phonon-31m-en`, and the voice collection from `gradium/phonon-voices` into its `voices` subdirectory. Add a named model entry with `model_dir`; voices are then available by name (for example `Alba`) through `default_voice`, `--voice`, or request metadata.

Edge TTS: no local files. List voices with `edge-tts --list-voices` and set `voice` in settings or per request.

Kokoro: download `kokoro-v1.0.onnx` and `voices-v1.0.bin` from `hexgrad/Kokoro-82M`, install `kokoro-onnx`, and set `model_path`, `voices_path`, and `default_voice`.

Nano Edge, Sano, and Supertonic: install the Python packages listed in their READMEs, provide the model directory where required, and set `default_voice`.

Zonos-3: install the `zonos3-server` or `zonos3-cli` executable and model files, then set `model_dir`, `zac`, and `mode`.

Cloud TTS: set `base_url`, `model`, `voice` (or `voice_id`), and `api_key_env` per the adapter README.

### 5.3 Selecting models and voices at request time

- `voicy tts "text" --voice <name>` and `voicy tts "text" --adapter <name> --oneshot` select voice, adapter, and one-shot spawning from the CLI.
- `voicy test speak "text" --adapter <name> --oneshot --voice <name> --model <alias>` does the same for testing.
- MCP and WebSocket callers pass `voice`, `model`, `volume`, `adapter`, and `options` in the speak payload; adapters also accept per-request metadata overrides documented in their READMEs.
- `voicy list-voices` lists voices from the installed voice catalog.

## 6. Adapters

The full architecture reference is `docs/adapters/README.md`. Each adapter directory contains its own README with settings, model instructions, and examples.

Local speech-to-text:

- Whisper ONNX (`voicy_whisper_onnx_adapter`) - offline sherpa-onnx Whisper, multiple named models.
- Transcribe.cpp (`voicy_transcribe_cpp_adapter`) - offline ggml runtime, native build feature required.
- Vosk (`voicy_vosk_stt_adapter`) - offline Vosk via a Python worker.

Local text-to-speech:

- Phonon (`voicy_phonon_tts_adapter`) - offline streaming synthesis with a large voice catalog.
- Edge TTS (`voicy_edge_tts_adapter`) - Microsoft Edge voices through the edge-tts tool.
- Kokoro (`voicy_kokoro_tts_adapter`), Nano Edge (`voicy_nano_edge_tts_adapter`), Sano (`voicy_sanotts_adapter`), Supertonic (`voicy_supertonic_tts_adapter`) - offline Python-worker engines.
- Zonos-3 (`voicy_zonos3_tts_adapter`) - ZONOS3-Mini via external server or CLI binary.

Cloud and API (multi-stage where noted):

- OpenAI-compatible (`voicy_openai_compat_adapter`) - STT, TTS, TextPreprocess, TextPostprocess.
- Deepgram (`voicy_deepgram_adapter`) - STT and TTS.
- ElevenLabs (`voicy_elevenlabs_adapter`) - TTS and STT.

Pipeline stages:

- Audio preprocess (`voicy_audio_pre_adapter`), Audio postprocess (`voicy_audio_post_adapter`), Text preprocess (`voicy_text_pre_adapter`), Text postprocess (`voicy_text_post_adapter`), Dispatch logging (`voicy_dispatch_adapter`).

Reference:

- Template (`template`) - copy this crate to start a new adapter.

## 7. Usage

### 7.1 Recording and dictation

```bash
voicy start                 # Start recording
voicy stop                  # Stop, transcribe, and deliver
voicy toggle                # Toggle recording
voicy toggle --btw          # Agent mode: prepend /btw and agent context
voicy toggle --dictate      # Dictation mode: type into the focused window
voicy start --slot 2        # Record into target slot 2
voicy cancel                # Cancel the active recording or transcription
voicy calibrate             # Calibrate the silence threshold
```

### 7.2 Targets

Without a target, transcriptions go to the focused desktop window. With a tmux target, they are sent to that pane.

```bash
voicy target here           # Lock delivery to the current tmux pane
voicy target <target>       # Set an explicit pane target
voicy target clear          # Clear the primary target
voicy target clear 2        # Clear slot 2
voicy target clra           # Clear primary and all slots
voicy target list           # List configured targets
```

Slots 0 to 255 allow addressing several panes. `voicy start --slot N` and `voicy toggle --slot N` record into a specific slot.

### 7.3 Speech

```bash
voicy tts "System online"
voicy tts "All tests passed" --voice Alba
voicy tts "Spoken once by Edge" --adapter edge-tts --oneshot
voicy speak "Alias for the tts command"
voicy tts --stop            # Stop current playback
voicy tts --queue-free      # Stop playback and clear the queue
voicy stop-tts              # Same as tts --stop
voicy list-voices           # List catalog voices
```

### 7.4 Adapter management and testing

```bash
voicy adapter list          # Registered adapters and their state
voicy adapter <name> reload # Halt and respawn one adapter
voicy adapter reload-config # Reload adapters.toml
voicy test ping             # Probe the daemon and adapter readiness
voicy test speak "Hello" --adapter phonon-tts-local --oneshot
voicy test close            # Close the test session
```

### 7.5 Status and logs

```bash
voicy status                # One-line status
voicy status --json         # Status as JSON
voicy watch                 # Stream status changes (for bars and widgets)
voicy log                   # Follow logs
voicy log --tail 50         # Last 50 entries
voicy log --head 50         # First 50 entries and exit
voicy log -l warn           # Filter by level: error, warn, info, debug
```

## 8. Remote Client and MCP Server

### 8.1 Remote client

`voicyRemote` is a Tauri desktop and mobile client that connects to the daemon WebSocket server on `ws_port` (default 9099). Set `ws_auth_token` in `config.toml` when the server is reachable from other machines. Client commands are available in the CLI:

```bash
voicy client on
voicy client off
voicy client toggle
voicy client status
```

### 8.2 MCP server

Agents can use Voicy over the Model Context Protocol on stdio:

```bash
voicy mcp
```

The MCP server exposes speaking, voice listing, target control, and status tools to MCP-capable clients.

### 8.3 Dataset capture

```bash
voicy dataset audio on
voicy dataset text on
voicy dataset status
```

Captured audio and transcripts are written under the dataset directory from `config.toml` and are used for local evaluation and tuning.

## 9. Development

### 9.1 Building

```bash
cargo build --release
cargo test -p voicy_protocol
cargo test -p voicy
```

The workspace builds the core and all adapters by default. The Tauri remote client is a workspace member but not a default member.

### 9.2 Writing an adapter

1. Copy `voicyAdapters/template` to a new directory and rename the package.
2. Connect with `voicy_protocol::connect_adapter_socket()`, send `Hello` with your id and stage, and transition to `IDLE`.
3. Run requests on a worker thread; handle `Cancel`, `Suspend`, `Resume`, and `Halt` on the reader side. Never hold a mutex across blocking socket or worker I/O.
4. Use the helpers in `voicyProtocol/src/helpers.rs` for runtime paths, PCM and WAV conversion, multipart bodies, and Python worker framing.
5. Release all model resources on `Suspend` and `Halt`.
6. Register the binary in `adapters.toml` and add a README.md in the crate following the format of the existing ones.

### 9.3 Adapter lifecycle

States: `LAZY`, `IDLE`, `BUSY`, `SUSPEND`, `DEAD`. Valid moves are `LAZY` to `IDLE`, `IDLE` to `BUSY` or `SUSPEND`, `BUSY` to `IDLE`, and any non-DEAD state to `HALT`. Entering `SUSPEND` from `BUSY` cancels active work first. The core assigns `DEAD` when a process exits unexpectedly and restarts primaries within configured limits.

## 10. Troubleshooting

### 10.1 The daemon does not start

- Run `voicy daemon` in a terminal to see the startup errors directly.
- Check `systemctl --user status voicyd.service` and `journalctl --user -u voicyd.service`.
- Confirm `~/.config/voicy/config.toml` parses as TOML.

### 10.2 An adapter does not appear

- `voicy adapter list` shows registered and active adapters; check `enabled` and the `bin_path` (absolute paths only, no tilde).
- `voicy log --tail 100` shows spawn and handshake errors.
- Run the binary directly to confirm it starts and connects. If no daemon is running it will fail to connect, which confirms the binary itself works.

### 10.3 No transcription or speech

- Confirm a primary adapter is enabled for the stage (`voicy adapter list`).
- Confirm model paths exist and are readable by the user running the daemon.
- For transcribe.cpp, confirm the adapter was built with `--features native`.
- `voicy test ping` verifies adapter readiness, including model preload time.

### 10.4 Audio problems

- Run `voicy calibrate` and adjust `audio.silence_threshold` in `config.toml`.
- Check the input device with `pw-record` or `arecord -l`. The daemon captures through PipeWire and ALSA.
- If speech is clipped at the start, disable ALSA suspend in WirePlumber:

```ini
# ~/.config/wireplumber/wireplumber.conf.d/51-disable-suspend.conf
monitor.alsa.rules = [
  {
    matches = [ { node.name = "~alsa_output.*" } ],
    actions = { update-props = { session.suspend-timeout-seconds = 0 } }
  }
]
```

### 10.5 Socket problems

If a stale socket is left behind, stop the daemon, remove `$XDG_RUNTIME_DIR/voicyAdapter.sock` and `$XDG_RUNTIME_DIR/voicy.sock`, and start the daemon again. The core recreates both.

## License

GNU General Public License version 3. See `LICENSE`.
