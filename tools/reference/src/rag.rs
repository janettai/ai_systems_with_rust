//! Retrieval-augmented answers: rerank, cite, answer.
use crate::claude::{CitationsConfig, Client, ContentBlock, Effort, SearchResult};
use crate::retrieval::Chunk;
use crate::workflows::ask;
use schemars::JsonSchema;
use serde::Deserialize;

/// An embedder backed by a local embedding server (here, Ollama's `/api/embed`).
pub struct LocalEmbedder {
    pub url: String,   // e.g. "http://127.0.0.1:11434/api/embed"
    pub model: String, // e.g. an all-MiniLM or nomic-embed model you've pulled
}

impl LocalEmbedder {
    pub async fn embed_async(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Embeddings {
            embeddings: Vec<Vec<f32>>,
        }
        let body = serde_json::json!({ "model": self.model, "input": texts });
        let resp = reqwest::Client::new().post(&self.url).json(&body).send().await?.error_for_status()?;
        let out: Embeddings = resp.json().await?;
        anyhow::ensure!(out.embeddings.len() == texts.len(), "expected one vector per text");
        Ok(out.embeddings)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Relevance {
    pub index: u32,
    /// True if this code helps answer the question
    pub relevant: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Judgments {
    pub judgments: Vec<Relevance>,
}

pub async fn rerank(client: &Client, question: &str, candidates: &[&Chunk], keep: usize) -> Vec<usize> {
    let listing: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let text: String = c.text.chars().take(1500).collect();
            format!("<candidate index=\"{i}\" location=\"{}:{}\">\n{text}\n</candidate>", c.path, c.start)
        })
        .collect();
    let req = ask(
        "Judge which code snippets help answer a question about a codebase. Judge every candidate.",
        format!("Question: {question}\n\n{}", listing.join("\n\n")),
        4_000,
        Effort::Low,
    );
    let judged = match client.parse::<Judgments>(&req).await {
        Ok((j, _)) => j.judgments,
        Err(_) => Vec::new(), // fall back to the fused order
    };
    let mut chosen: Vec<usize> = Vec::new();
    for j in judged {
        let i = j.index as usize;
        if j.relevant && i < candidates.len() && !chosen.contains(&i) {
            chosen.push(i);
        }
    }
    let rest: Vec<usize> = (0..candidates.len()).filter(|i| !chosen.contains(i)).collect();
    chosen.extend(rest);
    chosen.truncate(keep);
    chosen
}

pub fn as_search_result(c: &Chunk) -> ContentBlock {
    SearchResult {
        source: format!("{}:{}", c.path, c.start),
        title: format!("{}: {}", c.path, c.name),
        content: vec![ContentBlock::text(c.text.clone())],
        citations: CitationsConfig { enabled: true },
    }
    .into()
}

