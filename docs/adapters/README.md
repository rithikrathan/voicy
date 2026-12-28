# Adapter Guide

This guide explains how Voicy adapters work, how to configure them, and how to add models. Per-adapter settings are documented in the README.md inside each adapter directory under `voicyAdapters/`.

## 1. Architecture

### 1.1 Roles

The core owns the adapter socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` and listens on it. Adapters connect to it as clients. An adapter must never delete or bind that socket; doing so breaks every other adapter.

Communication uses the binary v1 protocol from `voicyProtocol`: an 18-byte little-endian header (magic, version, type, request id, flags, payload length) followed by the payload. Payloads are capped at 16 MiB.

### 1.2 Stages

| Stage | Direction | Cardinality | Purpose |
| --- | --- | --- | --- |
| `AudioPreprocess` | Listen | Zero or more, chained | Clean and trim captured audio before STT. |
| `STT` | Listen | Exactly one primary | Convert audio to text. |
| `TextPostprocess` | Listen | Zero or more, chained | Normalize transcribed text. |
| `Dispatch` | Listen | Zero or more, chained | Final delivery hooks such as logging. Core delivery to panes and windows always happens. |
| `TextPreprocess` | Speak | Zero or more, chained | Prepare text for synthesis. |
| `TTS` | Speak | Exactly one primary | Convert text to audio. |
| `AudioPostprocess` | Speak | Zero or more, chained | Adjust synthesized audio before playback. |
| `Test` | Either | Not primary | Probing and template development. |

### 1.3 Lifecycle

Each adapter process moves through `LAZY`, `IDLE`, `BUSY`, and `SUSPEND`. The core assigns `DEAD` after an unexpected exit and restarts primary adapters within its restart limits.

- `Init` carries the registration settings. Heavy adapters load models on `Preload` or on first request, per their `preload` setting.
- `Ping` is answered with `Pong` only when the adapter is idle; this is how readiness is probed.
- `Suspend` unloads models. Local model adapters must release all weights and worker processes on `Suspend` and `Halt`.
- `Cancel` carries a request id and aborts that request with error 499.
- `Halt` shuts the adapter down; primary adapters are respawned by the core, one-shot adapters are reaped.

While `BUSY`, further requests queue at the core and are dispatched when the adapter returns to `IDLE`.

### 1.4 Request metadata

Requests carry optional metadata that overrides settings per request. The common keys are `voice`, `model`, `language`, and `options` (free-form adapter-specific values). Each adapter README lists the keys it honours.

## 2. Configuration

Registration lives in `~/.config/voicy/adapters.toml`. See the root README section 4.3 for the entry fields and `adapters.example.toml` for a complete example covering every adapter.

### 2.1 Entry fields

| Field | Description |
| --- | --- |
| `name` | Unique registration name. Passed to the adapter as `VOICY_ADAPTER_ID`. |
| `bin_path` | Absolute path to the binary. Tilde expansion is not performed. |
| `stage` | Stage this registration serves. |
| `is_primary` | Whether this registration is the primary for its stage. |
| `enabled` | Disabled entries are never spawned. |
| `args` | Extra arguments. Multi-stage adapters take `--stage <Stage>`. |
| `env` | Extra environment variables for the process. |
| `settings` | Adapter-specific settings table. |
| `models.<alias>` | Named model entries, where supported. |

### 2.2 Multi-stage adapters

The OpenAI-compatible, Deepgram, and ElevenLabs binaries serve several stages. Register one entry per stage and select the stage with `args = ["--stage", "STT"]` or the `VOICY_ADAPTER_STAGE` environment variable. Priority is: `--stage` flag, then `VOICY_ADAPTER_STAGE`, then the binary default.

### 2.3 Secrets

Keys are read from the environment variable named by the `api_key_env` setting. Never write keys into `adapters.toml`. For keyless local servers (Ollama, LM Studio, llama.cpp, vLLM), point `base_url` at the local server and omit `api_key_env`.

## 3. Adding Models

### 3.1 Speech-to-text

- Whisper ONNX: one `adapters.models` entry per model directory, with `path` pointing at the extracted sherpa-onnx model. Select with `default_model` or per request.
- Transcribe.cpp: one GGUF file per entry (`path`), built with `--features native`.
- Vosk: one extracted model directory per entry (`path` or `model_dir`).
- Cloud STT: model names are strings; there is nothing to download.

### 3.2 Text-to-speech

- Phonon: one model directory per entry (`model_dir`), plus a shared `voices` directory with per-voice files.
- Kokoro, Nano Edge, Sano, Supertonic, Zonos-3: local model files or directories per their READMEs; voices are selected by name.
- Edge TTS and cloud TTS: no local files; voices are selected by name or id.

## 4. Adapter Catalog

Local speech-to-text:

- [Whisper ONNX](../../voicyAdapters/voicy_whisper_onnx_adapter/README.md) - sherpa-onnx Whisper.
- [Transcribe.cpp](../../voicyAdapters/voicy_transcribe_cpp_adapter/README.md) - ggml runtime.
- [Vosk](../../voicyAdapters/voicy_vosk_stt_adapter/README.md) - Vosk via Python worker.

Local text-to-speech:

- [Phonon](../../voicyAdapters/voicy_phonon_tts_adapter/README.md) - streaming ptts synthesis.
- [Edge TTS](../../voicyAdapters/voicy_edge_tts_adapter/README.md) - Microsoft Edge voices.
- [Kokoro](../../voicyAdapters/voicy_kokoro_tts_adapter/README.md), [Nano Edge](../../voicyAdapters/voicy_nano_edge_tts_adapter/README.md), [Sano](../../voicyAdapters/voicy_sanotts_adapter/README.md), [Supertonic](../../voicyAdapters/voicy_supertonic_tts_adapter/README.md) - Python-worker engines.
- [Zonos-3](../../voicyAdapters/voicy_zonos3_tts_adapter/README.md) - external server or CLI.

Cloud and API:

- [OpenAI-compatible](../../voicyAdapters/voicy_openai_compat_adapter/README.md) - STT, TTS, and chat stages.
- [Deepgram](../../voicyAdapters/voicy_deepgram_adapter/README.md) - STT and TTS.
- [ElevenLabs](../../voicyAdapters/voicy_elevenlabs_adapter/README.md) - TTS and STT.

Pipeline stages:

- [Audio preprocess](../../voicyAdapters/voicy_audio_pre_adapter/README.md), [Audio postprocess](../../voicyAdapters/voicy_audio_post_adapter/README.md), [Text preprocess](../../voicyAdapters/voicy_text_pre_adapter/README.md), [Text postprocess](../../voicyAdapters/voicy_text_post_adapter/README.md), [Dispatch](../../voicyAdapters/voicy_dispatch_adapter/README.md).

Reference:

- [Template](../../voicyAdapters/template/README.md) - starting point for new adapters.

Detailed group references: [Local TTS](local_tts.md), [Local STT](local_stt.md), [Cloud and API](api_adapters.md), [Configuration template](adapters.example.toml).

## 5. Writing an Adapter

1. Copy `voicyAdapters/template`.
2. Connect with `voicy_protocol::connect_adapter_socket()`, send `Hello` with id and stage, transition to `IDLE`.
3. Handle `Init`, `Ping`, requests, `Cancel`, `Suspend`, `Resume`, and `Halt`. Run work on a worker thread so control messages stay responsive.
4. Never hold a mutex across blocking socket or subprocess I/O. Clone the writer side for the worker.
5. Release all resources on `Suspend` and `Halt`; kill and reap child processes.
6. Reuse `voicyProtocol/src/helpers.rs` for runtime paths, PCM and WAV conversion, and Python worker framing (`tag(1B) + little-endian length(4B) + payload`).
7. Register the binary in `adapters.toml` and document it with a README in the same format as the existing adapter READMEs.

## 6. Management Commands

```bash
voicy adapter list
voicy adapter <name> reload
voicy adapter reload-config
voicy test ping
voicy test speak "Hello" --adapter <name> --oneshot
voicy status
voicy log --tail 50
```
