# Voicy Adapter Architecture & Lifecycle

Voicy uses a robust, out-of-process adapter architecture to isolate speech-to-text (STT), text-to-speech (TTS), text preprocessing, and text postprocessing engines from the main voice assistant daemon.

## Architecture Overview

- **Protocol**: `voicyProtocol` binary v1 over Unix domain sockets located at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp/voicyAdapter.sock` if unset, empty, or whitespace).
- **Lifecycle States**: Adapters progress through strict states:
  - `LAZY`: Initial state before initialization.
  - `IDLE`: Ready to accept requests.
  - `BUSY`: Actively processing audio or text.
  - `SUSPEND`: Temporarily suspended to conserve resources.
  - `HALT`: Shutting down.
- **Memory Release Guarantee**: Every local model adapter **frees 100% of model weights** and VRAM/RAM when transitioning to `SUSPEND` or `HALT` (by killing & reaping subprocesses, or dropping native `Model`/`Session` structures for Rust libraries like `transcribe.cpp`).

---

## Multi-Stage Adapter Reuse

A single multi-stage API binary (e.g., `voicy_openai_compat_adapter`, `voicy_deepgram_adapter`, `voicy_elevenlabs_adapter`) can be registered **multiple times** across different stages in your configuration. 

Specify the stage using:
1. CLI argument `--stage <Stage>` (highest priority)
2. Environment variable `VOICY_ADAPTER_STAGE`
3. Configuration file `stage = "..."`

Supported stages (case-insensitive): `STT`, `TTS`, `TextPreprocess`, `TextPostprocess`, `Test`.

> [!IMPORTANT]
> **Local models have dedicated adapters.** Every local model adapter (e.g., Kokoro, Zonos, Whisper, Transcribe.cpp) loads its weights directly in its dedicated binary rather than being grouped into the OpenAI-compatible adapter.

---

## Security & Secrets

API keys are **never** hardcoded in `adapters.toml`. Instead, adapters read keys from environment variables specified by the `api_key_env` setting. Export your secrets in your shell profile or systemd service unit.

---

## Management & Testing Commands

- **Test speech output**: `voicy test speak "Hello from Voicy"`
- **Reload adapters**: `voicy adapter reload`
- **Check daemon status**: `voicy status`
- **View logs**: `voicy log --tail 50`

---

## Documentation Index

- [Local TTS Adapters](local_tts.md)
- [Local STT Adapters](local_stt.md)
- [Cloud & API Adapters](api_adapters.md)
- [Configuration Template](adapters.example.toml)
