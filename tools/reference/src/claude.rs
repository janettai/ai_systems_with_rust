//! A minimal client for the Messages API.

use serde::{Deserialize, Serialize};

const API_VERSION: &str = "2026-10-21";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System, // mid-conversation operator messages (chapter 3)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message { role: Role::User, content: vec![ContentBlock::text(text)] }
    }

    pub fn system(text: impl Into<String>) -> Self {
        Message { role: Role::System, content: vec![ContentBlock::text(text)] }
    }
}

/// A block we understand, or the exact JSON of one we don't.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ContentBlock {
    Known(Block),
    Other(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Block {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citations: Option<Vec<serde_json::Value>>, // kept verbatim; read through `citations()`
    },
    Thinking { thinking: String, signature: String },
    ToolUse { id: String, name: String, input: serde_json::Value },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Known(Block::Text { text: text.into(), citations: None })
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentBlock::Known(Block::Text { text, .. }) => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Request {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    /// Automatic caching: a breakpoint on the last cacheable block, moving as the conversation grows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_management: Option<ContextManagement>,
    /// "fast" for higher output speed at a higher price (Opus 5.5); absent for standard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
    /// Beta features, sent as the `anthropic-beta` header rather than in the body.
    #[serde(skip)]
    pub betas: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    Standard,
    Fast,
}

/// The system prompt: plain text, or text blocks that can carry cache breakpoints.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum System {
    Text(String),
    Blocks(Vec<SystemBlock>),
}

impl From<&str> for System {
    fn from(text: &str) -> Self {
        System::Text(text.to_string())
    }
}

impl From<String> for System {
    fn from(text: String) -> Self {
        System::Text(text)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "text")]
pub struct SystemBlock {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(tag = "type", rename = "ephemeral")]
pub struct CacheControl {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>, // "1h" for an hour; absent for five minutes
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextManagement {
    pub edits: Vec<ContextEdit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ContextEdit {
    #[serde(rename = "clear_tool_uses_20250919")]
    ClearToolUses { trigger: Threshold, keep: Keep, clear_at_least: Threshold },
    #[serde(rename = "compact_20260112")]
    Compact,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "input_tokens")]
pub struct Threshold {
    pub value: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "tool_uses")]
pub struct Keep {
    pub value: u32,
}

/// A tool in the request: one we define, or one whose schema is built into the model.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ToolSpec {
    Custom(ToolDefinition),
    Builtin {
        #[serde(rename = "type")]
        kind: String, // e.g. "memory_20250818"
        name: String,
    },
}

impl ToolSpec {
    pub fn name(&self) -> &str {
        match self {
            ToolSpec::Custom(d) => &d.name,
            ToolSpec::Builtin { name, .. } => name,
        }
    }
}

/// What the model is told about a tool. The schema comes from the tool's argument type.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub strict: bool,
}

/// An opaque end-user identifier the provider can use to investigate abuse. Never personal data.
#[derive(Debug, Clone, Serialize)]
pub struct Metadata {
    pub user_id: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct OutputConfig {
    pub effort: Effort,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<OutputFormat>,
    /// A token allowance for the whole agentic task, shown to the model as a countdown (beta).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<TaskBudget>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "tokens")]
pub struct TaskBudget {
    pub total: u64, // at least 20,000
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputFormat {
    JsonSchema { schema: serde_json::Value },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    pub model: String,
    pub content: Vec<ContentBlock>,
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub stop_details: Option<StopDetails>,
    pub usage: Usage,
    #[serde(default, skip_deserializing)]
    pub request_id: Option<String>,
}

/// A citation the API attached to a text block (chapter 7).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Citation {
    SearchResultLocation { source: String, cited_text: String, search_result_index: usize },
    #[serde(other)]
    Other,
}

impl ContentBlock {
    pub fn citations(&self) -> Vec<Citation> {
        match self {
            ContentBlock::Known(Block::Text { citations: Some(cs), .. }) => {
                cs.iter().filter_map(|c| serde_json::from_value(c.clone()).ok()).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A retrieved document, sent in a user message so the model can cite it.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "search_result")]
pub struct SearchResult {
    pub source: String,
    pub title: String,
    pub content: Vec<ContentBlock>,
    pub citations: CitationsConfig,
}

#[derive(Debug, Clone, Serialize)]
pub struct CitationsConfig {
    pub enabled: bool,
}

impl From<SearchResult> for ContentBlock {
    fn from(result: SearchResult) -> Self {
        ContentBlock::Other(serde_json::to_value(result).expect("search results serialize"))
    }
}

impl Response {
    /// The concatenated text blocks.
    pub fn text(&self) -> String {
        self.content.iter().filter_map(ContentBlock::as_text).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    StopSequence,
    ToolUse,
    PauseTurn,
    Refusal,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopDetails {
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    /// Which speed actually served the request, when the API reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ANTHROPIC_API_KEY is not set")]
    MissingKey,
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("could not decode response: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("stream error: {0}")]
    Stream(String),
    #[error("attempt timed out after {0:?}")]
    Timeout(std::time::Duration),
    #[error("no usable output (stop_reason: {0:?})")]
    Unusable(Option<StopReason>),
    #[error("API error {status} (request {request_id:?}): {body}")]
    Api {
        status: reqwest::StatusCode,
        request_id: Option<String>,
        retry_after: Option<std::time::Duration>,
        should_retry: Option<bool>,
        body: String,
    },
}

pub struct Client {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    limit: Option<std::sync::Arc<tokio::sync::Semaphore>>,
}

const BASE_URL: &str = "https://api.anthropic.com";

fn beta_header(betas: &[String]) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if !betas.is_empty() {
        let value = betas.join(",").parse().expect("beta names are valid header values");
        headers.insert("anthropic-beta", value);
    }
    headers
}

fn request_id(resp: &reqwest::Response) -> Option<String> {
    resp.headers().get("request-id").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

impl Client {
    pub fn from_env() -> Result<Self, Error> {
        let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| Error::MissingKey)?;
        Ok(Client::new(api_key, BASE_URL))
    }

    pub fn new(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("TLS backend initializes");
        Client { http, api_key: api_key.into(), base_url: base_url.into(), limit: None }
    }

    /// At most `n` requests in flight from this client, across every task that shares it.
    pub fn with_concurrency(mut self, n: usize) -> Self {
        self.limit = Some(std::sync::Arc::new(tokio::sync::Semaphore::new(n)));
        self
    }

    /// POST a JSON body; turn any non-2xx status into `Error::Api`.
    pub(crate) async fn post(&self, path: &str, body: &impl Serialize, betas: &[String]) -> Result<reqwest::Response, Error> {
        let _permit = match &self.limit {
            Some(limit) => Some(limit.acquire().await.expect("the semaphore is never closed")),
            None => None,
        };
        let resp = self
            .http
            .post(format!("{}{path}", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .headers(beta_header(betas))
            .json(body)
            .send()
            .await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let (status, request_id) = (resp.status(), request_id(&resp));
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok());
        let retry_after = header("retry-after")
            .and_then(|v| v.parse::<f64>().ok())
            .and_then(|s| std::time::Duration::try_from_secs_f64(s).ok()); // negative, NaN, huge: ignore
        let should_retry = header("x-should-retry").map(|v| v == "true");
        let body = resp.text().await?;
        Err(Error::Api { status, request_id, retry_after, should_retry, body })
    }

    pub async fn create(&self, request: &Request) -> Result<Response, Error> {
        let resp = self.post("/v1/messages", request, &request.betas).await?;
        let request_id = request_id(&resp);
        let mut response: Response = resp.json().await?;
        response.request_id = request_id;
        Ok(response)
    }

    /// Constrain the response to `T`'s schema, then parse it into a `T`.
    pub async fn parse<T>(&self, request: &Request) -> Result<(T, Response), Error>
    where
        T: serde::de::DeserializeOwned + schemars::JsonSchema,
    {
        let mut request = request.clone();
        let config = request.output_config.get_or_insert_with(OutputConfig::default);
        config.format = Some(OutputFormat::JsonSchema { schema: crate::schema::output_schema::<T>() });
        let response = self.create(&request).await?;
        if response.stop_reason != Some(StopReason::EndTurn) {
            return Err(Error::Unusable(response.stop_reason));
        }
        let text: String = response.content.iter().filter_map(ContentBlock::as_text).collect();
        let value = serde_json::from_str(&text)?;
        Ok((value, response))
    }

    /// GET a JSON resource (batch status, and so on), with the same headers and errors as `post`.
    pub(crate) async fn get(&self, url: &str) -> Result<reqwest::Response, Error> {
        self.get_beta(url, &[]).await
    }

    /// `get`, with beta features in the `anthropic-beta` header (appendix C's sessions).
    pub(crate) async fn get_beta(&self, url: &str, betas: &[String]) -> Result<reqwest::Response, Error> {
        let resp = self.http.get(url).header("x-api-key", &self.api_key).header("anthropic-version", API_VERSION).headers(beta_header(betas)).send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let (status, request_id) = (resp.status(), request_id(&resp));
        let body = resp.text().await?;
        Err(Error::Api { status, request_id, retry_after: None, should_retry: None, body })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn count_tokens(&self, request: &Request) -> Result<u64, Error> {
        #[derive(Serialize)]
        struct Count<'a> {
            model: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            system: Option<&'a System>,
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            tools: &'a [ToolSpec],
            messages: &'a [Message],
        }
        #[derive(Deserialize)]
        struct Counted {
            input_tokens: u64,
        }
        let body = Count {
            model: &request.model,
            system: request.system.as_ref(),
            tools: &request.tools,
            messages: &request.messages,
        };
        let counted: Counted = self.post("/v1/messages/count_tokens", &body, &request.betas).await?.json().await?;
        Ok(counted.input_tokens)
    }

    pub async fn stream(&self, request: &Request) -> Result<crate::stream::EventStream, Error> {
        #[derive(Serialize)]
        struct Streaming<'a> {
            #[serde(flatten)]
            request: &'a Request,
            stream: bool,
        }
        let resp = self.post("/v1/messages", &Streaming { request, stream: true }, &request.betas).await?;
        Ok(crate::stream::EventStream::new(resp))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn hostile_retry_after_is_ignored() {
        for value in ["-1", "NaN", "inf", "1e30", "2"] {
            let app = axum::Router::new().route("/v1/messages", axum::routing::post(move || async move {
                (axum::http::StatusCode::TOO_MANY_REQUESTS, [("retry-after", value)], "{}")
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let req = Request { model: "claude-opus-5-5".into(), max_tokens: 10, messages: vec![Message::user("hi")], ..Default::default() };
            match Client::new("k", base).create(&req).await {
                Err(Error::Api { retry_after, .. }) => println!("retry-after: {value:5} -> {retry_after:?}"),
                other => println!("retry-after: {value:5} -> unexpected {other:?}"),
            }
        }
    }

    use super::*;

    const RESPONSE: &str = r#"{
        "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
        "content": [
            {"type": "thinking", "thinking": "", "signature": "EuYB..."},
            {"type": "some_future_block", "data": {"x": 1}},
            {"type": "text", "text": "Too Many Requests."}
        ],
        "stop_reason": "end_turn", "stop_details": null,
        "usage": {"input_tokens": 21, "output_tokens": 9,
                  "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
    }"#;

    #[test]
    fn unknown_blocks_survive_a_round_trip() {
        let r: Response = serde_json::from_str(RESPONSE).unwrap();
        assert_eq!(r.content[2].as_text(), Some("Too Many Requests."));
        let original: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
        let back = serde_json::to_value(&r.content).unwrap();
        assert_eq!(back, original["content"]);
    }

    #[test]
    fn a_closed_enum_rejects_the_whole_response() {
        #[derive(Debug, Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        #[allow(dead_code)]
        enum Strict {
            Text { text: String },
            Thinking { thinking: String, signature: String },
        }
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct StrictResponse {
            content: Vec<Strict>,
        }
        let err = serde_json::from_str::<StrictResponse>(RESPONSE).unwrap_err();
        println!("{err}");
    }

    #[test]
    fn refusal_with_empty_content() {
        let r: Response = serde_json::from_str(r#"{"id":"msg_02","model":"claude-opus-5-5","content":[],
            "stop_reason":"refusal","stop_details":{"category":"cyber","explanation":null},
            "usage":{"input_tokens":30,"output_tokens":0}}"#).unwrap();
        assert_eq!(r.stop_reason, Some(StopReason::Refusal));
        assert!(r.content.is_empty());
    }

    #[test]
    fn requests_serialize_to_the_wire_format() {
        let req = Request {
            model: "claude-opus-5-5".into(), max_tokens: 1024, system: Some("You are a terse assistant.".into()),
            messages: vec![Message::user("What does HTTP status 429 mean?")],
            output_config: Some(OutputConfig { effort: Effort::Medium, ..Default::default() }),
            ..Default::default()
        };
        println!("{}", serde_json::to_string_pretty(&req).unwrap());
        let r: StopReason = serde_json::from_str("\"compaction\"").unwrap();
        assert_eq!(r, StopReason::Other);
    }
}
