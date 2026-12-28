# Cloud & API Adapters

This guide covers setup, environment variables, multi-stage reuse, and settings for Voicy's cloud and API-backed adapters.

---

## 1. OpenAI-Compatible Adapter (`voicy_openai_compat_adapter`)

Supports multiple stages: `STT`, `TTS`, `TextPreprocess`, and `TextPostprocess`.

### Supported Providers & Endpoints
- **OpenAI**: `base_url = "https://api.openai.com/v1"`, `api_key_env = "OPENAI_API_KEY"`
- **Groq**: `base_url = "https://api.groq.com/openai/v1"`, `api_key_env = "GROQ_API_KEY"` (Whisper STT + Llama post-processing)
- **Local Endpoints** (Ollama, LM Studio, llama.cpp, vLLM): Keyless local setup where `api_key_env` is omitted, empty, or unset (e.g., `base_url = "http://localhost:11434/v1"`).
- **OpenRouter**: `base_url = "https://openrouter.ai/api/v1"`, `api_key_env = "OPENROUTER_API_KEY"`
- **Self-Hosted OpenAI-Compatible Speech/LLM servers**.

### Settings Keys (`settings.*`)
- `base_url`: API base URL endpoint.
- `model`: Model name (e.g., `gpt-4o-mini`, `whisper-1`, `llama-3.3-70b-versatile`).
- `api_key_env`: Environment variable name holding the API key (leave unset or empty for local keyless servers).

---

## 2. Deepgram Adapter (`voicy_deepgram_adapter`)

Supports stages: `STT` and `TTS`.

- **Environment Variable**: `DEEPGRAM_API_KEY`
- **Settings Keys (`settings.*`)**:
  - `model`: Model identifier (e.g., `nova-2` for STT, `aura-asteria-en` for TTS).
  - `api_key_env`: `"DEEPGRAM_API_KEY"`

---

## 3. ElevenLabs Adapter (`voicy_elevenlabs_adapter`)

Supports stages: `STT` and `TTS`.

- **Environment Variable**: `ELEVENLABS_API_KEY`
- **Settings Keys (`settings.*`)**:
  - `model`: Model identifier (e.g., `scribe_v1` for STT, `eleven_flash_v2_5` for streaming low-latency TTS with `pcm_24000` output).
  - `voice_id`: ElevenLabs voice ID string.
  - `api_key_env`: `"ELEVENLABS_API_KEY"`
