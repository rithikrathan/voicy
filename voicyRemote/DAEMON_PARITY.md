# Voicy Client <-> Daemon Contract (Android-Only STT/TTS + Local Dataset Dump)

**Branch**: `feat/android-only-dataset`

## 1. Speech Engines
- **Phone STT**: Android `SpeechRecognizer` (via `VoicyBridge.kt`).
  - API 33+ attempts `AudioRecord` PCM16 mono 16 kHz tee through `ParcelFileDescriptor.createPipe()` and `RecognizerIntent.EXTRA_AUDIO_SOURCE`.
  - Falls back to plain `SpeechRecognizer` on API < 33, `AudioRecord` initialization failure, or early `ERROR_AUDIO` / `ERROR_CLIENT` before any partial/final result.
- **Phone TTS**: Android `TextToSpeech` (via `VoicyBridge.kt`).
  - Synthesizes chunks with `synthesizeToFile(...)`, normalizes to mono 16-bit LE PCM, optionally saves locally with RIFF `LIST`/`INFO` metadata, and plays via streaming `AudioTrack` with immediate cancellation.
- Bundled Sherpa-ONNX Kotlin wrappers (`com.k2fsa`), `ptts`, and `jni` dependencies have been removed.

## 2. Optional WebSocket Auth (`ws_auth_token`)
- When `authToken` is non-empty:
  1. Connect to `ws://<host>:<port>?token=<url-encoded-token>`.
  2. Send `{ "type": "AUTH", "token": "<token>" }` as the very first frame in `ws.onopen` before `SET_TTS_ROUTING` and `refreshAll()`.

## 3. Local Dataset Storage & WAV Contract
- Stored under app-private `filesDir/dataset/` with `pending/stt/`, `pending/tts/`, `tmp/`, and atomic `dataset_index.json`.
- Container: mono, 16-bit signed little-endian PCM WAV. Accepted sample rates: `8000, 16000, 22050, 24000, 44100, 48000` Hz (native rate preserved).
- RIFF `LIST`/`INFO` subchunks (tag + `u32le(utf8.size + 1)` + UTF-8 bytes + `0x00` terminator + `0x00` pad byte if length odd):
  - `INAM`: final transcript (`raw` or user-edited for STT; spoken text for TTS)
  - `IART`: `"client_stt"` or `"client_tts"`
  - `ICRD`: ISO-8601 UTC timestamp
  - `ICMT`: compact JSON metadata (`schema_version`, `sample_id`, `source`, `created_at`, `raw_text`, `final_text`, `locale`, `voice`, `engine`, `target`, `session_id`, `sample_rate`, `channels`, `bits_per_sample`, `duration_ms`, `pcm_sha256`, `preprocessed`)
- `file_sha256` is NEVER embedded inside the WAV; it is stored in `dataset_index.json` and sent in `DATASET_SAMPLE_BEGIN`.

## 4. WebSocket Binary Chunked Dump Protocol
- Batches default to max `500` files / `500 MiB` (`524288000` bytes) and respect daemon limits returned in `DATASET_DUMP_READY`.
- Sequence per batch:
  1. Client -> `DATASET_DUMP_BEGIN` `{ dump_id, expected_count, total_bytes }`
  2. Daemon -> `DATASET_DUMP_READY` `{ dump_id, max_chunk_bytes, max_file_bytes, max_batch_files, max_batch_bytes }`
  3. Per sample:
     - Client -> `DATASET_SAMPLE_BEGIN` `{ dump_id, sample_id, source: "stt"|"tts", filename, size_bytes, file_sha256, sample_rate, duration_ms, created_at }`
     - Client -> raw binary `Uint8Array` chunks (`<= max_chunk_bytes`, default `65536`)
     - Client -> `DATASET_SAMPLE_END` `{ dump_id, sample_id }`
     - Daemon -> `DATASET_SAMPLE_ACK` `{ dump_id, sample_id, status: "staged_verified"|"already_exists_verified"|"failed", reason? }`
  4. Client -> `DATASET_DUMP_COMMIT` `{ dump_id }` (or `DATASET_DUMP_ABORT` if 0 staged / error)
  5. Daemon -> `DATASET_DUMP_ACK` `{ dump_id, verified: [{ sample_id, file_sha256, status }], failed: [{ sample_id, reason }] }`
- **Deletion invariant**: Delete a local sample ONLY when BOTH its `sample_id` AND exact `file_sha256` appear in `DATASET_DUMP_ACK.verified[]` with `status == "committed" || status == "already_exists_verified"`.
