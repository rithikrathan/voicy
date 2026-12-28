# Voicy Adapter Expansion & VAD Extension Plan

Scope: Plan new `STT`, `TTS`, and `AudioPreprocess` (VAD) adapters using the existing `voicyProtocol` binary v1 framing, `adapters.toml` registry, and `voicy_<name < 15 chars>_adapter` naming convention.

---

## 1. Current Baseline (Verified in Codebase)

- `voicyCore` is pure adapter-only for `STT` and `TTS` (`95603b9`).
- `AudioPreprocess` already exists as an `AdapterStage` in [lib.rs](file:///mnt/sda4/projects/voicy/voicyProtocol/src/lib.rs#L97-L106) and supports `AdapterMode::Extend` and `AdapterMode::Override` ([lib.rs](file:///mnt/sda4/projects/voicy/voicyProtocol/src/lib.rs#L139-L149)).
- `request_audio_adapter` in [pipeline.rs](file:///mnt/sda4/projects/voicy/voicyCore/src/adapters/pipeline.rs#L304-L319) already returns `Result<(Vec<f32>, Option<Value>), String>` — so an `AudioPreprocess` adapter can already emit filtered PCM **plus** structured JSON metadata (`vad`).
- `voicyCore` already stores Silero weights at `/mnt/sda4/models/sherpa-onnx/silero_vad.onnx` (643 KB) and legacy VAD keys in `~/.config/voicy/config.toml` (`vad_model`, `vad_threshold`, `vad_min_silence_duration`, `vad_min_speech_duration`).
- Local `transcribe.cpp` Rust bindings exist at `/mnt/sda4/transcribe.cpp/bindings/rust/transcribe-cpp`.
- `AdapterEntry::to_spec()` in [adapter_config.rs](file:///mnt/sda4/projects/voicy/voicyCore/src/adapters/adapter_config.rs#L69-L99) forwards `settings` and `models` verbatim into `Init` JSON.

Current gap in `voicyCore` for per-model VAD tuning and metadata forwarding:
- `PipelineRouter::preprocess_audio` ([pipeline.rs](file:///mnt/sda4/projects/voicy/voicyCore/src/adapters/pipeline.rs#L437-L445)) currently does not accept per-model `vad` override metadata and discards the `Option<Value>` returned by `request_audio_adapter`.
- `PipelineRouter::transcribe` does not receive the `AudioPreprocess` output metadata (`vad`) to attach onto `CoreMsg::RequestAudio { audio, meta }`.

---

## 2. `AudioPreprocess` Extension Adapter — VAD (`voicy_silero_vad_adapter`)

Stage: `AudioPreprocess` (`mode = "Extend"` default, or `"Override"` to replace built-in RMS trimming in `stt/preprocess.rs`).
Crate name: `voicyAdapters/voicy_silero_vad_adapter` (`silero_vad` = 10 chars).

### Why `Extend` vs `Override`
- **`Extend`** (recommended default): runs built-in DSP (`stt/preprocess.rs`: 80 Hz HPF, peak norm, optional pause compression) first, then passes the cleaned 16 kHz mono `F32LE` buffer into `voicy_silero_vad_adapter` for neural speech gating, segment timestamps, and optional silence stripping.
- **`Override`**: skips built-in RMS silence trimming and lets Silero VAD own all speech boundary trimming (useful in noisy cafes/fans where RMS triggers false positives).

### Runtime Contract (Reusing `voicyProtocol` v1)
1. **Input**: `CoreMsg::RequestAudio { req_id, audio: AudioFrame (16kHz, mono, F32LE), meta }`
   - `meta.vad`: resolved merged VAD tuning object (see Section 3).
   - `meta.stt_adapter` / `meta.stt_model`: optional context identifying the downstream STT target.
2. **Processing** (swappable backend trait inside adapter so future VADs share the exact same contract):
   - Initial backend: **Silero VAD** (`silero_vad.onnx` via `sherpa-rs` or `ort` ONNX Runtime).
   - Future drop-in backends (same stage & schema, per `origin/agent-audit:docs/features_future_topics.md`):
     - `voicy_webrtc_vad_adapter` (`webrtc_vad` = 10 chars) — ultra-light, zero-ML fallback.
     - `voicy_ten_vad_adapter` (`ten_vad` = 7 chars) — low-latency neural alternative.
3. **Output**:
   - Filtered PCM chunks via `ResponseAudio` (`F32LE`, 16 kHz, mono).
   - Final `meta` JSON attached to the trailing `FLAG_STREAM_END` frame:
     ```json
     {
       "vad": {
         "backend": "silero",
         "has_speech": true,
         "speech_ms": 2340,
         "input_ms": 3800,
         "speech_ratio": 0.616,
         "segments": [
           { "start_ms": 180, "end_ms": 1420, "max_prob": 0.96 },
           { "start_ms": 1760, "end_ms": 2860, "max_prob": 0.91 }
         ],
         "params": {
           "threshold": 0.45,
           "min_silence_duration": 0.7,
           "min_speech_duration": 0.4,
           "speech_pad_ms": 120,
           "window_size": 512,
           "action": "trim"
         }
       }
     }
     ```
4. **Core short-circuit & forwarding (`voicyCore/src/adapters/pipeline.rs` + `daemon/worker.rs`)**:
   - Resolve active STT adapter's model `vad` overrides before invoking `preprocess_audio`.
   - Change `preprocess_audio` to return `(Vec<f32>, Option<Value>)` and accept `req_meta: Option<Value>`.
   - If `vad.has_speech == false` and effective `drop_silent_chunks == true`: skip STT call completely (saves compute on local models and avoids wasted/hallucinated paid API calls on Groq/Google/NVIDIA NIM).
   - Otherwise pass returned `vad` metadata directly into `PipelineRouter::transcribe(..., vad_meta)`, which attaches it under `meta.vad` on `CoreMsg::RequestAudio` to the STT adapter.
   - If the VAD adapter crashes or times out, fall back gracefully to built-in `stt::preprocess::process_audio` with `vad_meta = None` (consistent with existing `AudioPreprocess` fallback behavior).

### Optional `voicyCore` Config Flow for Per-Model VAD Tuning
Precedence (lowest to highest):
1. `voicy_silero_vad_adapter` compiled defaults
2. `[adapters.settings]` on the `silero_vad` entry in `adapters.toml`
3. `[adapters.settings.vad]` on the active `STT` adapter entry in `adapters.toml`
4. `[adapters.models."<alias>".vad]` on the active `STT` model entry in `adapters.toml`
5. Per-request `meta.vad` override (CLI / remote / MCP)

Supported fine-tuning fields under `vad`:
- `enabled: bool` (lets a specific model disable VAD cleanly without skipping all of `AudioPreprocess`, e.g., models with strong built-in endpointing)
- `backend: Option<String>` (selects a named VAD adapter if multiple exist)
- `model_path: Option<PathBuf>` (e.g., `silero_vad.onnx` path override)
- `threshold: f32` (`0.0..=1.0`, speech probability trigger)
- `neg_threshold: Option<f32>` (hysteresis release threshold, defaults to `threshold - 0.15`)
- `min_speech_duration: f32` (seconds; drops clicks/breaths)
- `min_silence_duration: f32` (seconds; split/trim gap)
- `max_speech_duration: Option<f32>` (seconds; cap chunk size for Whisper 30s or cloud API limits)
- `speech_pad_ms: u32` (leading/trailing safety margin around detected spans)
- `window_size: usize` (`512` samples at 16 kHz = 32 ms for Silero)
- `action: "trim" | "annotate" | "mask"` (`trim` strips non-speech, `annotate` forwards untouched PCM with `segments`, `mask` zeroes non-speech to preserve original timing)
- `drop_silent_chunks: bool` (short-circuit `STT` when `has_speech == false`)
- `min_speech_ratio: Option<f32>` (minimum speech fraction to dispatch to paid cloud STT)
- `sample_rate: u32` (default `16000`)

Example `adapters.toml` snippet showing two models under one STT adapter with distinct VAD profiles:
```toml
[[adapters]]
name = "silero_vad"
bin_path = "/home/rithik/.local/bin/voicy_silero_vad_adapter"
stage = "AudioPreprocess"
mode = "Extend"
is_primary = true
enabled = true
idle_timeout_secs = 120
request_timeout_secs = 15

[adapters.settings]
model_path = "/mnt/sda4/models/sherpa-onnx/silero_vad.onnx"
threshold = 0.45
min_silence_duration = 0.7
min_speech_duration = 0.4
speech_pad_ms = 120
window_size = 512
action = "trim"
drop_silent_chunks = true

[[adapters]]
name = "whisper_onnx"
bin_path = "/home/rithik/.local/bin/voicy_whisper_onnx_adapter"
stage = "STT"
is_primary = true
enabled = true

[adapters.models."distil-small.en".vad]
threshold = 0.45
min_silence_duration = 0.6
max_speech_duration = 24.0

[adapters.models."small.en".vad]
threshold = 0.40
speech_pad_ms = 160
action = "annotate"

# Example cloud STT overriding VAD aggressively to save tokens/requests
[[adapters]]
name = "groq_stt"
bin_path = "/home/rithik/.local/bin/voicy_openai_stt_adapter"
stage = "STT"
is_primary = false
enabled = true

[adapters.settings.vad]
threshold = 0.55
min_speech_duration = 0.5
min_speech_ratio = 0.15
action = "trim"
drop_silent_chunks = true
```

Validation rules:
- Reject `threshold` outside `(0.0, 1.0]`, negative durations, or `window_size` unsupported by backend (e.g., Silero 16 kHz expects `512`).
- Unknown keys in `[...vad]` warn clearly rather than panicking so future VAD backends can add engine-specific knobs.
- `voicyCore` checks `skip_stages` first; if an STT adapter sets `skip_stages = ["AudioPreprocess"]`, VAD is bypassed completely.

---

## 3. STT Adapter Lineup (`stage = "STT"`, `voicy_<name < 15 chars>_adapter`)

All STT adapters receive 16 kHz mono PCM + optional `meta.vad` (using `meta.vad.segments` when present, e.g., to split >24s utterances or skip non-speech segments, and ignoring `meta.vad` cleanly when absent).

### A. Local / Offline / Lightweight
1. **`voicy_transcribe_adapter`** (`transcribe` = 10 chars) — from `STT_rework:stt_rework.md`
   - Backend: `transcribe-cpp` (`/mnt/sda4/transcribe.cpp/bindings/rust/transcribe-cpp`) with Cargo features `cpu` (default), `vulkan`, `cuda`, `rocm`.
   - Format: single `.gguf` model files via `transcribe_cpp::Model::load(&path)?.session()?`.
   - Lifecycle: primary/auxiliary, drops model on `Suspend` to free RAM/VRAM.
   - Multi-model registry: `[adapters.models.<alias>]` with `path`, `backend`, `language`, `threads`, `vad`.
2. **`voicy_vosk_adapter`** (`vosk` = 4 chars) — ultra-lightweight CPU option
   - Backend: Vosk (`vosk` crate or `libvosk` C API; small EN model ~40–50 MB RAM, fast cold start < 1s).
   - Trade-off: much lower accuracy than Whisper/Parakeet on technical jargon or accents, but runs comfortably on low-power hardware and supports custom vocabulary/grammar restriction (great for voice command triggers).
   - Best used with `action = "trim"` or grammar JSON in `[adapters.models.<alias>]`.
3. **`voicy_zipformer_adapter`** (`zipformer` = 9 chars) — from `origin/agent-audit:docs/features_future_topics.md`
   - Backend: `sherpa-rs` online streaming transducer (`OnlineRecognizer` / Zipformer / Paraformer).
   - Goal: sub-100ms token-by-token partial transcription.
   - Note: requires checking whether partial hypothesis updates should stream as `ResponseText` chunks (or commit on `FLAG_STREAM_END`); document as a follow-up flag in `meta`.
4. **Optional Lightweight Evaluation**: **`voicy_moonshine_adapter`** (`moonshine` = 9 chars)
   - Moonshine Tiny/Base ONNX — very small footprint (~27M–61M params), low latency on short utterances.

### B. Online / Cloud STT Adapters
Security & reliability conventions shared across all cloud STT adapters:
- API keys come **only** from environment variables referenced by name (`api_key_env = "GROQ_API_KEY"`), never plaintext in `adapters.toml`.
- Default `is_primary = false` (invoke on demand via `Auxiliary` or `OneShot`, or explicitly promote to primary).
- Use `meta.vad.has_speech == false` short-circuiting plus `min_speech_ratio` to avoid paying for/uploading silent clips.
- Encode PCM in memory to WAV (16 kHz mono `I16LE`) or FLAC before HTTP upload — zero temp files written to disk unless debug mode enabled.
- Bounded retries with exponential backoff on HTTP `429` / `5xx` / transient network failures; respect `CoreMsg::Cancel` by aborting the HTTP request cleanly.

1. **`voicy_openai_stt_adapter`** (`openai_stt` = 10 chars) — **Shared OpenAI-compatible adapter**
   - Single binary covers **Groq** (`https://api.groq.com/openai/v1/audio/transcriptions`, `whisper-large-v3-turbo`, `whisper-large-v3`), **OpenAI** (`whisper-1`, `gpt-4o-mini-transcribe`, `gpt-4o-transcribe`), **Fireworks**, **DeepInfra**, and self-hosted `faster-whisper-server` / `vLLM` endpoints via `base_url` + `api_key_env`.
   - Register Groq as `[[adapters]] name = "groq_stt"` pointing to `voicy_openai_stt_adapter` (zero duplicated crates!).
   - Settings: `base_url`, `api_key_env`, `default_model`, `language`, `prompt` (bias vocabulary!), `temperature`, `timeout_secs`, `audio_format` (`wav` | `flac`), `max_retries`.
2. **`voicy_google_stt_adapter`** (`google_stt` = 10 chars)
   - Supports two selectable modes under `settings.provider`:
     - `"cloud_stt_v2"`: Google Cloud Speech-to-Text v2 (`Chirp 2` / `latest_long`), `GOOGLE_APPLICATION_CREDENTIALS` or bearer token env var, `project_id`, `location`.
     - `"gemini"`: Gemini `generateContent` audio transcription (`GEMINI_API_KEY`, configurable model ID), supports custom formatting/punctuation prompt.
3. **`voicy_nvidia_nim_adapter`** (`nvidia_nim` = 10 chars)
   - Targets NVIDIA NIM ASR endpoints (Parakeet TDT / Canary / Whisper NIM) — both hosted (`integrate.api.nvidia.com`) and self-hosted local NIM containers (`base_url` override).
   - Supports REST/OpenAI-compatible endpoint where exposed, plus optional gRPC/Riva feature flag (`riva-asr`) for streaming Parakeet NIM.
   - Auth via `api_key_env = "NVIDIA_API_KEY"` (optional for local unauthenticated NIM).
4. **Optional Additional Cloud Adapter**: **`voicy_deepgram_adapter`** (`deepgram` = 8 chars)
   - Deepgram Nova-2/Nova-3 REST (`DEEPGRAM_API_KEY`), low latency, strong punctuation/diarization hints.

---

## 4. TTS Adapter Lineup (`stage = "TTS"`, `voicy_<name < 15 chars>_adapter`)

All targets from `TTS_rework:tts_rework.md`, streaming PCM (`F32LE`) + supporting `missing_voice_policy = "fallback" | "error"`:

1. **`voicy_phonon_tts_adapter`** *(already implemented — extend config)*
   - Add **Gradium Phonon 40M EN** (`gradium/phonon-40m-en`) as a second `[adapters.models."phonon-40m-en"]` entry alongside `phonon-31m-en`. No new crate needed unless model layout diverges from `ptts`.
2. **`voicy_kokoro_adapter`** (`kokoro` = 6 chars)
   - **Kokoro 82M** (`hexgrad/Kokoro-82M`) via ONNX Runtime (`kokoro-onnx` / `ort` + espeak-ng phonemizer or sherpa-onnx TTS).
   - High priority: tiny (~82M), fast CPU inference, strong voice quality, completely offline.
3. **`voicy_nano_edge_adapter`** (`nano_edge` = 9 chars)
   - **Nano Edge TTS Standalone** (`drmhse/nano-edge-tts-standalone`) — inspect whether it replaces external Python `edge-tts` CLI + `ffmpeg` subprocess overhead with a native/standalone runtime.
4. **`voicy_supertonic_adapter`** (`supertonic` = 10 chars)
   - **Supertonic** (`supertone-oss-archive/supertonic-py`) — inspect ONNX export / Rust `ort` feasibility vs Python subprocess worker (like `edge_tts` pattern).
5. **`voicy_sano_tts_adapter`** (`sano_tts` = 8 chars)
   - **sanoTTS** (`ampixa/sanoTTS`) — evaluate weight format, CPU latency, and license before deciding native Rust vs subprocess bridge.
6. **`voicy_zonos3_adapter`** (`zonos3` = 6 chars)
   - **Zyphra ZONOS3-Mini** (`Zyphra/ZONOS3-Mini`) — evaluate hardware requirements (likely GPU/Vulkan/heavy CPU) and voice-cloning metadata keys under `meta.options`.

---

## 5. Shared Adapter Crate Utility (Recommended Before Adding 4+ Crates)

Before creating multiple new crates, extract only the minimal repeated protocol boilerplate (lifecycle loop, `transition_if_state`, `send_adapter`, `MissingVoicePolicy`, `PcmChunker`, `AudioFrame` F32/I16 decode, WAV encoder) into a tiny `voicyAdapters/voicy_adapter_sdk` library crate (or keep helpers scoped to avoid bloat — note this matches `refactor_plan.md` Phase 3 without pulling unrelated refactors in).

---

## 6. Phased Implementation Sequence

- **Phase A — VAD Metadata & Per-Model Tuning Contract (`voicyCore`)**
  1. Add `vad` override resolution in `voicyCore/src/adapters/adapter_config.rs` / `pipeline.rs` (`[adapters.models.<alias>.vad]` -> `[adapters.settings.vad]` -> VAD adapter defaults).
  2. Update `PipelineRouter::preprocess_audio` to accept `req_meta` and return `(Vec<f32>, Option<Value>)`.
  3. Add silent-chunk short-circuit (`has_speech == false && drop_silent_chunks`) and pass `vad` JSON into `PipelineRouter::transcribe`.
  4. Unit test precedence merging, silent-chunk short-circuit, `skip_stages`, and fallback on VAD failure.

- **Phase B — `voicy_silero_vad_adapter`**
  1. Implement Silero ONNX VAD (`silero_vad.onnx`), honoring `threshold`, `neg_threshold`, `min_speech_duration`, `min_silence_duration`, `max_speech_duration`, `speech_pad_ms`, `window_size`, `action` (`trim` | `annotate` | `mask`).
  2. Emit structured `meta.vad` JSON + `F32LE` PCM chunks; unload ONNX session on `Suspend`.
  3. Benchmark latency (target < 3 ms CPU per 30 ms frame) and verify end-to-end forwarding into `voicy_whisper_onnx_adapter`.

- **Phase C — Cloud STT (`voicy_openai_stt_adapter`, covering Groq + OpenAI + local OpenAI-compatible)**
  1. Shared WAV/FLAC in-memory encoder, `api_key_env` lookup, retry/backoff, `Cancel` abort.
  2. Register `groq_stt` (`whisper-large-v3-turbo`) with aggressive `vad` trimming; test `OneShot` and `Auxiliary` modes.
  3. Follow with `voicy_google_stt_adapter` and `voicy_nvidia_nim_adapter` reusing the same HTTP/retry/VAD-short-circuit pattern.

- **Phase D — Local STT Expansion**
  1. `voicy_transcribe_adapter` using local `/mnt/sda4/transcribe.cpp/bindings/rust/transcribe-cpp` (CPU first, optional Vulkan feature).
  2. `voicy_vosk_adapter` for ultra-lightweight/grammar-constrained CPU dictation.
  3. Prototype `voicy_zipformer_adapter` for streaming partial transcripts (confirm protocol handling for incremental `ResponseText` updates first).

- **Phase E — TTS Expansion**
  1. Add `phonon-40m-en` model profile to `voicy_phonon_tts_adapter` and benchmark TTFA/RTF vs `phonon-31m-en`.
  2. Implement `voicy_kokoro_adapter` (primary offline alternative).
  3. Prototype/benchmark `voicy_nano_edge_adapter`, `voicy_supertonic_adapter`, `voicy_sano_tts_adapter`, and `voicy_zonos3_adapter` in that order (lightest/most practical first).

---

## 7. Verification Checklist (Per New Adapter)

- Naming obeys `voicy_<name < 15 chars>_adapter`.
- Passes `Hello` stage validation, `Init` config validation (fails cleanly on missing model/env var), `Ping`/`Pong`, `Suspend`/`Resume` RSS release, `Cancel`, and `Halt` (zero orphan child processes or leaked FDs).
- For `STT`: handles missing `meta.vad` gracefully **and** respects `meta.vad.segments` when present; unit tests verify JSON config parsing and audio edge cases (empty, silence, stereo/I16 downmix).
- For `AudioPreprocess` VAD: verified with `Extend` and `Override`, `action = trim | annotate | mask`, silent-chunk short-circuit, and fallback to built-in `stt/preprocess.rs` when killed mid-request.
- For `TTS`: supports `missing_voice_policy` (`fallback` default / `error`), streams `F32LE` PCM with final `FLAG_STREAM_END`, and never blocks daemon socket during synthesis.
- Smoke-tested and profiled using the workflow in [perfplan.md](file:///mnt/sda4/projects/voicy/docs/perfplan.md).
