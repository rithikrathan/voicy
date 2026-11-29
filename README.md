<!-- Header Image Placeholder -->
<p align="center">
  <img src="assets/banner.png" alt="Voicy Banner" width="100%">
</p>

<h1 align="center">voicy</h1>

<p align="center">
  <strong>voicy is a verbal interaction unit for my personal agent that im working on</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL_v3-blue.svg" alt="License: GPL v3"></a>
  <img src="https://img.shields.io/badge/Rust-2021-orange.svg?logo=rust" alt="Rust Version">
  <img src="https://img.shields.io/badge/Platform-Linux%20(Wayland%2FX11)-informational.svg?logo=linux" alt="Platform Linux">
  <img src="https://img.shields.io/badge/Status-1.0.0_(insecure,_unoptimized)-red.svg" alt="Status">
</p>

<p align="center">
  <a href="https://github.com/rithikrathan/voicyClient"><strong>📱 Mobile Client (voicyClient)</strong></a> &bull;
  <a href="https://github.com/rithikrathan/mcp/tree/main/voicy-tts-mcp"><strong>🎙️ MCP Server (voicy-tts-mcp)</strong></a>
</p>

---

## What is Voicy?

Voicy is the verbal communication frontend for my autonomous agent stack on Linux. Instead of dealing with clunky web UIs, slow cloud APIs, or copy-pasting terminal logs, Voicy gives the agent an offline ear and voice:

- **Listen on demand**: Streams audio from PipeWire/ALSA, cuts dead air arithmetic-style, and transcribes locally using quantized Whisper models via `sherpa-onnx`.
- **Speak back**: Offline speech synthesis using Gradium Phonon-31M with 102 built-in voices. Audio generates in a background lookahead queue without freezing playback.
- **Inject text directly**: Types transcribed speech directly into targeted tmux panes, focused GUI windows via Wayland virtual keyboards, or the system clipboard.
- **Zero cloud lock-in**: Runs 100% locally on CPU without sending a single byte outside your machine.

---

## Features

- **Continuous Speech (No 30s Cap)**: Arithmetic energy-valley chunker slices audio at natural speech pauses into dense chunks ($\le 24$s) so you can dictate continuously without Whisper time limits.
- **tmux PTY Targeting**: Run `voicy target here` to lock voice input to a specific terminal pane. Text is pushed via `tmux send-keys` without stealing window focus.
- **Desktop Dictation**: Fallback to direct typing into active Wayland/X11 windows using `wtype` or `ydotool`.
- **Fast Lookahead TTS**: Pipelined audio generation keeps the next sentence ready ahead of time, ensuring smooth, instant speech delivery.
- **Media Player Auto-Pause**: Pauses active media players via `playerctl` when speaking or dictating, and resumes them cleanly when done.
- **Agent Macro Prompts (`/btw`)**: Dedicated agent mode formats transcriptions into actionable `/btw <instruction>` wrappers for terminal coding assistants.
- **Dataset Logging with Embedded Audio**: Optionally saves 16 kHz trimmed WAV audio samples with embedded RIFF INFO transcript metadata for offline model training and fine-tuning.

---

## System Dependencies

Make sure the following system packages and tools are installed on your Linux system:

```bash
# Arch Linux
sudo pacman -S alsa-lib pipewire clang playerctl wl-clipboard wtype

# Ubuntu / Debian
sudo apt-get install libasound2-dev libclang-dev playerctl wl-clipboard
```

Optional desktop typing tools:
- `wtype` (Wayland wlroots / Hyprland / Sway)
- `ydotool` (Generic Linux / GNOME Wayland)
- `xclip` / `xdotool` (X11 desktops)

---

## Models & Asset Setup

Voicy requires two offline models:

### 1. Speech-to-Text: Sherpa-ONNX Whisper
Download the INT8 quantized Distil-Whisper model:
- **`sherpa-onnx-whisper-distil-small.en`**: [Download from Hugging Face](https://huggingface.co/csukuangfj/sherpa-onnx-whisper-distil-small.en)

Place the extracted folder in one of the following paths:
```bash
~/.local/share/voicy/models/sherpa-onnx-whisper-distil-small.en/
# Or custom path: /mnt/sda4/models/sherpa-onnx/sherpa-onnx-whisper-distil-small.en/
```

### 2. Text-to-Speech: Phonon-31M
Download the quantized Gradium Phonon-31M model (`model.q8.gguf`):
- **Phonon 31M**: [Download from Hugging Face](https://huggingface.co/antigravity-ai/phonon-31m-en)

Place it in:
```bash
~/.local/share/voicy/models/phonon-31m-en/model.q8.gguf
# Or custom path: /mnt/sda4/models/phonon-31m-en/model.q8.gguf
```

---

## Quickstart

### 1. Build & Run Daemon
```bash
# Compile and start background daemon
cargo run --release -- daemon
```

### 2. Dictate & Route
```bash
# Push-to-talk: start recording, speak, then stop
voicy start
voicy stop

# Toggle recording (streams to active tmux pane or focused window)
voicy toggle

# Lock to current tmux pane
voicy target here

# Toggle agent instruction mode (/btw)
voicy toggle --btw
```

### 3. Text-to-Speech
```bash
# Synthesize text offline with default voice (Alba)
voicy tts "System online. Waiting for next instruction."

# Speak with specific voice
voicy tts "All tests passed cleanly." --voice Teddy

# Flush ongoing speech
voicy tts --queue-free
```

---

## Configuration (`~/.config/voicy/config.toml`)

```toml
active_model = "distil-small.en"

[audio]
sample_rate = 16000
silence_threshold = 0.003
timeout_seconds = 30

[output]
typing_delay_ms = 10
copy_to_clipboard = true
type_to_active_window = true

[dataset]
audio_enabled = false
audio_dir = "~/.local/share/voicy/dataset/audio"
embed_transcript = true
text_enabled = false

[tts]
engine = "phonon"
enabled = true
default_voice = "Alba"
```

---

## Sound Effects & Copyright Notice

The UI audio cues included in `src/assets/ui/` (`agentPop.mp3`, `delivered.mp3`, `timeout.mp3`) were collected from royalty-free public domain and Creative Commons community sound libraries (Pixabay, Freesound). 

Because I renamed the files during initial prototyping, I lost the original creator links and author tags. 

> [!IMPORTANT]
> If you are the original creator or copyright owner of any of these sound clips, please email me at **`rithikrathan.c@gmail.com`**! I will gladly credit your name and profile properly in this repository or remove the files immediately if you prefer.

---

## License

This project is licensed under the **GNU General Public License Version 3** ([GPL-3.0-only](LICENSE)).
