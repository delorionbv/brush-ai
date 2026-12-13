//! OpenAI-compatible HTTP and SSE streaming client.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::{Stream, StreamExt as _};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::credentials::SecretString;
use crate::error::{LlmError, LlmErrorCategory};

const MAX_RETRIES: usize = 2;

/// Conversation message role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// System / policy instructions.
    System,
    /// User prompt or input.
    User,
    /// Assistant response or tool call request.
    Assistant,
    /// Tool execution observation paired by `tool_call_id`.
    Tool,
}

/// A tool call issued by the assistant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned call identifier.
    pub id: String,
    /// Tool function name.
    pub name: String,
    /// Raw JSON object arguments string.
    pub arguments: String,
}

/// Partial tool call delta emitted during streaming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallDelta {
    /// Zero-based tool call index within the completion choice.
    pub index: usize,
    /// Call identifier (typically present in the first chunk).
    pub id: Option<String>,
    /// Tool function name (typically present in the first chunk).
    pub name: Option<String>,
    /// Fragment of the JSON arguments string.
    pub arguments_delta: Option<String>,
}

/// A role-tagged conversation message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Message author role.
    pub role: Role,
    /// Message text content (if any).
    pub content: Option<String>,
    /// Assistant tool calls (when `role == Role::Assistant`).
    pub tool_calls: Vec<ToolCall>,
    /// Associated tool call ID (when `role == Role::Tool`).
    pub tool_call_id: Option<String>,
}

impl Message {
    /// Constructs a simple text message.
    #[must_use]
    pub fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// Constructs a tool observation message paired to `tool_call_id`.
    #[must_use]
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

/// `OpenAI` function tool schema definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Unique tool name.
    pub name: String,
    /// Human-readable description of what the tool does.
    pub description: String,
    /// JSON Schema object for parameters.
    pub parameters: serde_json::Value,
}

/// Immutable request to `/chat/completions`.
#[derive(Clone, Debug)]
pub struct CompletionRequest {
    /// Target model ID.
    pub model: String,
    /// Ordered conversation messages.
    pub messages: Vec<Message>,
    /// Optional tool definitions.
    pub tools: Vec<ToolDefinition>,
    /// Optional sampling temperature.
    pub temperature: Option<f32>,
    /// Optional maximum generated tokens.
    pub max_tokens: Option<u32>,
}

/// Token usage returned by provider when available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens billed/counted.
    pub prompt_tokens: Option<u64>,
    /// Completion tokens billed/counted.
    pub completion_tokens: Option<u64>,
    /// Total tokens billed/counted.
    pub total_tokens: Option<u64>,
}

/// Complete non-streaming response from `/chat/completions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionResponse {
    /// Assistant textual content.
    pub content: String,
    /// Tool calls requested by the assistant.
    pub tool_calls: Vec<ToolCall>,
    /// Provider finish reason (e.g., `"stop"`, `"tool_calls"`).
    pub finish_reason: Option<String>,
    /// Token usage when provided.
    pub usage: Option<Usage>,
}

/// Event yielded from a streaming completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// Incremental assistant text chunk.
    TextDelta(String),
    /// Incremental tool call chunk.
    ToolDelta(ToolCallDelta),
    /// Usage metadata event.
    Usage(Usage),
    /// Completion finished with optional finish reason.
    Finish {
        /// Provider finish reason.
        reason: Option<String>,
    },
}

/// Boxed async stream of completion events.
pub type CompletionStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, LlmError>> + Send>>;

/// Metadata about a model discovered via `GET /models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// Model identifier.
    pub id: String,
    /// Optional owner string.
    pub owned_by: Option<String>,
}

/// Provider-neutral LLM transport contract.
#[async_trait]
pub trait LlmClient: Send + Sync {
    /// Lists available models from `GET {base}/models`, sorted and deduplicated.
    async fn list_models(&self, cancel: &CancellationToken) -> Result<Vec<ModelInfo>, LlmError>;

    /// Executes a non-streaming chat completion request.
    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: &CancellationToken,
    ) -> Result<CompletionResponse, LlmError>;

    /// Executes a streaming SSE chat completion request.
    async fn stream(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<CompletionStream, LlmError>;
}

/// OpenAI-compatible HTTP/SSE client backed by `reqwest`.
pub struct OpenAiClient {
    http: reqwest::Client,
    base_url: String,
    api_key: Option<SecretString>,
    max_response_bytes: usize,
}

impl std::fmt::Debug for OpenAiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiClient")
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("max_response_bytes", &self.max_response_bytes)
            .finish_non_exhaustive()
    }
}

impl OpenAiClient {
    /// Creates a new OpenAI-compatible client with redirects disabled and explicit timeout/size limits.
    ///
    /// # Errors
    ///
    /// Returns [`LlmError`] if the underlying HTTP client fails to initialize.
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<SecretString>,
        timeout: Duration,
        max_response_bytes: usize,
    ) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|e| LlmError::new(LlmErrorCategory::Transport, e.to_string()))?;

        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key,
            max_response_bytes,
        })
    }

    fn auth_headers(&self) -> Result<HeaderMap, LlmError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(ref key) = self.api_key {
            let value = format!("Bearer {}", key.expose());
            let hv = HeaderValue::from_str(&value).map_err(|_| {
                LlmError::new(
                    LlmErrorCategory::Auth,
                    "credential contains invalid HTTP header bytes",
                )
            })?;
            headers.insert(AUTHORIZATION, hv);
        }
        Ok(headers)
    }

    async fn send_with_retry<F>(
        &self,
        cancel: &CancellationToken,
        mut build: F,
    ) -> Result<reqwest::Response, LlmError>
    where
        F: FnMut() -> Result<reqwest::RequestBuilder, LlmError>,
    {
        let mut attempt = 0usize;
        loop {
            if cancel.is_cancelled() {
                return Err(LlmError::new(
                    LlmErrorCategory::Cancelled,
                    "request cancelled",
                ));
            }

            let req = build()?;
            let resp_res = tokio::select! {
                () = cancel.cancelled() => {
                    return Err(LlmError::new(LlmErrorCategory::Cancelled, "request cancelled"));
                }
                res = req.send() => res,
            };

            let outcome = match resp_res {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => Err(map_http_error(resp).await),
                Err(err) => Err(map_reqwest_error(&err)),
            };

            match outcome {
                Ok(resp) => return Ok(resp),
                Err(err) if err.is_retryable() && attempt < MAX_RETRIES => {
                    attempt += 1;
                    let delay = retry_delay(attempt, err.retry_after_secs);
                    tokio::select! {
                        () = cancel.cancelled() => {
                            return Err(LlmError::new(LlmErrorCategory::Cancelled, "request cancelled during retry backoff"));
                        }
                        () = tokio::time::sleep(delay) => {}
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn read_bounded_bytes(
        &self,
        mut resp: reqwest::Response,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, LlmError> {
        let mut buf = Vec::new();
        loop {
            let next = tokio::select! {
                () = cancel.cancelled() => {
                    return Err(LlmError::new(LlmErrorCategory::Cancelled, "response read cancelled"));
                }
                chunk = resp.chunk() => chunk,
            };
            match next {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > self.max_response_bytes {
                        return Err(LlmError::new(
                            LlmErrorCategory::LimitExceeded,
                            format!(
                                "provider response exceeded max_response_bytes ({})",
                                self.max_response_bytes
                            ),
                        ));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(buf),
                Err(err) => return Err(map_reqwest_error(&err)),
            }
        }
    }
}

#[async_trait]
impl LlmClient for OpenAiClient {
    async fn list_models(&self, cancel: &CancellationToken) -> Result<Vec<ModelInfo>, LlmError> {
        let url = format!("{}/models", self.base_url);
        let resp = self
            .send_with_retry(cancel, || {
                Ok(self.http.get(&url).headers(self.auth_headers()?))
            })
            .await?;

        let bytes = self.read_bounded_bytes(resp, cancel).await?;
        let parsed: WireModelsResponse = serde_json::from_slice(&bytes).map_err(|e| {
            LlmError::new(
                LlmErrorCategory::Protocol,
                format!("invalid /models JSON: {e}"),
            )
        })?;

        let mut map: BTreeMap<String, ModelInfo> = BTreeMap::new();
        for item in parsed.data {
            if !item.id.trim().is_empty() {
                map.entry(item.id.clone()).or_insert(ModelInfo {
                    id: item.id,
                    owned_by: item.owned_by,
                });
            }
        }

        Ok(map.into_values().collect())
    }

    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: &CancellationToken,
    ) -> Result<CompletionResponse, LlmError> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = build_wire_request(&req, false);

        let resp = self
            .send_with_retry(cancel, || {
                Ok(self
                    .http
                    .post(&url)
                    .headers(self.auth_headers()?)
                    .json(&body))
            })
            .await?;

        let bytes = self.read_bounded_bytes(resp, cancel).await?;
        let parsed: WireChatCompletion = serde_json::from_slice(&bytes).map_err(|e| {
            LlmError::new(
                LlmErrorCategory::Protocol,
                format!("invalid /chat/completions JSON: {e}"),
            )
        })?;

        let choice = parsed.choices.into_iter().next().ok_or_else(|| {
            LlmError::new(
                LlmErrorCategory::Protocol,
                "provider returned empty choices array",
            )
        })?;

        let content = choice.message.content.unwrap_or_default();
        let tool_calls = choice
            .message
            .tool_calls
            .unwrap_or_default()
            .into_iter()
            .map(|tc| ToolCall {
                id: tc.id,
                name: tc.function.name,
                arguments: tc.function.arguments,
            })
            .collect();

        Ok(CompletionResponse {
            content,
            tool_calls,
            finish_reason: choice.finish_reason,
            usage: parsed.usage,
        })
    }

    async fn stream(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<CompletionStream, LlmError> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = build_wire_request(&req, true);

        let resp = self
            .send_with_retry(&cancel, || {
                Ok(self
                    .http
                    .post(&url)
                    .headers(self.auth_headers()?)
                    .json(&body))
            })
            .await?;

        let max_bytes = self.max_response_bytes;
        let byte_stream = resp.bytes_stream().map(|r| r.map(|b| b.to_vec()));

        let event_stream = futures::stream::unfold(
            SseState {
                byte_stream: Box::pin(byte_stream),
                cancel,
                buffer: Vec::new(),
                pending_events: std::collections::VecDeque::new(),
                total_bytes: 0,
                max_bytes,
                done: false,
            },
            |mut state| async move {
                loop {
                    if let Some(ev) = state.pending_events.pop_front() {
                        return Some((ev, state));
                    }
                    if state.done {
                        return None;
                    }
                    if state.cancel.is_cancelled() {
                        state.done = true;
                        return Some((
                            Err(LlmError::new(
                                LlmErrorCategory::Cancelled,
                                "stream cancelled",
                            )),
                            state,
                        ));
                    }

                    let next_chunk = tokio::select! {
                        () = state.cancel.cancelled() => {
                            state.done = true;
                            return Some((
                                Err(LlmError::new(LlmErrorCategory::Cancelled, "stream cancelled")),
                                state,
                            ));
                        }
                        chunk = state.byte_stream.next() => chunk,
                    };

                    match next_chunk {
                        Some(Ok(bytes)) => {
                            state.total_bytes = state.total_bytes.saturating_add(bytes.len());
                            if state.total_bytes > state.max_bytes {
                                state.done = true;
                                return Some((
                                    Err(LlmError::new(
                                        LlmErrorCategory::LimitExceeded,
                                        format!(
                                            "SSE stream exceeded max_response_bytes ({})",
                                            state.max_bytes
                                        ),
                                    )),
                                    state,
                                ));
                            }
                            state.buffer.extend_from_slice(&bytes);
                            drain_sse_frames(&mut state, false);
                        }
                        Some(Err(err)) => {
                            state.done = true;
                            return Some((Err(map_reqwest_error(&err)), state));
                        }
                        None => {
                            drain_sse_frames(&mut state, true);
                            state.done = true;
                            if state.pending_events.is_empty() {
                                return None;
                            }
                        }
                    }
                }
            },
        );

        Ok(Box::pin(event_stream))
    }
}

struct SseState {
    byte_stream: Pin<Box<dyn Stream<Item = Result<Vec<u8>, reqwest::Error>> + Send>>,
    cancel: CancellationToken,
    buffer: Vec<u8>,
    pending_events: std::collections::VecDeque<Result<StreamEvent, LlmError>>,
    total_bytes: usize,
    max_bytes: usize,
    done: bool,
}

fn drain_sse_frames(state: &mut SseState, eof: bool) {
    loop {
        if let Some(pos) = find_sse_separator(&state.buffer) {
            let (sep_idx, sep_len) = pos;
            let raw_frame: Vec<u8> = state.buffer.drain(..sep_idx).collect();
            state.buffer.drain(..sep_len);
            process_sse_frame(&raw_frame, state);
            if state.done {
                return;
            }
        } else if eof && !state.buffer.is_empty() {
            let raw_frame = std::mem::take(&mut state.buffer);
            process_sse_frame(&raw_frame, state);
            return;
        } else {
            return;
        }
    }
}

fn find_sse_separator(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        if buf.get(i..i + 4) == Some(b"\r\n\r\n") {
            return Some((i, 4));
        }
        if buf.get(i..i + 2) == Some(b"\n\n") {
            return Some((i, 2));
        }
        i += 1;
    }
    None
}

fn process_sse_frame(raw: &[u8], state: &mut SseState) {
    let Ok(text) = std::str::from_utf8(raw) else {
        state.done = true;
        state.pending_events.push_back(Err(LlmError::new(
            LlmErrorCategory::Protocol,
            "SSE frame contained invalid UTF-8",
        )));
        return;
    };

    let mut data_lines = Vec::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }

    if data_lines.is_empty() {
        return;
    }

    let payload = data_lines.join("\n");
    let trimmed = payload.trim();
    if trimmed == "[DONE]" {
        state.done = true;
        state
            .pending_events
            .push_back(Ok(StreamEvent::Finish { reason: None }));
        return;
    }

    let chunk: WireStreamChunk = match serde_json::from_str(trimmed) {
        Ok(c) => c,
        Err(e) => {
            state.done = true;
            state.pending_events.push_back(Err(LlmError::new(
                LlmErrorCategory::Protocol,
                format!("malformed SSE JSON chunk: {e}"),
            )));
            return;
        }
    };

    if let Some(usage) = chunk.usage {
        state
            .pending_events
            .push_back(Ok(StreamEvent::Usage(usage)));
    }

    for choice in chunk.choices {
        if let Some(content) = choice.delta.content
            && !content.is_empty()
        {
            state
                .pending_events
                .push_back(Ok(StreamEvent::TextDelta(content)));
        }
        if let Some(tool_calls) = choice.delta.tool_calls {
            for tc in tool_calls {
                let delta = ToolCallDelta {
                    index: tc.index.unwrap_or(0),
                    id: tc.id,
                    name: tc.function.as_ref().and_then(|f| f.name.clone()),
                    arguments_delta: tc.function.and_then(|f| f.arguments),
                };
                state
                    .pending_events
                    .push_back(Ok(StreamEvent::ToolDelta(delta)));
            }
        }
        if let Some(reason) = choice.finish_reason {
            state.pending_events.push_back(Ok(StreamEvent::Finish {
                reason: Some(reason),
            }));
        }
    }
}

fn retry_delay(attempt: usize, retry_after_secs: Option<u64>) -> Duration {
    if let Some(secs) = retry_after_secs {
        return Duration::from_secs(secs.min(30));
    }
    let base_ms = 250u64.saturating_mul(1u64 << attempt.min(4));
    let jitter_ms = u64::from(std::process::id() % 100);
    Duration::from_millis(base_ms.saturating_add(jitter_ms))
}

async fn map_http_error(resp: reqwest::Response) -> LlmError {
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let category = match status.as_u16() {
        401 | 403 => LlmErrorCategory::Auth,
        429 => LlmErrorCategory::RateLimit,
        400 | 404 | 422 => LlmErrorCategory::Unsupported,
        408 | 504 => LlmErrorCategory::Timeout,
        500..=599 => LlmErrorCategory::Transport,
        _ => LlmErrorCategory::Protocol,
    };

    let body_snippet = resp
        .text()
        .await
        .ok()
        .map(|s| truncate_chars(&s, 240))
        .unwrap_or_default();

    let msg = if body_snippet.is_empty() {
        format!("provider returned HTTP {status}")
    } else {
        format!("provider returned HTTP {status}: {body_snippet}")
    };

    let mut err = LlmError::new(category, msg).with_status(status.as_u16());
    if let Some(secs) = retry_after {
        err = err.with_retry_after(secs);
    }
    err
}

fn map_reqwest_error(err: &reqwest::Error) -> LlmError {
    if err.is_timeout() {
        LlmError::new(LlmErrorCategory::Timeout, err.to_string())
    } else {
        LlmError::new(LlmErrorCategory::Transport, err.to_string())
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

#[derive(Serialize)]
struct WireChatRequest<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireToolDefinition<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    stream: bool,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolFunctionRef<'a>,
}

#[derive(Serialize)]
struct WireToolFunctionRef<'a> {
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct WireToolDefinition<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: &'a ToolDefinition,
}

fn build_wire_request(req: &CompletionRequest, stream: bool) -> WireChatRequest<'_> {
    let messages = req
        .messages
        .iter()
        .map(|m| WireMessage {
            role: m.role,
            content: m.content.as_deref(),
            tool_calls: m
                .tool_calls
                .iter()
                .map(|tc| WireToolCall {
                    id: &tc.id,
                    kind: "function",
                    function: WireToolFunctionRef {
                        name: &tc.name,
                        arguments: &tc.arguments,
                    },
                })
                .collect(),
            tool_call_id: m.tool_call_id.as_deref(),
        })
        .collect();

    let tools = req
        .tools
        .iter()
        .map(|t| WireToolDefinition {
            kind: "function",
            function: t,
        })
        .collect();

    WireChatRequest {
        model: &req.model,
        messages,
        tools,
        temperature: req.temperature,
        max_tokens: req.max_tokens,
        stream,
    }
}

#[derive(Deserialize)]
struct WireModelsResponse {
    #[serde(default)]
    data: Vec<WireModel>,
}

#[derive(Deserialize)]
struct WireModel {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
}

#[derive(Deserialize)]
struct WireChatCompletion {
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: WireAssistantMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireAssistantMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WireResponseToolCall>>,
}

#[derive(Deserialize)]
struct WireResponseToolCall {
    id: String,
    function: WireResponseFunction,
}

#[derive(Deserialize)]
struct WireResponseFunction {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct WireStreamChunk {
    #[serde(default)]
    choices: Vec<WireStreamChoice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct WireStreamChoice {
    delta: WireStreamDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireStreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WireStreamToolCall>>,
}

#[derive(Deserialize)]
struct WireStreamToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<WireStreamFunction>,
}

#[derive(Deserialize)]
struct WireStreamFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    async fn spawn_stub_server(responses: Vec<&'static str>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for resp in responses {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });
        format!("http://{addr}/v1")
    }

    #[tokio::test]
    async fn list_models_and_complete_and_stream_work_against_local_stub() {
        let sse_body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let sse_resp = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                sse_body.len(),
                sse_body
            )
            .into_boxed_str(),
        );
        let models_body = r#"{"data":[{"id":"z-model"},{"id":"a-model"},{"id":"a-model"}]}"#;
        let models_resp = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                models_body.len(),
                models_body
            )
            .into_boxed_str(),
        );
        let complete_body = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#;
        let complete_resp = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                complete_body.len(),
                complete_body
            )
            .into_boxed_str(),
        );

        let base_url = spawn_stub_server(vec![models_resp, complete_resp, sse_resp]).await;
        let client = OpenAiClient::new(
            base_url,
            Some(SecretString::new("secret-token")),
            Duration::from_secs(5),
            1024 * 1024,
        )
        .unwrap();
        let cancel = CancellationToken::new();

        let models = client.list_models(&cancel).await.unwrap();
        assert_eq!(
            models.into_iter().map(|m| m.id).collect::<Vec<_>>(),
            vec!["a-model", "z-model"]
        );

        let req = CompletionRequest {
            model: String::from("a-model"),
            messages: vec![Message::text(Role::User, "hi")],
            tools: vec![],
            temperature: None,
            max_tokens: None,
        };
        let resp = client.complete(req.clone(), &cancel).await.unwrap();
        assert_eq!(resp.content, "ok");

        let mut stream = client.stream(req, cancel.clone()).await.unwrap();
        let mut text = String::new();
        while let Some(ev) = stream.next().await {
            if let StreamEvent::TextDelta(chunk) = ev.unwrap() {
                text.push_str(&chunk);
            }
        }
        assert_eq!(text, "Hello");
    }

    #[tokio::test]
    async fn auth_failure_does_not_leak_secret() {
        let base_url = spawn_stub_server(vec![
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
        ])
        .await;
        let secret = "sk-super-secret-value";
        let client = OpenAiClient::new(
            base_url,
            Some(SecretString::new(secret)),
            Duration::from_secs(5),
            1024,
        )
        .unwrap();
        let err = client
            .list_models(&CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err.category, LlmErrorCategory::Auth);
        assert!(!err.to_string().contains(secret));
        assert!(!format!("{client:?}").contains(secret));
    }
}
