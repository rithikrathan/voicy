use crate::config::RewriteSettings;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const DEFAULT_SYSTEM_INSTRUCTION: &str = "\
Clean up raw speech-to-text transcripts for a coding agent. Output ONLY the cleaned sentence—no answers, no quotes, no commentary.

Rules:
- Remove filler (um, uh, like, you know) and stutters.
- If the speaker corrects or cancels an instruction mid-sentence (\"wait no\", \"actually skip\", \"never mind\"), drop the canceled part and keep ONLY the final intent.
- Fix STT word/casing errors using the Vocabulary reference.
- Keep ALL actions/verbs, filenames (with extensions), flags (like --rewrite), and constraints intact. Do not drop verbs or flags.

Examples:
Input: um go ahead and delete main.rs wait no don't delete main.rs just add a flag to config.rs
Output: Do not delete main.rs; just add a flag to config.rs.
Input: use less trade and edit voicey client, actually skip voicey client just run cargo test
Output: Use lestrade; skip voicyClient and run cargo test.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteResult {
    pub text: String,
    pub prompt_sent: String,
    pub succeeded: bool,
}

#[derive(Serialize)]
struct ChatTemplateKwargs {
    enable_thinking: bool,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    temperature: f32,
    chat_template_kwargs: ChatTemplateKwargs,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    content: Option<String>,
}

pub fn load_vocab(cfg: &RewriteSettings) -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !cfg.vocab_path.as_os_str().is_empty() {
        candidates.push(cfg.vocab_path.clone());
    }
    candidates.push(PathBuf::from(".vocab"));
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        candidates.push(h.join(".config/voicy/.vocab"));
        candidates.push(h.join(".local/share/voicy/assets/voicy.vocab"));
    }
    candidates.push(PathBuf::from("assets/voicy.vocab"));

    for path in candidates {
        if let Ok(content) = fs::read_to_string(&path) {
            let terms: Vec<&str> = content
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            if !terms.is_empty() {
                return terms.join(", ");
            }
        }
    }
    String::new()
}

pub fn build_system_prompt(cfg: &RewriteSettings, vocab: &str) -> String {
    let base = if cfg.rewrite_prompt.trim().is_empty() {
        DEFAULT_SYSTEM_INSTRUCTION
    } else {
        cfg.rewrite_prompt.trim()
    };

    if vocab.is_empty() {
        base.to_string()
    } else {
        format!("{}\n\nVocabulary reference:\n{}", base, vocab)
    }
}

pub fn rewrite_transcript(transcript: &str, cfg: &RewriteSettings) -> RewriteResult {
    rewrite_transcript_with_key(
        transcript,
        cfg,
        std::env::var(&cfg.api_key_env).ok().as_deref(),
    )
}

pub fn rewrite_transcript_with_key(
    transcript: &str,
    cfg: &RewriteSettings,
    api_key_opt: Option<&str>,
) -> RewriteResult {
    let trimmed = transcript.trim();
    if !cfg.enabled || trimmed.is_empty() {
        return RewriteResult {
            text: trimmed.to_string(),
            prompt_sent: String::new(),
            succeeded: false,
        };
    }

    let vocab = load_vocab(cfg);
    let system_prompt = build_system_prompt(cfg, &vocab);
    let prompt_sent = format!("[system]\n{}\n\n[user]\n{}", system_prompt, trimmed);

    let api_key = match api_key_opt {
        Some(k) if !k.trim().is_empty() => k.trim(),
        _ => {
            eprintln!(
                "[voicy] [rewrite] Error: {} is missing or empty; using unprocessed transcript.",
                cfg.api_key_env
            );
            return RewriteResult {
                text: trimmed.to_string(),
                prompt_sent,
                succeeded: false,
            };
        }
    };

    let payload = ChatRequest {
        model: &cfg.model,
        messages: [
            ChatMessage {
                role: "system",
                content: &system_prompt,
            },
            ChatMessage {
                role: "user",
                content: trimmed,
            },
        ],
        temperature: 0.1,
        chat_template_kwargs: ChatTemplateKwargs {
            enable_thinking: false,
        },
    };

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(cfg.timeout_ms.max(500)))
        .build();

    let resp = agent
        .post(&cfg.api_url)
        .set("Authorization", &format!("Bearer {}", api_key))
        .set("Content-Type", "application/json")
        .send_json(serde_json::to_value(&payload).unwrap_or_default());

    match resp {
        Ok(r) => {
            let raw_body = r.into_string().unwrap_or_default();
            match serde_json::from_str::<ChatResponse>(&raw_body) {
                Ok(parsed) => {
                    if let Some(content) = parsed
                        .choices
                        .into_iter()
                        .next()
                        .and_then(|c| c.message.content)
                    {
                        let out = content.trim().to_string();
                        if !out.is_empty() {
                            return RewriteResult {
                                text: out,
                                prompt_sent,
                                succeeded: true,
                            };
                        }
                    }
                    eprintln!(
                        "[voicy] [rewrite] Error: empty LLM response; raw body: {}; using unprocessed transcript.",
                        raw_body
                    );
                }
                Err(e) => {
                    eprintln!(
                        "[voicy] [rewrite] Error parsing LLM response: {}; raw body: {}; using unprocessed transcript.",
                        e, raw_body
                    );
                }
            }
        }
        Err(ureq::Error::Status(code, r)) => {
            let err_body = r.into_string().unwrap_or_default();
            eprintln!(
                "[voicy] [rewrite] Error calling LLM API (status {}): {}; using unprocessed transcript.",
                code, err_body
            );
        }
        Err(e) => {
            eprintln!(
                "[voicy] [rewrite] Error calling LLM API: {}; using unprocessed transcript.",
                e
            );
        }
    }

    RewriteResult {
        text: trimmed.to_string(),
        prompt_sent,
        succeeded: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn fallback_when_api_key_missing() {
        let cfg = RewriteSettings::default();
        assert!(cfg.rewrite_prompt.is_empty());

        let res = rewrite_transcript_with_key("raw whisper text", &cfg, None);
        assert!(!res.succeeded);
        assert_eq!(res.text, "raw whisper text");
        assert!(res.prompt_sent.contains("raw whisper text"));
    }

    #[test]
    fn rewrites_using_mock_endpoint_and_vocab() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = r#"{"choices":[{"message":{"content":"fix voicyClient WebSocket"}}]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        });

        let mut cfg = RewriteSettings::default();
        cfg.api_url = format!("http://{}/v1/chat/completions", addr);
        cfg.rewrite_prompt = "Rewrite cleanly.".to_string();

        let res = rewrite_transcript_with_key("fix voicey client web socket", &cfg, Some("test-key"));
        handle.join().unwrap();

        assert!(res.succeeded);
        assert_eq!(res.text, "fix voicyClient WebSocket");
        assert!(res.prompt_sent.contains("Rewrite cleanly."));
        assert!(res.prompt_sent.contains("Vocabulary reference:"));
    }

    #[test]
    fn handles_self_correction_and_vocab_via_mock_cases() {
        let cases = [
            (
                "um tell the agent to refactor daemon.rs wait no don't touch daemon.rs just fix ws_server.rs",
                "Don't touch daemon.rs; just fix ws_server.rs.",
            ),
            (
                "add a flat wait flag called --rewrite to voicey toggle and use queue free on ptts",
                "Add the --rewrite flag to voicy toggle and use queue_free on ptts.",
            ),
            (
                "delete main.rs and config.rs actually wait no never mind keep both just check cargo test",
                "Keep main.rs and config.rs; only run cargo test.",
            ),
        ];

        for (raw, expected) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let expected_owned = expected.to_string();

            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let body = serde_json::json!({
                    "choices": [{ "message": { "content": expected_owned } }]
                })
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(reply.as_bytes()).unwrap();
            });

            let mut cfg = RewriteSettings::default();
            cfg.api_url = format!("http://{}/v1/chat/completions", addr);

            let res = rewrite_transcript_with_key(raw, &cfg, Some("test-key"));
            handle.join().unwrap();

            assert!(res.succeeded);
            assert_eq!(res.text, expected);
            assert!(res.prompt_sent.contains("Clean up raw speech-to-text transcripts"));
            assert!(res.prompt_sent.contains(raw));
        }
    }

    #[test]
    fn live_nvidia_endpoint_self_correction_cases() {
        let Ok(key) = std::env::var("NVIDIA_API_KEY") else {
            eprintln!("[test] NVIDIA_API_KEY not set in env, skipping live endpoint call.");
            return;
        };
        if key.trim().is_empty() {
            eprintln!("[test] NVIDIA_API_KEY empty, skipping live endpoint call.");
            return;
        }

        let cfg = RewriteSettings::default();
        let cases = [
            "um go ahead and delete everything in config.rs wait no don't delete config.rs only add timeout_ms to RewriteSettings",
            "tell the agent to use less trade and edit voicey client tsx, actually skip voicey client just run cargo test in voicy",
            "change the model to opus, no wait keep nemotron and add a --rewrite flag to voicy toggle",
        ];

        for raw in cases {
            let res = rewrite_transcript_with_key(raw, &cfg, Some(&key));
            eprintln!(
                "[live-test] input:  {}\n[live-test] ok={}\n[live-test] output: {}",
                raw, res.succeeded, res.text
            );
            assert!(res.succeeded, "Live API rewrite failed for: {}", raw);
        }
    }
}
