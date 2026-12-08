//! Local-only LLM inference client and ephemeral session state.
//!
//! Primary path: Embedded in-process Gemma 4 via `mistralrs` (zero external daemon setup).
//! Secondary paths: Loopback Ollama (`/api/chat` NDJSON) or OpenAI-compatible (`/v1/chat/completions` SSE).

pub mod gemma4;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use thiserror::Error;
use tokio::sync::mpsc;
use url::Url;

use crate::inference::gemma4::{EmbeddedGemma4Engine, Gemma4Status, DEFAULT_GEMMA4_MODEL_ID};
use crate::telemetry_lab::{is_local_only_ip, StageTimer};

/// Supported local inference backends.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Embedded Gemma 4 running directly in-process in Rust via `mistralrs`.
    EmbeddedGemma4,
    Ollama,
    OpenAiCompatible,
}

/// Configuration for local inference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InferenceConfig {
    pub endpoint: String,
    pub model: String,
    pub provider_kind: ProviderKind,
    /// When true, non-loopback HTTP hosts and uncached remote model downloads are blocked.
    pub local_only: bool,
    /// When true, prompts and answers live strictly in volatile RAM and are wiped on reset.
    pub ephemeral_history: bool,
    /// Idle timeout in seconds before unloading the model from RAM/VRAM.
    pub idle_unload_secs: u64,
    pub system_prompt: String,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:11434".to_string(),
            model: DEFAULT_GEMMA4_MODEL_ID.to_string(),
            provider_kind: ProviderKind::EmbeddedGemma4,
            local_only: true,
            ephemeral_history: true,
            idle_unload_secs: 120,
            system_prompt: "You are a concise local assistant. Answer clearly and briefly."
                .to_string(),
        }
    }
}

/// Ephemeral in-memory buffer for the current session (never persisted to disk).
#[derive(Debug, Default)]
pub struct EphemeralSession {
    pub last_ocr_text: String,
    pub last_prompt: String,
    pub last_answer: String,
}

impl EphemeralSession {
    /// Overwrites volatile strings with zero bytes and shrinks allocations immediately.
    pub fn wipe(&mut self) {
        wipe_string(&mut self.last_ocr_text);
        wipe_string(&mut self.last_prompt);
        wipe_string(&mut self.last_answer);
    }
}

fn wipe_string(s: &mut String) {
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
    s.shrink_to_fit();
}

/// Events streamed back to the Dynamic Island UI during inference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum StreamEvent {
    Token(String),
    Done { ttft_ms: Option<u64>, total_ms: u64 },
}

#[derive(Debug, Error)]
pub enum InferenceError {
    #[error("invalid inference URL: {0}")]
    InvalidUrl(String),
    #[error("local_only policy blocked non-loopback host '{0}'")]
    NonLoopbackBlocked(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("upstream returned error status {0}: {1}")]
    UpstreamStatus(u16, String),
    #[error("failed to parse stream chunk: {0}")]
    Parse(String),
    #[error("{0}")]
    ModelNotCached(String),
    #[error("embedded engine unavailable: {0}")]
    EngineUnavailable(String),
    #[error("embedded model load failed: {0}")]
    EngineLoad(String),
    #[error("embedded inference failed: {0}")]
    EngineRun(String),
}

/// Validates that `endpoint` is a well-formed HTTP/HTTPS URL and, when `local_only`
/// is enabled, strictly targets loopback (`127.0.0.0/8`, `::1`, or `localhost`).
pub fn validate_endpoint_loopback(endpoint: &str, local_only: bool) -> Result<Url, InferenceError> {
    let url = Url::parse(endpoint).map_err(|e| InferenceError::InvalidUrl(e.to_string()))?;

    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(InferenceError::InvalidUrl(format!(
                "unsupported scheme '{other}'"
            )))
        }
    }

    let host = url
        .host_str()
        .ok_or_else(|| InferenceError::InvalidUrl("missing host".to_string()))?;

    if local_only {
        let stripped = host.trim_start_matches('[').trim_end_matches(']');
        let is_loopback_name = stripped.eq_ignore_ascii_case("localhost");
        let is_loopback_ip = stripped
            .parse::<IpAddr>()
            .map(|ip| !ip.is_unspecified() && is_local_only_ip(&ip))
            .unwrap_or(false);

        if !is_loopback_name && !is_loopback_ip {
            return Err(InferenceError::NonLoopbackBlocked(host.to_string()));
        }
    }

    Ok(url)
}

/// Client dispatching to embedded in-process Gemma 4 or loopback HTTP providers.
pub struct LocalInferenceClient {
    http: reqwest::Client,
    pub gemma4: EmbeddedGemma4Engine,
}

impl LocalInferenceClient {
    /// Creates a client with embedded Gemma 4 plus a proxy-free HTTP client for loopback endpoints.
    pub fn new() -> Result<Self, InferenceError> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|e| InferenceError::Http(e.to_string()))?;
        Ok(Self {
            http,
            gemma4: EmbeddedGemma4Engine::new(),
        })
    }

    pub async fn gemma4_status(&self, config: &InferenceConfig) -> Gemma4Status {
        self.gemma4.status(&config.model).await
    }

    /// Explicitly downloads and caches Gemma 4 weights once, then enforces offline loading.
    pub async fn bootstrap_gemma4(&self, config: &InferenceConfig) -> Result<Gemma4Status, InferenceError> {
        self.gemma4.ensure_loaded(&config.model, true).await?;
        Ok(self.gemma4.status(&config.model).await)
    }

    /// Streams tokens from the configured local provider into `tx`.
    pub async fn stream_completion(
        &self,
        config: &InferenceConfig,
        user_prompt: &str,
        tx: mpsc::UnboundedSender<StreamEvent>,
    ) -> Result<String, InferenceError> {
        if config.provider_kind == ProviderKind::EmbeddedGemma4 {
            return self
                .gemma4
                .stream_chat(&config.model, &config.system_prompt, user_prompt, tx)
                .await;
        }

        let base_url = validate_endpoint_loopback(&config.endpoint, config.local_only)?;
        let timer = StageTimer::start();
        let mut ttft_ms: Option<u64> = None;
        let mut full_text = String::new();

        let resp = match config.provider_kind {
            ProviderKind::EmbeddedGemma4 => unreachable!(),
            ProviderKind::Ollama => {
                let target = base_url
                    .join("/api/chat")
                    .map_err(|e| InferenceError::InvalidUrl(e.to_string()))?;
                let body = serde_json::json!({
                    "model": config.model,
                    "stream": true,
                    "messages": [
                        { "role": "system", "content": config.system_prompt },
                        { "role": "user", "content": user_prompt }
                    ]
                });
                self.http
                    .post(target)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| InferenceError::Http(e.to_string()))?
            }
            ProviderKind::OpenAiCompatible => {
                let target = base_url
                    .join("/v1/chat/completions")
                    .map_err(|e| InferenceError::InvalidUrl(e.to_string()))?;
                let body = serde_json::json!({
                    "model": config.model,
                    "stream": true,
                    "messages": [
                        { "role": "system", "content": config.system_prompt },
                        { "role": "user", "content": user_prompt }
                    ]
                });
                self.http
                    .post(target)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| InferenceError::Http(e.to_string()))?
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            return Err(InferenceError::UpstreamStatus(status.as_u16(), err_body));
        }

        let mut byte_stream = resp.bytes_stream();
        let mut line_buf = String::new();

        while let Some(chunk_res) = byte_stream.next().await {
            let chunk = chunk_res.map_err(|e| InferenceError::Http(e.to_string()))?;
            let text_chunk = String::from_utf8_lossy(&chunk);
            line_buf.push_str(&text_chunk);

            while let Some(newline_idx) = line_buf.find('\n') {
                let raw_line = line_buf[..newline_idx].trim().to_string();
                line_buf.drain(..=newline_idx);

                if raw_line.is_empty() {
                    continue;
                }

                if let Some(delta) = parse_stream_line(config.provider_kind, &raw_line)? {
                    if !delta.is_empty() {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(timer.elapsed_ms());
                        }
                        full_text.push_str(&delta);
                        let _ = tx.send(StreamEvent::Token(delta));
                    }
                }
            }
        }

        let trailing = line_buf.trim().to_string();
        if !trailing.is_empty() {
            if let Some(delta) = parse_stream_line(config.provider_kind, &trailing)? {
                if !delta.is_empty() {
                    if ttft_ms.is_none() {
                        ttft_ms = Some(timer.elapsed_ms());
                    }
                    full_text.push_str(&delta);
                    let _ = tx.send(StreamEvent::Token(delta));
                }
            }
        }

        let total_ms = timer.elapsed_ms();
        let _ = tx.send(StreamEvent::Done { ttft_ms, total_ms });
        Ok(full_text)
    }

    /// Unloads the active model from memory/VRAM (drops in-process Gemma 4 or sends `keep_alive: 0` to Ollama).
    pub async fn unload_model(&self, config: &InferenceConfig) -> Result<(), InferenceError> {
        match config.provider_kind {
            ProviderKind::EmbeddedGemma4 => {
                self.gemma4.unload().await;
                Ok(())
            }
            ProviderKind::Ollama => {
                let base_url = validate_endpoint_loopback(&config.endpoint, config.local_only)?;
                let target = base_url
                    .join("/api/generate")
                    .map_err(|e| InferenceError::InvalidUrl(e.to_string()))?;

                let body = serde_json::json!({
                    "model": config.model,
                    "keep_alive": 0
                });
                let _ = self.http.post(target).json(&body).send().await;
                Ok(())
            }
            ProviderKind::OpenAiCompatible => Ok(()),
        }
    }
}

/// Parses a single NDJSON (Ollama) or SSE `data:` (OpenAI-compatible) line into a token delta.
pub fn parse_stream_line(
    kind: ProviderKind,
    line: &str,
) -> Result<Option<String>, InferenceError> {
    match kind {
        ProviderKind::EmbeddedGemma4 => Ok(None),
        ProviderKind::Ollama => {
            #[derive(Deserialize)]
            struct OllamaMsg {
                content: Option<String>,
            }
            #[derive(Deserialize)]
            struct OllamaChunk {
                message: Option<OllamaMsg>,
                response: Option<String>,
                done: Option<bool>,
            }
            let parsed: OllamaChunk =
                serde_json::from_str(line).map_err(|e| InferenceError::Parse(e.to_string()))?;
            if parsed.done.unwrap_or(false) && parsed.message.is_none() && parsed.response.is_none()
            {
                return Ok(None);
            }
            let token = parsed
                .message
                .and_then(|m| m.content)
                .or(parsed.response);
            Ok(token)
        }
        ProviderKind::OpenAiCompatible => {
            let payload = match line.strip_prefix("data:") {
                Some(rest) => rest.trim(),
                None => return Ok(None),
            };
            if payload == "[DONE]" || payload.is_empty() {
                return Ok(None);
            }
            #[derive(Deserialize)]
            struct Delta {
                content: Option<String>,
            }
            #[derive(Deserialize)]
            struct Choice {
                delta: Option<Delta>,
            }
            #[derive(Deserialize)]
            struct SseChunk {
                choices: Option<Vec<Choice>>,
            }
            let parsed: SseChunk =
                serde_json::from_str(payload).map_err(|e| InferenceError::Parse(e.to_string()))?;
            let token = parsed
                .choices
                .and_then(|mut c| c.pop())
                .and_then(|c| c.delta)
                .and_then(|d| d.content);
            Ok(token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn defaults_to_embedded_gemma4_and_local_only() {
        let cfg = InferenceConfig::default();
        assert_eq!(cfg.provider_kind, ProviderKind::EmbeddedGemma4);
        assert_eq!(cfg.model, DEFAULT_GEMMA4_MODEL_ID);
        assert!(cfg.local_only);
    }

    #[test]
    fn enforces_loopback_policy() {
        assert!(validate_endpoint_loopback("http://127.0.0.1:11434", true).is_ok());
        assert!(validate_endpoint_loopback("http://localhost:11434", true).is_ok());
        assert!(validate_endpoint_loopback("http://[::1]:8080", true).is_ok());

        let blocked = validate_endpoint_loopback("https://api.openai.com", true);
        assert!(matches!(blocked, Err(InferenceError::NonLoopbackBlocked(_))));

        let unspec = validate_endpoint_loopback("http://0.0.0.0:11434", true);
        assert!(matches!(unspec, Err(InferenceError::NonLoopbackBlocked(_))));

        assert!(validate_endpoint_loopback("https://api.openai.com", false).is_ok());
    }

    #[test]
    fn parses_ollama_and_openai_stream_lines() {
        let ollama_line = r#"{"message":{"role":"assistant","content":"Hello"},"done":false}"#;
        assert_eq!(
            parse_stream_line(ProviderKind::Ollama, ollama_line).unwrap(),
            Some("Hello".to_string())
        );

        let sse_line = r#"data: {"choices":[{"delta":{"content":" world"}}]}"#;
        assert_eq!(
            parse_stream_line(ProviderKind::OpenAiCompatible, sse_line).unwrap(),
            Some(" world".to_string())
        );
        assert_eq!(
            parse_stream_line(ProviderKind::OpenAiCompatible, "data: [DONE]").unwrap(),
            None
        );
    }

    #[test]
    fn wipes_ephemeral_session_buffers() {
        let mut session = EphemeralSession {
            last_ocr_text: "sensitive screen text".to_string(),
            last_prompt: "prompt".to_string(),
            last_answer: "answer".to_string(),
        };
        session.wipe();
        assert!(session.last_ocr_text.is_empty());
        assert!(session.last_prompt.is_empty());
        assert!(session.last_answer.is_empty());
        assert_eq!(session.last_ocr_text.capacity(), 0);
    }

    #[tokio::test]
    async fn streams_from_local_loopback_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let body = concat!(
                    "{\"message\":{\"content\":\"Local \"},\"done\":false}\n",
                    "{\"message\":{\"content\":\"OK\"},\"done\":false}\n",
                    "{\"done\":true}\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let client = LocalInferenceClient::new().unwrap();
        let cfg = InferenceConfig {
            endpoint: format!("http://{addr}"),
            provider_kind: ProviderKind::Ollama,
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let full = client.stream_completion(&cfg, "ping", tx).await.unwrap();
        assert_eq!(full, "Local OK");

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(matches!(events.first(), Some(StreamEvent::Token(t)) if t == "Local "));
        assert!(matches!(events.last(), Some(StreamEvent::Done { .. })));
    }
}
