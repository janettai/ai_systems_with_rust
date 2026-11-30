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
    Text { text: String },
    Thinking { thinking: String, signature: String },
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Known(Block::Text { text: text.into() })
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentBlock::Known(Block::Text { text }) => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Request {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputFormat {
    JsonSchema { schema: serde_json::Value },
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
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
    #[error("no usable output (stop_reason: {0:?})")]
    Unusable(Option<StopReason>),
    #[error("API error {status} (request {request_id:?}): {body}")]
    Api { status: reqwest::StatusCode, request_id: Option<String>, body: String },
}

pub struct Client {
    http: reqwest::Client,
    api_key: String,
}

const BASE_URL: &str = "https://api.anthropic.com";

fn request_id(resp: &reqwest::Response) -> Option<String> {
    resp.headers().get("request-id").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

impl Client {
    pub fn from_env() -> Result<Self, Error> {
        let api_key = std::env::var("ANTHROPIC_API_KEY").map_err(|_| Error::MissingKey)?;
        Ok(Client { http: reqwest::Client::new(), api_key })
    }

    /// POST a JSON body; turn any non-2xx status into `Error::Api`.
    async fn post(&self, path: &str, body: &impl Serialize) -> Result<reqwest::Response, Error> {
        let resp = self
            .http
            .post(format!("{BASE_URL}{path}"))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(body)
            .send()
            .await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let (status, request_id) = (resp.status(), request_id(&resp));
        let body = resp.text().await?;
        Err(Error::Api { status, request_id, body })
    }

    pub async fn create(&self, request: &Request) -> Result<Response, Error> {
        let resp = self.post("/v1/messages", request).await?;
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

    pub async fn count_tokens(&self, request: &Request) -> Result<u64, Error> {
        #[derive(Serialize)]
        struct Count<'a> {
            model: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            system: Option<&'a str>,
            messages: &'a [Message],
        }
        #[derive(Deserialize)]
        struct Counted {
            input_tokens: u64,
        }
        let body = Count {
            model: &request.model,
            system: request.system.as_deref(),
            messages: &request.messages,
        };
        let counted: Counted = self.post("/v1/messages/count_tokens", &body).await?.json().await?;
        Ok(counted.input_tokens)
    }

    pub async fn stream(&self, request: &Request) -> Result<crate::stream::EventStream, Error> {
        #[derive(Serialize)]
        struct Streaming<'a> {
            #[serde(flatten)]
            request: &'a Request,
            stream: bool,
        }
        let resp = self.post("/v1/messages", &Streaming { request, stream: true }).await?;
        Ok(crate::stream::EventStream::new(resp))
    }
}
