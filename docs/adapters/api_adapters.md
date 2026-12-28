# Cloud & API Adapters

Setup, environment variables, multi-stage reuse, and exact `settings.*` keys for Voicy's HTTP API adapters.

All three API adapters connect as Unix socket clients via `voicy_protocol::connect_adapter_socket()`, execute HTTP calls on worker threads so `Ping`/`Cancel`/`Suspend`/`Halt` never block, and enforce valid `AdapterState` transitions.

---

## 1. OpenAI-Compatible Adapter (`voicy_openai_compat_adapter`)

- **Allowed Stages** (`--stage` or `VOICY_ADAPTER_STAGE`, default `TTS`):
  - `STT` → `POST {base_url}/audio/transcriptions` (multipart WAV upload)
  - `TTS` → `POST {base_url}/audio/speech` (streaming `pcm` or `wav`; streaming WAV header read handles split TCP reads)
  - `TextPreprocess` → `POST {base_url}/chat/completions`
  - `TextPostprocess` → `POST {base_url}/chat/completions`
- **Supported Providers**: OpenAI, Groq, OpenRouter, Ollama, LM Studio, llama.cpp, vLLM, or any OpenAI-compatible speech/chat server.
- **Settings Keys (`[adapters.settings]`)**:
  - `base_url` (string, default `"https://api.openai.com/v1"`)
  - `api_key_env` (optional string, default `"OPENAI_API_KEY"`; omit/`null`/empty for keyless local servers)
  - `model` (optional string; stage defaults: `"whisper-1"` STT, `"gpt-4o-mini-tts"` TTS, `"gpt-4o-mini"` chat)
  - `voice` (string, default `"alloy"`)
  - `response_format` (string, default `"pcm"`; `"wav"` is also parsed with streaming header detection)
  - `sample_rate` (u32, default `24000`; STT WAV headers use the incoming `AudioFrame.sample_rate` when > 0)
  - `language` (optional string, forwarded on STT)
  - `prompt` (optional string, forwarded on STT)
  - `system_prompt` (optional string, overrides stage default for `TextPreprocess`/`TextPostprocess`)
  - `temperature` (optional f32, forwarded on chat completions)
  - `timeout_secs` (u64, default `60`)
  - `extra_headers` (map of string → string)
  - `speed` (optional f32, forwarded on TTS)
- **Request `meta` overrides**: `model` (all stages), `voice` (TTS).

---

## 2. Deepgram Adapter (`voicy_deepgram_adapter`)

- **Allowed Stages** (`--stage` or `VOICY_ADAPTER_STAGE`, default `STT`):
  - `STT` → `POST {base_url}/listen` (`Authorization: Token ...`, `Content-Type: audio/wav`)
  - `TTS` → `POST {base_url}/speak` (`encoding=linear16&sample_rate=...&container=none`, streams until true EOF)
- **Settings Keys (`[adapters.settings]`)**:
  - `base_url` (string, default `"https://api.deepgram.com/v1"`)
  - `api_key_env` (string, default `"DEEPGRAM_API_KEY"`)
  - `stt_model` (string, default `"nova-2"`)
  - `tts_model` (string, default `"aura-asteria-en"`)
  - `language` (optional string, STT query param)
  - `smart_format` (bool, default `true`)
  - `punctuate` (bool, default `true`)
  - `sample_rate` (u32, default `24000`)
  - `timeout_secs` (u64, default `60`)
- **Request `meta` overrides**: `model` (STT), `voice` or `model` (TTS).

---

## 3. ElevenLabs Adapter (`voicy_elevenlabs_adapter`)

- **Allowed Stages** (`--stage` or `VOICY_ADAPTER_STAGE`, default `TTS`):
  - `TTS` → `POST {base_url}/text-to-speech/{voice_id}/stream?output_format=...` (`xi-api-key` header)
  - `STT` → `POST {base_url}/speech-to-text` (multipart WAV upload with unique boundary)
- **Settings Keys (`[adapters.settings]`)**:
  - `base_url` (string, default `"https://api.elevenlabs.io/v1"`)
  - `api_key_env` (string, default `"ELEVENLABS_API_KEY"`)
  - `voice_id` (string, default `"21m00Tcm4TlvDq8ikWAM"`)
  - `tts_model` (string, default `"eleven_flash_v2_5"`)
  - `stt_model` (string, default `"scribe_v1"`)
  - `language` (optional string, forwarded as `language_code` on STT)
  - `output_format` (string, default `"pcm_24000"`; supported: `pcm_16000`, `pcm_22050`, `pcm_24000`, `pcm_44100`)
  - `stability` (optional f32, sent in `voice_settings`)
  - `similarity_boost` (optional f32, sent in `voice_settings`)
  - `timeout_secs` (u64, default `60`)
- **Request `meta` overrides**: `voice` and `model` (TTS), `model` and `language` (STT).
