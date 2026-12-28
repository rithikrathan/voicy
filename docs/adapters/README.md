# Voicy Adapter Architecture & Lifecycle

Voicy isolates speech-to-text (STT), text-to-speech (TTS), audio pre/post-processing, text pre/post-processing, and dispatch into standalone subprocess binaries managed by `voicyCore`.

## Architecture Overview

- **Protocol**: `voicyProtocol` binary v1 framing (18-byte little-endian header beginning with `VP`, `MAX_PAYLOAD_LEN = 16 MiB`).
- **Socket Ownership**: `voicyCore` creates and listens on `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp/voicyAdapter.sock` when unset or blank). Every adapter MUST connect as a client via `voicy_protocol::connect_adapter_socket()` — never remove or bind the socket.
- **Shared Adapter Helpers (`voicyProtocol/src/helpers.rs`)**: Zero-dependency helpers re-exported from `voicy_protocol` provide `get_runtime_dir()`, `adapter_socket_path()`, `adapter_id()`, `parse_adapter_stage()`, `connect_adapter_socket()`, PCM/WAV conversion & parsing (`decode_pcm_mono_f32()`, `decode_pcm_mono_i16()`, `encode_mono_i16_le_bytes()`, `encode_mono_i16_wav()`, `parse_wav_header()`, `align_i16_chunk()`, `flush_i16_carry()`), multipart encoding (`make_multipart_boundary()`, `build_multipart_wav()`), and Python worker framing (`read_tagged_frame_le()`).
- **Lifecycle States**:
  - `LAZY` → `IDLE` | `HALT`
  - `IDLE` → `BUSY` | `SUSPEND` | `HALT`
  - `BUSY` → `IDLE` | `HALT`
  - `SUSPEND` → `IDLE` | `HALT`
  - `DEAD` (assigned by `voicyCore` on unexpected EOF or process exit)
  - When `Suspend` arrives while `BUSY`, adapters cancel active work, emit `Error(499)` + `IDLE`, then transition `IDLE` → `SUSPEND` (never `BUSY` → `SUSPEND`).
- **Memory Release Guarantee**: Every local model adapter **frees 100% of model weights** and VRAM/RAM on `SUSPEND` and `HALT` (killing and reaping worker/server subprocesses, or dropping native `Model`/`Session` handles for `voicy_transcribe_cpp_adapter`).
- **Python Worker Framing**:
  - TTS workers (`kokoro`, `nano_edge`, `sanotts`, `supertonic`): newline-delimited JSON commands on stdin; responses on stdout framed as `tag(1B) + len_le(4B, little-endian <I) + payload`, where tags are `J` (JSON control response), `A` (raw `F32LE` mono PCM chunk), and `E` (end-of-stream JSON with `ok`, optional `error`, and `sample_rate`).
  - Vosk STT worker (`voicy_vosk_stt_adapter/python/worker.py`): newline-delimited JSON commands on stdin followed by `byte_len` raw `I16LE` mono PCM bytes for `transcribe`; newline-delimited JSON responses on stdout.

---

## Multi-Stage Adapter Reuse

Multi-stage API binaries (`voicy_openai_compat_adapter`, `voicy_deepgram_adapter`, `voicy_elevenlabs_adapter`) can be registered multiple times across different stages in `~/.config/voicy/adapters.toml`.

Stage resolution priority (handled by `voicy_protocol::parse_adapter_stage()`):
1. CLI flag `--stage <Stage>` or `--stage=<Stage>` (highest priority)
2. Environment variable `VOICY_ADAPTER_STAGE`
3. Adapter binary default

Common environment variables:
- `VOICY_ADAPTER_ID`: Overrides the adapter's reported `Hello.id` / `Pong.name`.
- `VOICY_ADAPTER_STAGE`: Stage override for multi-stage adapters.
- `XDG_RUNTIME_DIR`: Directory containing `voicyAdapter.sock` (defaults to `/tmp` if unset or blank).
- Worker script overrides: `VOICY_KOKORO_WORKER`, `VOICY_NANO_EDGE_WORKER`, `VOICY_SANOTTS_WORKER`, `VOICY_SUPERTONIC_WORKER`, `VOICY_VOSK_WORKER`.
- `VOICY_PYTHON_BIN`: Default Python executable fallback in `voicy_kokoro_tts_adapter` when `settings.python_bin` is not set.

---

## Security & Secrets

API keys are **never** hardcoded in `adapters.toml`. Adapters read keys from the environment variable named by `settings.api_key_env`. Leave `api_key_env` unset or empty (or `null` in JSON) for keyless local OpenAI-compatible servers (Ollama, LM Studio, llama.cpp, vLLM).

---

## Management & Testing Commands

- **List adapters**: `voicy adapter list`
- **Reload an adapter**: `voicy adapter <name> reload`
- **Test speech output**: `voicy test speak "Hello from Voicy"`
- **Check daemon status**: `voicy status`
- **View live logs**: `voicy log --tail 50`

---

## Documentation Index

- [Local TTS Adapters](local_tts.md)
- [Local STT Adapters](local_stt.md)
- [Cloud & API Adapters](api_adapters.md)
- [Configuration Template (`adapters.example.toml`)](adapters.example.toml)
