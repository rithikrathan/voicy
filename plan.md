# Voicy Feature Implementation Plan: Audio Isolation, Embedded Audio Datasets & Live STT Reload

## 1. Storage Requirements & Size Estimates

Voicy processes speech as **16 kHz, 16-bit mono** audio (optimal Whisper & VAD sample rate).
Because Voicy only records when you are actively talking (trimmed via arithmetic VAD and silence stripping):

| Format | Bitrate / Sec | 1 Hour of Speech | 10 Hours of Speech | 100 Hours (Massive ML Dataset) |
|---|---|---|---|---|
| **16-bit PCM WAV (with embedded INFO metadata)** | 32 KB/s (256 kbps) | ~115 MB | ~1.15 GB | ~11.5 GB |
| **FLAC (Lossless compressed)** | ~10-15 KB/s | ~36-54 MB | ~360-540 MB | ~3.6-5.4 GB |

> **Conclusion**: You **do NOT** need large storage. Even weeks of continuous daily voice dictation will easily fit in 1 to 5 GB.

---

## 2. Core Features & Architectural Changes

### Feature A: TTS Pause / Resume During STT (No Audio Collision)
* **Problem**: When user triggers speech-to-text, existing or incoming TTS audio playback speaks over the mic and interferes with transcription.
* **Solution**:
  1. Add `is_paused: Arc<AtomicBool>` and `pause()` / `resume()` methods to `TtsManager`.
  2. In `tts.rs`:
     - When `pause()` is called: call `sink.pause()` on the active Rodio sink and block the playback thread before pulling new jobs from `playback_rx`.
     - The **synthesis thread** keeps working in the background ahead of time, putting synthesized audio into `playback_rx` without dropping queue order.
     - When `resume()` is called: call `sink.play()` and unblock the playback loop to continue playing items one by one in strict FIFO order.
  3. In `main.rs`:
     - In `START` / `TOGGLE`: Call `tts.pause()` when recording starts.
     - In `STOP` / `TOGGLE` (finish) / `CANCEL`: Call `tts.resume()` once recording stops.

---

### Feature B: Audio Dataset Collection with Embedded Transcriptions
* **Problem**: Keeping track of separate audio files and text logs can get out of sync.
* **Solution**:
  1. Save trimmed 16 kHz audio chunks as standard WAV files inside a configurable directory (e.g., `~/.local/share/voicy/dataset/audio/`).
  2. Embed the Whisper transcript directly inside the WAV file header using standard **RIFF INFO chunks**:
     - `INAM` (Title / Transcription text)
     - `ICMT` (Comment / Metadata: timestamp, model used, duration)
  3. Standard audio tools (`ffprobe`, `mediainfo`, Python `soundfile`/`mutagen`, Audacity) can extract the transcript directly without sidecar files.
  4. Also append to the existing text transcription log file as normal for backward compatibility.

---

### Feature C: Separate Toggles for Audio and Text Logging
* **Problem**: Need to pause/resume voice recording dataset and text logging independently without daemon restarts.
* **Solution**:
  1. Add atomic flags in daemon shared state:
     - `log_audio_enabled: AtomicBool`
     - `log_text_enabled: AtomicBool`
  2. Add CLI subcommands & socket IPC:
     - `voicy dataset --audio on|off|status`
     - `voicy dataset --text on|off|status`
     - `voicy dataset status`

---

### Feature D: Live STT Model Hot-Reload
* **Problem**: Switching between `distil-small.en` (ultra-low latency) and `small.en` (higher accuracy) currently requires restarting the daemon.
* **Solution**:
  1. Make `WhisperEngine` in the worker thread reloadable via a control message on the worker channel:
     - `WorkerTask::ReloadModel { model_name: String }`
  2. Add CLI command:
     - `voicy model <name>` (e.g. `voicy model distil-small.en` or `voicy model small.en`)
     - `voicy model` (prints current active model and available models)
  3. Daemon reloads Whisper ONNX weights in the worker thread without dropping client connections or audio streams.

---

### Feature E: Config Schema Updates (`config.toml`)
Update `VoicyConfig` with a dedicated dataset section:
```toml
[dataset]
# Audio recording collection
audio_enabled = true
audio_dir = "~/.local/share/voicy/dataset/audio"
embed_transcript = true

# Text transcription logging
text_enabled = true
text_log_file = "/mnt/sda4/projects/tin/data/test_input.txt"
```
