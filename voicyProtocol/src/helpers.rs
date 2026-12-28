//! Shared zero-dependency runtime, socket, PCM/WAV, multipart, and worker framing helpers
//! for Voicy adapters.

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;

use crate::{AdapterStage, AudioFrame, SampleFormat, MAX_PAYLOAD_LEN};

static BOUNDARY_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `$XDG_RUNTIME_DIR` if set and non-blank, otherwise `/tmp`.
pub fn get_runtime_dir() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => PathBuf::from("/tmp"),
    }
}

/// Returns the canonical Unix socket path owned by `voicyCore` (`<runtime_dir>/voicyAdapter.sock`).
pub fn adapter_socket_path() -> PathBuf {
    get_runtime_dir().join("voicyAdapter.sock")
}

/// Returns `VOICY_ADAPTER_ID` if set and non-blank, otherwise `default`.
pub fn adapter_id(default: &str) -> String {
    std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Parses a stage string case-insensitively (accepting common aliases).
pub fn parse_stage_str(raw: &str) -> Option<AdapterStage> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "test" => Some(AdapterStage::Test),
        "audiopreprocess" | "audio_preprocess" | "audio-preprocess" => {
            Some(AdapterStage::AudioPreprocess)
        }
        "stt" | "speechtotext" | "speech_to_text" | "speech-to-text" => Some(AdapterStage::STT),
        "textpreprocess" | "text_preprocess" | "text-preprocess" | "preprocess" => {
            Some(AdapterStage::TextPreprocess)
        }
        "textpostprocess" | "text_postprocess" | "text-postprocess" | "postprocess" => {
            Some(AdapterStage::TextPostprocess)
        }
        "dispatch" => Some(AdapterStage::Dispatch),
        "tts" | "texttospeech" | "text_to_speech" | "text-to-speech" => Some(AdapterStage::TTS),
        "audiopostprocess" | "audio_postprocess" | "audio-postprocess" => {
            Some(AdapterStage::AudioPostprocess)
        }
        _ => None,
    }
}

/// Pure helper resolving stage from explicit args and optional env value.
/// Priority: CLI `--stage <val>` / `--stage=<val>` > `env_val` > `default`.
/// Values not present in `allowed` are ignored with a stderr warning.
pub fn parse_adapter_stage_from(
    args: &[String],
    env_val: Option<&str>,
    default: AdapterStage,
    allowed: &[AdapterStage],
) -> AdapterStage {
    let mut cli_stage = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--stage" {
            if let Some(val) = args.get(i + 1) {
                cli_stage = Some(val.as_str());
                i += 2;
                continue;
            }
        } else if let Some(val) = args[i].strip_prefix("--stage=") {
            cli_stage = Some(val);
        }
        i += 1;
    }

    let raw_opt = cli_stage.or(env_val.filter(|s| !s.trim().is_empty()));
    let Some(raw) = raw_opt else {
        return default;
    };

    match parse_stage_str(raw) {
        Some(stage) if allowed.contains(&stage) => stage,
        Some(stage) => {
            eprintln!(
                "[adapter] Stage {:?} ('{}') is not allowed for this adapter; defaulting to {:?}",
                stage, raw, default
            );
            default
        }
        None => {
            eprintln!(
                "[adapter] Invalid stage '{}'; defaulting to {:?}",
                raw, default
            );
            default
        }
    }
}

/// Resolves the adapter stage using process CLI args (`--stage`), `VOICY_ADAPTER_STAGE`, or `default`.
pub fn parse_adapter_stage(default: AdapterStage, allowed: &[AdapterStage]) -> AdapterStage {
    let args: Vec<String> = std::env::args().collect();
    let env_val = std::env::var("VOICY_ADAPTER_STAGE").ok();
    parse_adapter_stage_from(&args, env_val.as_deref(), default, allowed)
}

/// Connects as a client to `voicyCore`'s Unix socket (`adapter_socket_path()`).
/// Adapters must never remove or bind this socket.
#[cfg(unix)]
pub fn connect_adapter_socket() -> io::Result<UnixStream> {
    let path = adapter_socket_path();
    connect_adapter_socket_at(&path)
}

/// Connects as a client to the given Unix socket path.
#[cfg(unix)]
pub fn connect_adapter_socket_at(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}

/// Decodes an `AudioFrame` (`I16LE` or `F32LE`) into mono `f32` samples in approximately `[-1.0, 1.0]`.
pub fn decode_pcm_mono_f32(frame: &AudioFrame) -> Result<Vec<f32>, String> {
    if frame.channels == 0 {
        return Err("Invalid channel count: 0".to_string());
    }
    let ch = frame.channels as usize;

    match frame.format {
        SampleFormat::F32LE => {
            if frame.samples.len() % 4 != 0 {
                return Err("F32LE audio buffer length is not a multiple of 4".to_string());
            }
            let total = frame.samples.len() / 4;
            if total % ch != 0 {
                return Err("F32LE sample count is not divisible by channel count".to_string());
            }
            let frames = total / ch;
            let mut out = Vec::with_capacity(frames);
            for frame_bytes in frame.samples.chunks_exact(4 * ch) {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let off = c * 4;
                    sum += f32::from_le_bytes([
                        frame_bytes[off],
                        frame_bytes[off + 1],
                        frame_bytes[off + 2],
                        frame_bytes[off + 3],
                    ]);
                }
                out.push(sum / ch as f32);
            }
            Ok(out)
        }
        SampleFormat::I16LE => {
            if frame.samples.len() % 2 != 0 {
                return Err("I16LE audio buffer length is not a multiple of 2".to_string());
            }
            let total = frame.samples.len() / 2;
            if total % ch != 0 {
                return Err("I16LE sample count is not divisible by channel count".to_string());
            }
            let frames = total / ch;
            let mut out = Vec::with_capacity(frames);
            for frame_bytes in frame.samples.chunks_exact(2 * ch) {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let off = c * 2;
                    let s = i16::from_le_bytes([frame_bytes[off], frame_bytes[off + 1]]);
                    sum += s as f32 / 32768.0;
                }
                out.push(sum / ch as f32);
            }
            Ok(out)
        }
    }
}

/// Decodes an `AudioFrame` (`I16LE` or `F32LE`) into mono `i16` samples.
pub fn decode_pcm_mono_i16(frame: &AudioFrame) -> Result<Vec<i16>, String> {
    if frame.channels == 0 {
        return Err("Invalid channel count: 0".to_string());
    }
    let ch = frame.channels as usize;

    match frame.format {
        SampleFormat::I16LE => {
            if frame.samples.len() % 2 != 0 {
                return Err("I16LE audio buffer length is not a multiple of 2".to_string());
            }
            let total = frame.samples.len() / 2;
            if total % ch != 0 {
                return Err("I16LE sample count is not divisible by channel count".to_string());
            }
            let frames = total / ch;
            let mut out = Vec::with_capacity(frames);
            for frame_bytes in frame.samples.chunks_exact(2 * ch) {
                let mut sum = 0i32;
                for c in 0..ch {
                    let off = c * 2;
                    sum += i16::from_le_bytes([frame_bytes[off], frame_bytes[off + 1]]) as i32;
                }
                out.push((sum / ch as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
            }
            Ok(out)
        }
        SampleFormat::F32LE => {
            let mono_f32 = decode_pcm_mono_f32(frame)?;
            Ok(mono_f32
                .into_iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
                .collect())
        }
    }
}

/// Decodes an `AudioFrame` into mono little-endian `i16` PCM bytes.
pub fn encode_mono_i16_le_bytes(frame: &AudioFrame) -> Result<Vec<u8>, String> {
    let samples = decode_pcm_mono_i16(frame)?;
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    Ok(out)
}

/// Encodes an `AudioFrame` as a mono 16-bit PCM RIFF/WAVE file buffer.
pub fn encode_mono_i16_wav(frame: &AudioFrame) -> Result<Vec<u8>, String> {
    if frame.sample_rate == 0 {
        return Err("Invalid sample rate: 0".to_string());
    }
    let samples = decode_pcm_mono_i16(frame)?;
    let data_len = u32::try_from(samples.len().saturating_mul(2))
        .map_err(|_| "WAV payload exceeds u32 length limit".to_string())?;
    let file_size = 36u32
        .checked_add(data_len)
        .ok_or_else(|| "WAV file size overflows u32".to_string())?;
    let byte_rate = frame
        .sample_rate
        .checked_mul(2)
        .ok_or_else(|| "WAV byte rate overflows u32".to_string())?;

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&file_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&frame.sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample

    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(wav)
}

/// Parsed RIFF/WAVE header pointing at the start of the `data` chunk payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavHeader {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub data_offset: usize,
    pub data_len: u32,
}

impl WavHeader {
    /// Returns the `data` chunk PCM slice clamped to the available bytes in `wav`.
    pub fn pcm_slice<'a>(&self, wav: &'a [u8]) -> &'a [u8] {
        if self.data_offset >= wav.len() {
            return &[];
        }
        let max_avail = wav.len() - self.data_offset;
        let len = (self.data_len as usize).min(max_avail);
        &wav[self.data_offset..self.data_offset + len]
    }
}

/// Parses a RIFF/WAVE header, properly skipping arbitrary chunks (such as `LIST`, `fact`, `JUNK`)
/// and odd-size chunk padding before `data`.
///
/// Returns `Err` if the buffer is not a RIFF/WAVE container or does not yet contain both a valid
/// `fmt ` chunk and the start of a `data` chunk header.
pub fn parse_wav_header(data: &[u8]) -> Result<WavHeader, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("Data is not a RIFF/WAVE buffer".to_string());
    }

    let mut sample_rate = None;
    let mut channels = None;
    let mut bits_per_sample = None;
    let mut cursor = 12usize;

    while cursor + 8 <= data.len() {
        let chunk_id = &data[cursor..cursor + 4];
        let chunk_size = u32::from_le_bytes([
            data[cursor + 4],
            data[cursor + 5],
            data[cursor + 6],
            data[cursor + 7],
        ]);
        let body_start = cursor + 8;

        if chunk_id == b"data" {
            let sr = sample_rate.ok_or_else(|| "WAV data chunk appeared before fmt chunk".to_string())?;
            let ch = channels.unwrap_or(1);
            let bps = bits_per_sample.unwrap_or(16);
            return Ok(WavHeader {
                sample_rate: sr,
                channels: ch,
                bits_per_sample: bps,
                data_offset: body_start,
                data_len: chunk_size,
            });
        }

        let end = body_start
            .checked_add(chunk_size as usize)
            .ok_or_else(|| "WAV chunk size overflow".to_string())?;
        if end > data.len() {
            return Err("Incomplete WAV chunk before data".to_string());
        }

        if chunk_id == b"fmt " {
            if chunk_size < 16 {
                return Err("WAV fmt chunk is smaller than 16 bytes".to_string());
            }
            channels = Some(u16::from_le_bytes([data[body_start + 2], data[body_start + 3]]));
            sample_rate = Some(u32::from_le_bytes([
                data[body_start + 4],
                data[body_start + 5],
                data[body_start + 6],
                data[body_start + 7],
            ]));
            bits_per_sample = Some(u16::from_le_bytes([
                data[body_start + 14],
                data[body_start + 15],
            ]));
        }

        cursor = end;
        if cursor % 2 != 0 {
            cursor = cursor.saturating_add(1);
        }
    }

    Err("WAV data chunk header not found".to_string())
}

/// Aligns a streaming PCM16 (`I16LE`) byte chunk on a 2-byte sample boundary.
/// Any leftover single byte is carried over in `carry` until the next chunk.
pub fn align_i16_chunk(carry: &mut Option<u8>, chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chunk.len() + usize::from(carry.is_some()));
    if let Some(b) = carry.take() {
        out.push(b);
    }
    out.extend_from_slice(chunk);
    if out.len() % 2 != 0 {
        *carry = out.pop();
    }
    out
}

/// Flushes a dangling odd byte from `align_i16_chunk` as a zero-padded 16-bit sample.
pub fn flush_i16_carry(carry: &mut Option<u8>) -> Vec<u8> {
    carry.take().map_or_else(Vec::new, |b| vec![b, 0])
}

/// Generates a unique multipart boundary string safe for concurrent HTTP requests.
pub fn make_multipart_boundary(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = BOUNDARY_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("----{}-{:x}-{:x}", prefix, nanos, seq)
}

/// Builds a `multipart/form-data` request body containing text fields and a single WAV/file part.
pub fn build_multipart_wav(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    file_mime: &str,
    file_data: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(file_data.len() + fields.len() * 96 + 192);
    for (k, v) in fields {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n", k).as_bytes(),
        );
        body.extend_from_slice(v.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
            file_field, file_name
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {}\r\n\r\n", file_mime).as_bytes());
    body.extend_from_slice(file_data);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
    body
}

/// Reads a single worker subprocess frame framed as `tag(1B) + len_le(4B) + payload`.
/// Enforces `MAX_PAYLOAD_LEN` to guard against corrupt length headers.
pub fn read_tagged_frame_le<R: Read>(reader: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut tag_buf = [0u8; 1];
    reader.read_exact(&mut tag_buf)?;
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf);
    if len > MAX_PAYLOAD_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Worker frame length {} exceeds MAX_PAYLOAD_LEN {}",
                len, MAX_PAYLOAD_LEN
            ),
        ));
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    Ok((tag_buf[0], payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_parsing_priority_and_allowed_list() {
        let allowed = [AdapterStage::STT, AdapterStage::TTS];
        let args = vec![
            "adapter".to_string(),
            "--stage".to_string(),
            "tts".to_string(),
        ];
        assert_eq!(
            parse_adapter_stage_from(&args, Some("stt"), AdapterStage::STT, &allowed),
            AdapterStage::TTS
        );

        let eq_args = vec!["adapter".to_string(), "--stage=stt".to_string()];
        assert_eq!(
            parse_adapter_stage_from(&eq_args, Some("tts"), AdapterStage::TTS, &allowed),
            AdapterStage::STT
        );

        let no_args = vec!["adapter".to_string()];
        assert_eq!(
            parse_adapter_stage_from(&no_args, Some("preprocess"), AdapterStage::STT, &allowed),
            AdapterStage::STT
        );
        assert_eq!(
            parse_adapter_stage_from(&no_args, Some("tts"), AdapterStage::STT, &allowed),
            AdapterStage::TTS
        );
        assert_eq!(
            parse_adapter_stage_from(&no_args, None, AdapterStage::STT, &allowed),
            AdapterStage::STT
        );
    }

    #[test]
    fn decode_pcm_mono_f32_and_i16_validation() {
        let zero_ch = AudioFrame {
            sample_rate: 16000,
            channels: 0,
            format: SampleFormat::I16LE,
            samples: vec![0, 0],
        };
        assert!(decode_pcm_mono_f32(&zero_ch).is_err());
        assert!(decode_pcm_mono_i16(&zero_ch).is_err());

        let odd_bytes = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 1, 2],
        };
        assert!(decode_pcm_mono_i16(&odd_bytes).is_err());

        let mut stereo_i16 = Vec::new();
        stereo_i16.extend_from_slice(&1000i16.to_le_bytes());
        stereo_i16.extend_from_slice(&(-1000i16).to_le_bytes());
        let frame_i16 = AudioFrame {
            sample_rate: 16000,
            channels: 2,
            format: SampleFormat::I16LE,
            samples: stereo_i16,
        };
        assert_eq!(decode_pcm_mono_i16(&frame_i16).unwrap(), vec![0]);
        assert!((decode_pcm_mono_f32(&frame_i16).unwrap()[0]).abs() < 1e-6);

        let mut stereo_f32 = Vec::new();
        stereo_f32.extend_from_slice(&1.0f32.to_le_bytes());
        stereo_f32.extend_from_slice(&0.0f32.to_le_bytes());
        let frame_f32 = AudioFrame {
            sample_rate: 24000,
            channels: 2,
            format: SampleFormat::F32LE,
            samples: stereo_f32,
        };
        assert!((decode_pcm_mono_f32(&frame_f32).unwrap()[0] - 0.5).abs() < 1e-6);
        assert_eq!(decode_pcm_mono_i16(&frame_f32).unwrap(), vec![16383]);
    }

    #[test]
    fn encode_and_parse_wav_roundtrip_and_extra_chunks() {
        let mut samples = Vec::new();
        samples.extend_from_slice(&0i16.to_le_bytes());
        samples.extend_from_slice(&1234i16.to_le_bytes());
        samples.extend_from_slice(&(-5678i16).to_le_bytes());
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: samples.clone(),
        };
        let wav = encode_mono_i16_wav(&frame).unwrap();
        let hdr = parse_wav_header(&wav).unwrap();
        assert_eq!(hdr.sample_rate, 16000);
        assert_eq!(hdr.channels, 1);
        assert_eq!(hdr.bits_per_sample, 16);
        assert_eq!(hdr.pcm_slice(&wav), samples.as_slice());

        // Reject zero sample rate
        let bad = AudioFrame {
            sample_rate: 0,
            ..frame
        };
        assert!(encode_mono_i16_wav(&bad).is_err());

        // Extra odd-sized chunk before data chunk (with RIFF pad byte)
        let mut extra = Vec::new();
        extra.extend_from_slice(b"RIFF");
        extra.extend_from_slice(&0u32.to_le_bytes());
        extra.extend_from_slice(b"WAVE");
        extra.extend_from_slice(b"fmt ");
        extra.extend_from_slice(&16u32.to_le_bytes());
        extra.extend_from_slice(&1u16.to_le_bytes());
        extra.extend_from_slice(&2u16.to_le_bytes());
        extra.extend_from_slice(&44100u32.to_le_bytes());
        extra.extend_from_slice(&176400u32.to_le_bytes());
        extra.extend_from_slice(&4u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(b"JUNK");
        extra.extend_from_slice(&3u32.to_le_bytes());
        extra.extend_from_slice(b"abc\x00");
        extra.extend_from_slice(b"data");
        extra.extend_from_slice(&4u32.to_le_bytes());
        extra.extend_from_slice(&[1, 2, 3, 4]);

        let hdr2 = parse_wav_header(&extra).unwrap();
        assert_eq!(hdr2.sample_rate, 44100);
        assert_eq!(hdr2.channels, 2);
        assert_eq!(hdr2.pcm_slice(&extra), &[1, 2, 3, 4]);

        // Partial data chunk still succeeds once data header is present
        let partial = &extra[..hdr2.data_offset + 2];
        let hdr3 = parse_wav_header(partial).unwrap();
        assert_eq!(hdr3.data_len, 4);
        assert_eq!(hdr3.pcm_slice(partial), &[1, 2]);

        assert!(parse_wav_header(b"not a wav").is_err());
    }

    #[test]
    fn align_i16_chunk_preserves_odd_carry() {
        let mut carry = None;
        assert_eq!(align_i16_chunk(&mut carry, &[1, 2, 3]), vec![1, 2]);
        assert_eq!(carry, Some(3));
        assert_eq!(align_i16_chunk(&mut carry, &[4, 5]), vec![3, 4]);
        assert_eq!(carry, Some(5));
        assert_eq!(flush_i16_carry(&mut carry), vec![5, 0]);
        assert_eq!(carry, None);
        assert!(flush_i16_carry(&mut carry).is_empty());
    }

    #[test]
    fn multipart_wav_and_unique_boundary() {
        let b1 = make_multipart_boundary("VoicyTest");
        let b2 = make_multipart_boundary("VoicyTest");
        assert_ne!(b1, b2);

        let body = build_multipart_wav(
            "bnd",
            &[("model", "whisper-1"), ("language", "en")],
            "file",
            "audio.wav",
            "audio/wav",
            b"WAVDATA",
        );
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("--bnd\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nWAVDATA\r\n"));
        assert!(text.ends_with("--bnd--\r\n"));
    }

    #[test]
    fn read_tagged_frame_le_roundtrip_and_rejects_oversized() {
        let mut buf = Vec::new();
        buf.push(b'A');
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]);
        let (tag, payload) = read_tagged_frame_le(&mut buf.as_slice()).unwrap();
        assert_eq!(tag, b'A');
        assert_eq!(payload, vec![1, 2, 3, 4]);

        let mut bad = Vec::new();
        bad.push(b'J');
        bad.extend_from_slice(&(MAX_PAYLOAD_LEN + 1).to_le_bytes());
        assert_eq!(
            read_tagged_frame_le(&mut bad.as_slice()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(unix)]
    #[test]
    fn connect_adapter_socket_at_connects_as_client() {
        let dir = std::env::temp_dir().join(format!(
            "voicy_proto_sock_{}_{}",
            std::process::id(),
            BOUNDARY_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("voicyAdapter.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();

        let sock_clone = sock.clone();
        let client_handle = std::thread::spawn(move || {
            let mut stream = connect_adapter_socket_at(&sock_clone).unwrap();
            crate::send_adapter_msg(
                &mut stream,
                &crate::AdapterMsg::Hello {
                    id: "test".to_string(),
                    stage: AdapterStage::Test,
                },
            )
            .unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        let msg = crate::recv_adapter_msg(&mut server).unwrap().unwrap();
        assert_eq!(
            msg,
            crate::AdapterMsg::Hello {
                id: "test".to_string(),
                stage: AdapterStage::Test,
            }
        );
        client_handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_and_adapter_id_helpers_return_defaults() {
        // Pure sanity checks without mutating process env across parallel tests.
        let path = adapter_socket_path();
        assert_eq!(path.file_name().unwrap(), "voicyAdapter.sock");
        assert!(!adapter_id("fallback-id").is_empty());
    }
}
