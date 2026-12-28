use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::Path;

pub const ALLOWED_CLIENT_SAMPLE_RATES: [u32; 6] = [8000, 16000, 22050, 24000, 44100, 48000];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WavInfoTags {
    pub inam: Option<String>,
    pub iart: Option<String>,
    pub icrd: Option<String>,
    pub icmt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWav {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub pcm_bytes: Vec<u8>,
    pub info: WavInfoTags,
    pub pcm_sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ClientIcmtMetadata {
    pub schema_version: u32,
    pub sample_id: String,
    pub source: String,
    pub created_at: String,
    pub raw_text: String,
    pub final_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub duration_ms: u64,
    pub pcm_sha256: String,
    pub preprocessed: bool,
}

pub fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    bytes_to_lower_hex(&hasher.finalize())
}

pub fn validate_safe_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err(format!("invalid id length: {}", id.len()));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("invalid id characters: '{}'", id));
    }
    Ok(())
}

pub fn encode_info_subchunk(tag: &[u8; 4], value: &str) -> Vec<u8> {
    let text_bytes = value.as_bytes();
    let payload_len = text_bytes.len() + 1; // include null terminator
    let mut sub = Vec::with_capacity(8 + payload_len + (payload_len & 1));
    sub.extend_from_slice(tag);
    sub.extend_from_slice(&(payload_len as u32).to_le_bytes());
    sub.extend_from_slice(text_bytes);
    sub.push(0);
    if payload_len % 2 != 0 {
        sub.push(0);
    }
    sub
}

pub fn build_list_info_chunk(tags: &WavInfoTags) -> Vec<u8> {
    let mut subchunks = Vec::new();
    for (tag, opt) in [
        (b"INAM", tags.inam.as_deref()),
        (b"IART", tags.iart.as_deref()),
        (b"ICRD", tags.icrd.as_deref()),
        (b"ICMT", tags.icmt.as_deref()),
    ] {
        if let Some(val) = opt {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                subchunks.extend_from_slice(&encode_info_subchunk(tag, trimmed));
            }
        }
    }

    if subchunks.is_empty() {
        return Vec::new();
    }

    let list_len = 4 + subchunks.len();
    let mut out = Vec::with_capacity(8 + list_len);
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&(list_len as u32).to_le_bytes());
    out.extend_from_slice(b"INFO");
    out.extend_from_slice(&subchunks);
    out
}

pub fn write_pcm16_wav(
    path: &Path,
    sample_rate: u32,
    samples_i16_le: &[u8],
    tags: &WavInfoTags,
) -> std::io::Result<()> {
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * channels as u32 * (bits_per_sample as u32 / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_len = samples_i16_le.len() as u32;
    let info_chunk = build_list_info_chunk(tags);
    let data_pad = data_len & 1;

    // 4 (WAVE) + 24 (fmt chunk) + 8 + data_len + data_pad + info_chunk.len()
    let riff_size = 4 + 24 + 8 + data_len + data_pad + info_chunk.len() as u32;

    let mut wav_file = std::fs::File::create(path)?;
    wav_file.write_all(b"RIFF")?;
    wav_file.write_all(&riff_size.to_le_bytes())?;
    wav_file.write_all(b"WAVE")?;

    // 'fmt ' subchunk
    wav_file.write_all(b"fmt ")?;
    wav_file.write_all(&16u32.to_le_bytes())?;
    wav_file.write_all(&1u16.to_le_bytes())?;
    wav_file.write_all(&channels.to_le_bytes())?;
    wav_file.write_all(&sample_rate.to_le_bytes())?;
    wav_file.write_all(&byte_rate.to_le_bytes())?;
    wav_file.write_all(&block_align.to_le_bytes())?;
    wav_file.write_all(&bits_per_sample.to_le_bytes())?;

    // 'data' subchunk
    wav_file.write_all(b"data")?;
    wav_file.write_all(&data_len.to_le_bytes())?;
    wav_file.write_all(samples_i16_le)?;
    if data_pad != 0 {
        wav_file.write_all(&[0u8])?;
    }

    if !info_chunk.is_empty() {
        wav_file.write_all(&info_chunk)?;
    }

    wav_file.flush()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "truncated u16".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated u32".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn decode_info_value(raw: &[u8]) -> Result<String, String> {
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == 0 {
        end -= 1;
    }
    std::str::from_utf8(&raw[..end])
        .map(|s| s.to_string())
        .map_err(|e| format!("invalid UTF-8 in INFO tag: {}", e))
}

pub fn parse_and_validate_wav(path: &Path) -> Result<ParsedWav, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("failed to read wav: {}", e))?;
    if bytes.len() < 12 {
        return Err("file too short for RIFF header".to_string());
    }
    if &bytes[0..4] != b"RIFF" {
        return Err("missing RIFF magic".to_string());
    }
    let riff_size = read_u32_le(&bytes, 4)? as usize;
    let riff_end = 8usize
        .checked_add(riff_size)
        .ok_or_else(|| "RIFF size overflow".to_string())?;
    if riff_end > bytes.len() {
        return Err(format!(
            "RIFF size {} exceeds file length {}",
            riff_end,
            bytes.len()
        ));
    }
    if &bytes[8..12] != b"WAVE" {
        return Err("missing WAVE form type".to_string());
    }

    let mut offset = 12usize;
    let mut seen_fmt = false;
    let mut seen_data = false;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut pcm_bytes: Vec<u8> = Vec::new();
    let mut info = WavInfoTags::default();

    while offset < riff_end {
        if offset + 8 > riff_end {
            return Err("truncated RIFF subchunk header".to_string());
        }
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = read_u32_le(&bytes, offset + 4)? as usize;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(chunk_size)
            .ok_or_else(|| "subchunk size overflow".to_string())?;
        if data_end > riff_end {
            return Err("subchunk extends past RIFF boundary".to_string());
        }
        let padded_end = data_end + (chunk_size & 1);
        if padded_end > bytes.len() {
            return Err("truncated RIFF subchunk pad byte".to_string());
        }
        let payload = &bytes[data_start..data_end];

        match chunk_id {
            b"fmt " => {
                if chunk_size < 16 {
                    return Err("fmt chunk smaller than 16 bytes".to_string());
                }
                let audio_format = read_u16_le(payload, 0)?;
                let ch = read_u16_le(payload, 2)?;
                let sr = read_u32_le(payload, 4)?;
                let byte_rate = read_u32_le(payload, 8)?;
                let block_align = read_u16_le(payload, 12)?;
                let bps = read_u16_le(payload, 14)?;

                if audio_format != 1 {
                    return Err(format!("unsupported audio format {} (expected PCM 1)", audio_format));
                }
                if ch != 1 {
                    return Err(format!("unsupported channel count {} (expected 1)", ch));
                }
                if bps != 16 {
                    return Err(format!("unsupported bits_per_sample {} (expected 16)", bps));
                }
                if !ALLOWED_CLIENT_SAMPLE_RATES.contains(&sr) {
                    return Err(format!("disallowed sample_rate {}", sr));
                }
                if block_align != 2 {
                    return Err(format!("invalid block_align {} (expected 2)", block_align));
                }
                if byte_rate != sr * 2 {
                    return Err(format!(
                        "invalid byte_rate {} (expected {})",
                        byte_rate,
                        sr * 2
                    ));
                }

                channels = ch;
                sample_rate = sr;
                bits_per_sample = bps;
                seen_fmt = true;
            }
            b"data" => {
                if payload.is_empty() || payload.len() % 2 != 0 {
                    return Err("data chunk must be non-empty and even length".to_string());
                }
                pcm_bytes = payload.to_vec();
                seen_data = true;
            }
            b"LIST" => {
                if payload.len() >= 4 && &payload[0..4] == b"INFO" {
                    let mut ioff = 4usize;
                    while ioff < payload.len() {
                        if ioff + 8 > payload.len() {
                            return Err("truncated LIST/INFO subchunk header".to_string());
                        }
                        let tag = &payload[ioff..ioff + 4];
                        let sub_size = read_u32_le(payload, ioff + 4)? as usize;
                        let sub_start = ioff + 8;
                        let sub_end = sub_start
                            .checked_add(sub_size)
                            .ok_or_else(|| "INFO subchunk size overflow".to_string())?;
                        if sub_end > payload.len() {
                            return Err("INFO subchunk extends past LIST boundary".to_string());
                        }
                        let sub_padded = sub_end + (sub_size & 1);
                        let sub_val = decode_info_value(&payload[sub_start..sub_end])?;
                        match tag {
                            b"INAM" => info.inam = Some(sub_val),
                            b"IART" => info.iart = Some(sub_val),
                            b"ICRD" => info.icrd = Some(sub_val),
                            b"ICMT" => info.icmt = Some(sub_val),
                            _ => {}
                        }
                        ioff = sub_padded.min(payload.len());
                        if sub_padded > payload.len() && sub_end == payload.len() {
                            break;
                        } else if sub_padded > payload.len() {
                            return Err("INFO subchunk padding extends past LIST boundary".to_string());
                        }
                    }
                }
            }
            _ => {}
        }

        offset = padded_end;
    }

    if !seen_fmt {
        return Err("missing fmt chunk".to_string());
    }
    if !seen_data {
        return Err("missing data chunk".to_string());
    }

    let pcm_sha256 = sha256_hex(&pcm_bytes);
    Ok(ParsedWav {
        channels,
        sample_rate,
        bits_per_sample,
        pcm_bytes,
        info,
        pcm_sha256,
    })
}

pub fn validate_client_wav(
    path: &Path,
    expected_source: &str,
    expected_sample_id: &str,
    expected_sample_rate: u32,
) -> Result<ClientIcmtMetadata, String> {
    let mapped_source = match expected_source {
        "stt" => "client_stt",
        "tts" => "client_tts",
        other => return Err(format!("invalid expected source '{}'", other)),
    };

    validate_safe_id(expected_sample_id)?;
    let parsed = parse_and_validate_wav(path)?;

    let inam = parsed
        .info
        .inam
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty INAM tag".to_string())?;

    let iart = parsed
        .info
        .iart
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| "missing IART tag".to_string())?;
    if iart != mapped_source {
        return Err(format!(
            "IART mismatch: got '{}', expected '{}'",
            iart, mapped_source
        ));
    }

    let _icrd = parsed
        .info
        .icrd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty ICRD tag".to_string())?;

    let icmt_str = parsed
        .info
        .icmt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty ICMT tag".to_string())?;

    let icmt: ClientIcmtMetadata =
        serde_json::from_str(icmt_str).map_err(|e| format!("invalid ICMT JSON: {}", e))?;

    if icmt.schema_version != 1 {
        return Err(format!(
            "unsupported schema_version {} (expected 1)",
            icmt.schema_version
        ));
    }
    validate_safe_id(&icmt.sample_id)?;
    if icmt.source != mapped_source {
        return Err(format!(
            "ICMT source mismatch: got '{}', expected '{}'",
            icmt.source, mapped_source
        ));
    }
    if icmt.sample_id != expected_sample_id {
        return Err(format!(
            "ICMT sample_id mismatch: got '{}', expected '{}'",
            icmt.sample_id, expected_sample_id
        ));
    }
    if icmt.channels != 1 || icmt.bits_per_sample != 16 {
        return Err(format!(
            "invalid ICMT format: channels={}, bits_per_sample={}",
            icmt.channels, icmt.bits_per_sample
        ));
    }
    if icmt.sample_rate != parsed.sample_rate || icmt.sample_rate != expected_sample_rate {
        return Err(format!(
            "sample_rate mismatch: icmt={}, wav={}, expected={}",
            icmt.sample_rate, parsed.sample_rate, expected_sample_rate
        ));
    }
    if !icmt.pcm_sha256.eq_ignore_ascii_case(&parsed.pcm_sha256) {
        return Err(format!(
            "pcm_sha256 mismatch: icmt={}, wav={}",
            icmt.pcm_sha256, parsed.pcm_sha256
        ));
    }
    if icmt.final_text.trim().is_empty() {
        return Err("ICMT final_text is empty".to_string());
    }
    if inam != icmt.final_text.trim() {
        return Err("INAM does not match ICMT final_text".to_string());
    }

    Ok(icmt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_wav_path(name: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "voicy_wav_meta_test_{}_{}_{}.wav",
            std::process::id(),
            id,
            name
        ))
    }

    fn make_client_wav(
        path: &Path,
        sample_rate: u32,
        source: &str,
        iart: &str,
        sample_id: &str,
        pcm: &[u8],
        override_pcm_sha: Option<&str>,
    ) {
        let pcm_sha = override_pcm_sha
            .map(|s| s.to_string())
            .unwrap_or_else(|| sha256_hex(pcm));
        let icmt = ClientIcmtMetadata {
            schema_version: 1,
            sample_id: sample_id.to_string(),
            source: source.to_string(),
            created_at: "2026-12-27T06:00:00Z".to_string(),
            raw_text: "hello".to_string(),
            final_text: "Hello!".to_string(),
            locale: Some("en-US".to_string()),
            voice: None,
            engine: Some("whisper".to_string()),
            target: None,
            session_id: Some("sess-1".to_string()),
            sample_rate,
            channels: 1,
            bits_per_sample: 16,
            duration_ms: 100,
            pcm_sha256: pcm_sha,
            preprocessed: true,
        };
        let tags = WavInfoTags {
            inam: Some("Hello!".to_string()),
            iart: Some(iart.to_string()),
            icrd: Some("2026-12-27T06:00:00Z".to_string()),
            icmt: Some(serde_json::to_string(&icmt).unwrap()),
        };
        write_pcm16_wav(path, sample_rate, pcm, &tags).unwrap();
    }

    #[test]
    fn round_trip_all_four_tags_odd_and_even_utf8() {
        let path = temp_wav_path("round_trip");
        let pcm = vec![1u8, 0, 2, 0, 3, 0, 4, 0];
        let tags = WavInfoTags {
            inam: Some("ab".to_string()),   // 2 bytes + null = 3 (odd -> padded)
            iart: Some("abc".to_string()),  // 3 bytes + null = 4 (even)
            icrd: Some("é".to_string()),    // 2 UTF-8 bytes + null = 3 (odd -> padded)
            icmt: Some("test".to_string()), // 4 bytes + null = 5 (odd -> padded)
        };
        write_pcm16_wav(&path, 16000, &pcm, &tags).unwrap();
        let parsed = parse_and_validate_wav(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.sample_rate, 16000);
        assert_eq!(parsed.bits_per_sample, 16);
        assert_eq!(parsed.pcm_bytes, pcm);
        assert_eq!(parsed.info, tags);
        assert_eq!(parsed.pcm_sha256, sha256_hex(&pcm));
    }

    #[test]
    fn sample_rate_allowlist() {
        let pcm = vec![0u8; 64];
        for &rate in &ALLOWED_CLIENT_SAMPLE_RATES {
            let path = temp_wav_path(&format!("rate_{}", rate));
            write_pcm16_wav(&path, rate, &pcm, &WavInfoTags::default()).unwrap();
            let res = parse_and_validate_wav(&path);
            let _ = std::fs::remove_file(&path);
            assert!(res.is_ok(), "rate {} should be allowed: {:?}", rate, res);
        }

        let bad_path = temp_wav_path("rate_bad");
        write_pcm16_wav(&bad_path, 12345, &pcm, &WavInfoTags::default()).unwrap();
        let res = parse_and_validate_wav(&bad_path);
        let _ = std::fs::remove_file(&bad_path);
        assert!(res.is_err(), "12345 Hz should be rejected");
    }

    #[test]
    fn rejects_stereo_24bit_non_pcm_and_truncated() {
        let pcm = vec![0u8; 32];
        let base = temp_wav_path("fmt_base");
        write_pcm16_wav(&base, 16000, &pcm, &WavInfoTags::default()).unwrap();
        let raw = std::fs::read(&base).unwrap();
        let _ = std::fs::remove_file(&base);

        // Stereo (channels = 2 at offset 22)
        let mut stereo = raw.clone();
        stereo[22..24].copy_from_slice(&2u16.to_le_bytes());
        let p = temp_wav_path("stereo");
        std::fs::write(&p, &stereo).unwrap();
        assert!(parse_and_validate_wav(&p).is_err());
        let _ = std::fs::remove_file(&p);

        // 24-bit (bits_per_sample = 24 at offset 34)
        let mut b24 = raw.clone();
        b24[34..36].copy_from_slice(&24u16.to_le_bytes());
        let p = temp_wav_path("b24");
        std::fs::write(&p, &b24).unwrap();
        assert!(parse_and_validate_wav(&p).is_err());
        let _ = std::fs::remove_file(&p);

        // Non-PCM (audio_format = 3 IEEE float at offset 20)
        let mut non_pcm = raw.clone();
        non_pcm[20..22].copy_from_slice(&3u16.to_le_bytes());
        let p = temp_wav_path("non_pcm");
        std::fs::write(&p, &non_pcm).unwrap();
        assert!(parse_and_validate_wav(&p).is_err());
        let _ = std::fs::remove_file(&p);

        // Truncated
        let p = temp_wav_path("truncated");
        std::fs::write(&p, &raw[..raw.len() - 10]).unwrap();
        assert!(parse_and_validate_wav(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn validates_client_source_sha_and_sample_id() {
        let pcm = vec![10u8, 0, 20, 0, 30, 0, 40, 0];

        // Valid stt
        let p = temp_wav_path("valid_stt");
        make_client_wav(&p, 16000, "client_stt", "client_stt", "sample-1", &pcm, None);
        assert!(validate_client_wav(&p, "stt", "sample-1", 16000).is_ok());
        // Source mismatch stt vs tts
        assert!(validate_client_wav(&p, "tts", "sample-1", 16000).is_err());
        // sample_id mismatch
        assert!(validate_client_wav(&p, "stt", "other-id", 16000).is_err());
        let _ = std::fs::remove_file(&p);

        // Valid tts
        let p = temp_wav_path("valid_tts");
        make_client_wav(&p, 24000, "client_tts", "client_tts", "sample-2", &pcm, None);
        assert!(validate_client_wav(&p, "tts", "sample-2", 24000).is_ok());
        let _ = std::fs::remove_file(&p);

        // pcm_sha256 mismatch
        let p = temp_wav_path("bad_sha");
        make_client_wav(
            &p,
            16000,
            "client_stt",
            "client_stt",
            "sample-3",
            &pcm,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
        );
        assert!(validate_client_wav(&p, "stt", "sample-3", 16000).is_err());
        let _ = std::fs::remove_file(&p);
    }
}
