# 7. Retrieval

## 1. Why This Exists

So far, `tern` has worked on one file the user names. Real questions don't come with the right file attached. "Where do we expire sessions?" or "how does the retry logic work?" are about a codebase of thousands of files, and the answer is in a few dozen lines somewhere among them. Sending everything isn't an option: even when it fits in the context window, chapter 2's arithmetic makes it absurdly expensive per question, and models answer less reliably when the relevant lines are buried in a million tokens of irrelevant ones.

**Retrieval** is the step that finds the few pieces of text worth showing the model. It's also the step most often responsible for bad answers: when a retrieval-augmented system gets something wrong, the usual cause isn't the model misreading good context, but the right context never reaching it.

This chapter builds retrieval from first principles, measures it on a real codebase (the Rust standard library's own source), finds where it fails, and then fixes those failures in layers: better chunking, lexical search, embeddings, hybrid ranking and reranking. At the end, `tern ask` can answer questions about a whole repository, citing the code it used. Everything up to the reranker runs offline, so every retrieval number in this chapter is measured, not described.

## 2. Mental Model

### Retrieve, then read

![Retrieval-augmented generation: find candidates, rank them, show the best to the model](../diagrams/ch07-pipeline.svg)

The pipeline has an offline half and an online half:

- **Offline (indexing):** split the corpus into **chunks**, the units you'll retrieve, and build an index over them.
- **Online (per question):** search the index for candidate chunks, rank them, put the best few into the prompt, and ask the model to answer from them, citing what it used.

Each stage can lose the answer. A chunk boundary can cut the relevant code in half. The search can rank the right chunk 293rd. The ranker can push it below the cut. Only after all three succeed does the model's ability to read code matter. So retrieval quality is measured separately from answer quality, with its own metric: **recall@k**, the fraction of questions for which the right chunk is somewhere in the top *k* results.

### Chunks are the unit of retrieval

What you retrieve is what the model sees, so chunks should be meaningful units on their own. For prose, that's paragraphs or sections. For code, the natural unit is an **item**: a function, a method, a struct, an enum, a trait. It has a name, a clear start and end, and usually answers "how does X work" by itself. Chunking code by fixed line counts slices functions in half and glues unrelated ones together.

A chunk also needs **context** it doesn't contain: which file it's in, which type it belongs to. A method called `remove` means little alone; `alloc/src/vec/mod.rs Vec::swap_remove` means a lot. Prepending that context to each chunk before indexing it costs a few tokens and helps every search method.

### Two ways to match

**Lexical search** matches words. A query and a chunk are similar if they share terms, especially rare ones. The standard scoring function, **BM25**, rewards a chunk for containing the query's terms, more so for rare terms (a match on `condvar` is worth more than a match on `get`), with diminishing returns for repeats and a penalty for long chunks that match by sheer size. It's fast, needs no model, and is excellent when the query uses the same words as the code. It fails when it doesn't: "make text all capitals" shares no words with `to_uppercase`.

**Semantic search** matches meaning. An **embedding model** maps each text to a vector (a list of a few hundred numbers) such that texts with similar meanings land close together. You embed every chunk once, embed the query at search time, and return the chunks whose vectors are nearest the query's. It can find `to_uppercase` for "make text all capitals" because the meanings are close, even though the words aren't. It's weaker at exact identifiers, error codes and rare names, which lexical search handles well.

The two fail differently, so combining them (**hybrid search**) is usually better than either alone.

### Ranking: cheap and broad, then expensive and precise

Search returns candidates ordered by a fast, rough score. A **reranker** then looks at the top few dozen candidates more carefully, reading each one against the question, and reorders them. Rerankers are too slow to run over the whole corpus, but over 30 candidates they can afford to be smart. A language model makes a good reranker; so do small models built for the job.

## 3. The Interface

Retrieval needs no special API: chunking, indexing and search are your code. The model enters at two points.

**Showing retrieved chunks with citations.** Retrieved chunks can be sent as `search_result` content blocks in a user message, each with a source and title, with citations enabled:

```json
{
  "type": "search_result",
  "source": "alloc/src/vec/mod.rs:2150",
  "title": "alloc/src/vec/mod.rs: Vec::swap_remove",
  "content": [{"type": "text", "text": "pub fn swap_remove(&mut self, index: usize) -> T { … }"}],
  "citations": {"enabled": true}
}
```

The model's answer then comes back split into text blocks, and the ones based on a search result carry a `citations` list pointing at it, with the exact text cited. Citations are generated by the API, not typed by the model as free text, so they always refer to a real result you sent. (They can't be combined with structured outputs, so a cited answer is prose.)

This is where chapter 1's design decision gets tested. A text block with `citations` has a field our `Block::Text` didn't know about, so `deny_unknown_fields` sent it to `ContentBlock::Other`, intact, and `as_text` skipped it: `tern` would have printed an answer with the cited sentences missing. Nothing crashed, which is better than a parse failure, but it's a reminder that "kept verbatim" means "kept", not "understood". `Text` now has the field:

<!-- check: in claude.rs -->
```rust
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citations: Option<Vec<serde_json::Value>>, // kept verbatim; read through `citations()`
    },
```

The citations stay as raw JSON, for the same reason as everything else in `ContentBlock`: an assistant message goes back to the API unchanged in a conversation, and a typed citation that dropped a field it didn't model would change it. Reading them goes through a typed view, and sending search results goes through a request-only type that converts into a `ContentBlock`:

<!-- check: in claude.rs -->
```rust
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
```

`#[serde(tag = "type", rename = "search_result")]` on a *struct* adds the `"type": "search_result"` field when serializing, the same tagging serde uses for enums. The `From` impl turns it into `ContentBlock::Other`, which serializes as exactly that JSON: `Other` works in both directions, for blocks we send but never receive as well as the reverse.

**Reranking**, if you use the model for it, is an ordinary structured-output call (chapter 4).

**Embeddings** come from a separate model. This book uses a small open embedding model running locally, behind a trait, so indexing works offline and costs nothing per query. Hosted embedding APIs work the same way: text in, vector out.

## 4. Small Example

The heart of lexical search is a tokenizer and a scoring loop. First, tokenization that understands code: split on anything that isn't a letter or digit, then split identifiers at case changes and digit boundaries, so `swap_remove` and `HTTPServer` match queries about "swap", "remove", "http" and "server":

<!-- check: in retrieval.rs -->
```rust
/// parse_http_header -> parse, http, header;  HTTPServer -> http, server;  to_uppercase -> to, uppercase
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = word.chars().collect();
        let mut start = 0;
        for i in 1..=chars.len() {
            let boundary = i == chars.len()
                || (chars[i].is_ascii_uppercase() && chars[i - 1].is_ascii_lowercase())
                || (chars[i].is_ascii_uppercase() && i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase()
                    && chars[i - 1].is_ascii_uppercase())
                || (chars[i].is_ascii_digit() != chars[i - 1].is_ascii_digit());
            if boundary {
                let t: String = chars[start..i].iter().collect::<String>().to_ascii_lowercase();
                if !t.is_empty() {
                    tokens.push(t);
                }
                start = i;
            }
        }
    }
    tokens
}
```

On the reference crate's test inputs:

```text
parse_http_header -> ["parse", "http", "header"]
HTTPServer -> ["http", "server"]
to_uppercase -> ["to", "uppercase"]
Vec::swap_remove -> ["vec", "swap", "remove"]
IOError -> ["io", "error"]
```

Then BM25 itself:

<!-- check: in retrieval.rs -->
```rust
pub struct Bm25 {
    k1: f64,
    b: f64,
    tf: Vec<HashMap<String, u32>>, // term counts per document
    lengths: Vec<f64>,
    avg_length: f64,
    idf: HashMap<String, f64>,
}

impl Bm25 {
    pub fn new(docs: &[String]) -> Self {
        let tf: Vec<HashMap<String, u32>> = docs
            .iter()
            .map(|d| {
                let mut counts = HashMap::new();
                for t in tokenize(d) {
                    *counts.entry(t).or_default() += 1;
                }
                counts
            })
            .collect();
        let lengths: Vec<f64> = tf.iter().map(|c| c.values().sum::<u32>() as f64).collect();
        let avg_length = lengths.iter().sum::<f64>() / lengths.len().max(1) as f64;
        let mut df: HashMap<&str, u32> = HashMap::new(); // documents containing each term
        for counts in &tf {
            for t in counts.keys() {
                *df.entry(t).or_default() += 1;
            }
        }
        let n = docs.len() as f64;
        let idf = df
            .into_iter()
            .map(|(t, f)| (t.to_string(), (1.0 + (n - f as f64 + 0.5) / (f as f64 + 0.5)).ln()))
            .collect();
        Bm25 { k1: 1.2, b: 0.75, tf, lengths, avg_length, idf }
    }

    /// (score, document index), best first; documents that match nothing are left out.
    pub fn search(&self, query: &str) -> Vec<(f64, usize)> {
        let terms: Vec<String> = tokenize(query).into_iter().filter(|t| self.idf.contains_key(t)).collect();
        let mut out: Vec<(f64, usize)> = Vec::new();
        for (i, counts) in self.tf.iter().enumerate() {
            let norm = 1.0 - self.b + self.b * self.lengths[i] / self.avg_length;
            let s: f64 = terms
                .iter()
                .filter_map(|t| counts.get(t).map(|&f| (t, f as f64)))
                .map(|(t, f)| self.idf[t] * f * (self.k1 + 1.0) / (f + self.k1 * norm))
                .sum();
            if s > 0.0 {
                out.push((s, i));
            }
        }
        out.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        out
    }
}
```

Read the scoring line as three ideas. `idf[t]` is large for rare terms and near zero for terms in almost every document. `f * (k1 + 1) / (f + k1 * norm)` grows with the term count but saturates, so the tenth `condvar` adds far less than the first. And `norm` makes long documents need more matches to score as highly as short ones. `k1` and `b` are the conventional defaults. Two Rust details: scores are `f64`, so the sort uses `total_cmp` (chapter 2's percentile had the same problem), and ties break on the document index, so the ranking is fully deterministic, which matters for section 8.

## 5. Build and Run

### Chunk by item

Python has an `ast` module in its standard library; Rust's equivalent is the `syn` crate, the parser behind most procedural macros. It turns a source file into a tree of items with exact spans. Line numbers need one extra feature on its span type:

```console
$ cargo add syn --features full,visit
$ cargo add proc-macro2 --features span-locations
```

<!-- check: in retrieval.rs -->
```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chunk {
    pub path: String, // relative to the repository root
    pub name: String, // qualified: "Vec::swap_remove"
    pub start: usize, // first line, 1-based, including doc comments and attributes
    pub end: usize,
    pub text: String,
}

impl Chunk {
    /// What the index sees: location and name first, then the code.
    pub fn indexed_text(&self) -> String {
        format!("{} {}\n{}", self.path, self.name, self.text)
    }
}

pub fn chunk_file(path: &Path, root: &Path) -> Vec<Chunk> {
    let Ok(source) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(file) = syn::parse_file(&source) else { return Vec::new() };
    let lines: Vec<&str> = source.lines().collect();
    let rel = path.strip_prefix(root).unwrap_or(path).display().to_string();
    let mut chunker = Chunker { path: rel, lines: &lines, chunks: Vec::new() };
    chunker.items(&file.items, "");
    chunker.chunks
}

struct Chunker<'a> {
    path: String,
    lines: &'a [&'a str],
    chunks: Vec<Chunk>,
}

impl Chunker<'_> {
    fn push(&mut self, name: String, span: proc_macro2::Span) {
        let (start, end) = (span.start().line, span.end().line);
        let text = self.lines[start - 1..end.min(self.lines.len())].join("\n");
        self.chunks.push(Chunk { path: self.path.clone(), name, start, end, text });
    }

    fn items(&mut self, items: &[syn::Item], prefix: &str) {
        for item in items {
            match item {
                syn::Item::Fn(f) => self.push(format!("{prefix}{}", f.sig.ident), f.span()),
                syn::Item::Struct(s) => self.push(format!("{prefix}{}", s.ident), s.span()),
                syn::Item::Enum(e) => self.push(format!("{prefix}{}", e.ident), e.span()),
                syn::Item::Trait(t) => {
                    let name = format!("{prefix}{}", t.ident);
                    for ti in &t.items {
                        if let syn::TraitItem::Fn(m) = ti {
                            self.push(format!("{name}::{}", m.sig.ident), m.span());
                        }
                    }
                    self.push(name, t.span()); // the whole trait, for questions about the trait itself
                }
                syn::Item::Impl(imp) => {
                    let ty = type_name(&imp.self_ty);
                    for ii in &imp.items {
                        if let syn::ImplItem::Fn(m) = ii {
                            self.push(format!("{prefix}{ty}::{}", m.sig.ident), m.span());
                        }
                    }
                }
                syn::Item::Mod(m) => {
                    if let Some((_, inner)) = &m.content {
                        self.items(inner, &format!("{prefix}{}::", m.ident));
                    }
                }
                _ => {} // use, const, static, macro_rules!, ...: see exercise 1
            }
        }
    }
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()).unwrap_or_default(),
        syn::Type::Reference(r) => type_name(&r.elem),
        syn::Type::Slice(_) => "slice".into(), // impl<T> [T] { ... }
        syn::Type::Array(_) => "array".into(),
        syn::Type::Ptr(_) => "ptr".into(),
        _ => "_".into(),
    }
}
```

Each free function, struct and enum is a chunk. Each method in an `impl` block is its own chunk, named after the type (`Vec::swap_remove`); each trait method with a body likewise, plus one chunk for the whole trait. Inline modules recurse with their name as a prefix. Spans in `syn` include attributes, and doc comments are attributes (`///` is sugar for `#[doc = "…"]`), so a chunk starts at its first doc-comment line: for the standard library, where every public item has a paragraph or more of documentation, that's a lot of matchable English. `use` declarations, constants and `macro_rules!` aren't chunked; section 9 shows what that costs.

A file that doesn't parse is skipped, not fatal. `syn` parses the Rust it was built for, and real repositories contain the occasional file it can't handle, or one that isn't valid Rust at all (a test fixture, a template).

### Measure on a real codebase

To see how this behaves on real code, index the standard library source that ships with Rust 1.100 (the `rust-src` component): the `src` directories of `core`, `alloc` and `std`, without `tests` and `benches` directories or `tests.rs` files. That's 967 files (2 of which `syn` couldn't parse), which become **16,598 chunks**. In a release build on an Apple M5 laptop, chunking takes 0.4–0.5 s, building the BM25 index 0.15 s, and each search 2–4 ms. Some queries:

```text
query: "remove an element from a vector by swapping with the last"
  1  27.43  alloc/src/vec/mod.rs:2150  Vec::swap_remove
  2  19.94  core/src/slice/rotate.rs:212  ptr_rotate_swap
  3  19.25  alloc/src/collections/vec_deque/mod.rs:2522  VecDeque::swap_remove_back

query: "how is a string split at a delimiter"
  1  23.22  core/src/str/mod.rs:1971  str::split_once
  2  22.13  core/src/str/mod.rs:1990  str::rsplit_once
  3  19.88  std/src/ffi/os_str.rs:1051  OsStr::split_at
```

Good results, when the question uses the code's words. To measure properly, label a set of questions with the chunk that answers each, and compute **recall@k**: for how many questions is the right chunk in the top *k*? Twelve labelled questions over the standard library:

| Question | Answering chunk | BM25 rank |
|---|---|---|
| remove an element from a vector by swapping it with the last one | `Vec::swap_remove` | 1 |
| read a whole file into a string | `fs::read_to_string` | 1 |
| split a string at the first occurrence of a delimiter | `str::split_once` | 1 |
| check whether a path is absolute | `Path::is_absolute` | 1 |
| remove consecutive duplicate elements from a vector | `Vec::dedup` | 1 |
| create a duration from a number of seconds | `Duration::from_secs` | 3 |
| wait on a condition variable but give up after some time | `Condvar::wait_timeout` | 10 |
| read an environment variable | `env::var` | 13 |
| pause the current thread for a while | `thread::sleep` | 52 |
| copy a borrowed slice into a new vector | `slice::to_vec` | 293 |
| make text all capitals | `str::to_uppercase` | no match |
| turn a string of digits into an integer | `from_str_radix` | not chunked |

```text
recall@1: 5/12    recall@5: 6/12    recall@10: 7/12    recall@20: 8/12
```

![BM25 rank of the answering chunk for each question](../diagrams/ch07-ranks.svg)

If `tern` shows the model the top 5 chunks, half these questions can't be answered correctly, whatever the model does. (Twelve questions is far too few to trust these numbers precisely; chapter 8 explains how far. They're enough to see the pattern.) The failures aren't random, and each has a different cause:

- **Vocabulary.** "Make text all capitals" has no word in common with `to_uppercase`'s code or docs, so BM25 gives it a score of zero. "Copy a borrowed slice into a new vector" shares words with half of `alloc`, and `Vec::from` and `Cow` outrank `to_vec`.
- **Duplicates.** "Pause the current thread" finds `thread::sleep` at 52 partly because the standard library has a `sleep` for every platform under `std/src/sys/` (Hermit, SGX, Solid, …), and spin-lock helpers that talk about threads and waiting crowd the top. A real repository has its own version of this: generated code, vendored copies, test doubles.
- **Macros.** `from_str_radix` isn't in the index at all. It's defined inside a `macro_rules!` that generates it once per integer type (`<$int_ty>::from_str_radix`), and a syntax-level chunker sees only the macro, which it doesn't chunk. Section 9 comes back to this.

The questions that scored well are worth a second look too: they happen to use the words the standard library's documentation uses. The std docs are unusually thorough, which flatters lexical search. Your codebase's comments are probably sparser, and its recall correspondingly lower.

### Add semantic search

An embedding model closes the vocabulary gap. The index stores one unit-length vector per chunk; search embeds the query and takes the nearest chunks by cosine similarity, which for unit vectors is just the dot product:

<!-- check: in retrieval.rs -->
```rust
/// Text in, one vector per text out. Any embedding model fits behind this.
pub trait Embedder {
    fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;
}

/// Unit-length vectors in one flat buffer: row i is `data[i * dim..(i + 1) * dim]`.
pub struct VectorIndex {
    dim: usize,
    data: Vec<f32>,
}

fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
}

impl VectorIndex {
    pub fn build(vectors: Vec<Vec<f32>>) -> Self {
        let dim = vectors.first().map_or(0, Vec::len);
        let mut data = Vec::with_capacity(vectors.len() * dim);
        for mut v in vectors {
            assert_eq!(v.len(), dim, "every vector must have the same dimension");
            normalize(&mut v);
            data.extend_from_slice(&v);
        }
        VectorIndex { dim, data }
    }

    /// (cosine similarity, chunk index) for the k nearest chunks, best first.
    pub fn search(&self, mut query: Vec<f32>, k: usize) -> Vec<(f32, usize)> {
        normalize(&mut query);
        let mut sims: Vec<(f32, usize)> = self
            .data
            .chunks_exact(self.dim)
            .map(|row| row.iter().zip(&query).map(|(a, b)| a * b).sum())
            .zip(0..)
            .collect();
        let k = k.min(sims.len());
        if k == 0 {
            return Vec::new();
        }
        sims.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0)); // top k, unordered
        sims.truncate(k);
        sims.sort_by(|a, b| b.0.total_cmp(&a.0));
        sims
    }
}
```

Two layout decisions. The vectors live in **one flat `Vec<f32>`**, row after row, not a `Vec<Vec<f32>>`: one allocation, rows adjacent in memory, and `chunks_exact(dim)` walks them in order, which is the access pattern caches and the auto-vectorizer like. And the top *k* come from `select_nth_unstable_by`, which partitions in linear time around the *k*-th best, so only those *k* get sorted, not all 16,598. With random 384-dimensional vectors standing in for real embeddings (dimension and count are what determine the cost), a search over 16,598 chunks takes about 1.9 ms in a release build on the same laptop. Brute force is fine up to hundreds of thousands of chunks; beyond that, an approximate nearest-neighbour index (HNSW, via a crate or a vector database) trades a little accuracy for a lot of speed.

The `Embedder` trait is synchronous, because embedding with a local in-process model is CPU work. A model behind a local HTTP server is the other common setup, and needs an async version. With Ollama serving an embedding model, for example:

<!-- check: in rag.rs -->
```rust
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
```

(The request and response shapes are Ollama's; other servers differ in field names, so check yours. `error_for_status` turns an HTTP error status into an `Err` instead of a body you'd fail to parse.) The book doesn't run an embedding model while drafting, so it quotes no recall numbers for semantic search: section 5's **Try it** is where you measure that yourself.

### Combine them: reciprocal rank fusion

BM25 scores and cosine similarities are on different scales, so don't add them. Combine *ranks* instead. **Reciprocal rank fusion** gives each chunk a score of 1/(60 + rank) from each list and sums them:

<!-- check: in retrieval.rs -->
```rust
/// Reciprocal rank fusion over rankings of chunk indexes.
pub fn fuse(rankings: &[Vec<usize>], k: f64) -> Vec<usize> {
    let mut scores: HashMap<usize, f64> = HashMap::new();
    for ranking in rankings {
        for (rank, &chunk) in ranking.iter().enumerate() {
            *scores.entry(chunk).or_default() += 1.0 / (k + rank as f64 + 1.0);
        }
    }
    let mut fused: Vec<(usize, f64)> = scores.into_iter().collect();
    fused.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    fused.into_iter().map(|(chunk, _)| chunk).collect()
}
```

A chunk ranked highly by either method rises; one ranked highly by both rises furthest. Fusing a BM25 ranking `[3, 1, 7, 2]` with a vector ranking `[7, 5, 3, 9]` gives `[3, 7, 1, 5, 2, 9]`: chunks 3 and 7 appear in both lists and come first. The constant 60 is the conventional choice, and damps the difference between, say, first and fifth place. Rankings are lists of chunk indexes rather than chunks, so fusion needs nothing from `Chunk` but its position in the index.

### Rerank the top candidates

Take the top 30 fused candidates and ask the model which ones actually help answer the question:

<!-- check: in rag.rs -->
```rust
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
```

Candidates are truncated to 1,500 characters to keep the reranking call cheap (by `chars`, not bytes: slicing a `String` at a byte offset inside a multi-byte character panics). Indexes from the model are validated and deduplicated. If the model judges fewer than `keep` relevant, or the call fails, the remaining slots fall back to the fused order rather than returning nothing. (The first version of the last three lines built `rest` as a lazy iterator that borrowed `chosen`, then tried to consume `chosen` while `rest` still borrowed it. The borrow checker refused, correctly: collecting `rest` first is the fix.)

### Put it together

<!-- check: in rag.rs -->
```rust
pub fn as_search_result(c: &Chunk) -> ContentBlock {
    SearchResult {
        source: format!("{}:{}", c.path, c.start),
        title: format!("{}: {}", c.path, c.name),
        content: vec![ContentBlock::text(c.text.clone())],
        citations: CitationsConfig { enabled: true },
    }
    .into()
}
```

```rust
async fn ask_repo(
    client: &Client,
    question: &str,
    chunks: &[Chunk],
    bm25_rank: Vec<usize>,
    vector_rank: Vec<usize>,
) -> Result<Response, CallError> {
    let fused = fuse(&[bm25_rank, vector_rank], 60.0);
    let candidates: Vec<&Chunk> = fused.iter().take(30).map(|&i| &chunks[i]).collect();
    let best = rerank(client, question, &candidates, 6).await;
    let mut content: Vec<ContentBlock> = best.iter().map(|&i| as_search_result(candidates[i])).collect();
    content.push(ContentBlock::text(question));
    let request = Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 8_000,
        system: Some(
            "Answer questions about a codebase using only the search results provided. \
             If they don't contain the answer, say so and say what you'd search for next."
                .into(),
        ),
        messages: vec![Message { role: Role::User, content }],
        output_config: Some(OutputConfig { effort: Effort::Medium, ..Default::default() }),
        ..Request::default()
    };
    call(client, &request, &RetryPolicy::default()).await
}

fn print_cited(response: &Response) {
    for block in &response.content {
        if let Some(text) = block.as_text() {
            print!("{text}");
            for citation in block.citations() {
                if let Citation::SearchResultLocation { source, .. } = citation {
                    print!(" [{source}]");
                }
            }
        }
    }
    println!();
}
```

**Try it.** Index a repository you know, write ten questions you'd genuinely ask about it along with the function that answers each, and measure recall@5 and recall@20 for BM25 alone, vectors alone, and the fused ranking. What to look for: which questions each method misses. Does semantic search rescue the vocabulary-mismatch questions ("make text all capitals")? Does it lose any that BM25 got right, especially ones involving exact identifiers or error messages? Then check how often reranking moves the right chunk into the top 6.

## 6. What the Model Saw

For `ask_repo`, the model saw six search results, each with a title like `alloc/src/vec/mod.rs: Vec::swap_remove` and a source like `alloc/src/vec/mod.rs:2150`, followed by the question. It didn't see the other 16,592 chunks, or know they exist. Its answer can only be as good as those six.

That's the central fact of retrieval-augmented systems: **the model can't cite what it wasn't shown, and it can't tell you what's missing.** If the right chunk was ranked 293rd, the model sees six plausible-looking functions about slices and vectors, and may well construct a confident answer from them. This is why the system prompt asks it to say so when the results don't contain the answer. That instruction, like all instructions, works most of the time.

Look at the token cost, too. Six function-sized chunks are typically a few thousand tokens, more for standard library items, whose doc comments often outweigh their code. The reranking call read 30 truncated candidates, more tokens but at low effort. Compare that with sending the whole standard library, which would be millions of tokens and wouldn't fit in the context window.

## 7. What the Code Guarantees

**Guaranteed by the code:**

- **Chunks are whole items**, with exact boundaries from the parser, never a function cut in half, and with their doc comments attached.
- **Every chunk carries its location** (path, qualified name and line), so every result is traceable.
- **Search is deterministic.** BM25 and vector search return the same results for the same query and index, with ties broken by index, so retrieval can be tested and measured exactly, unlike generation.
- **Citations always point at a search result that was actually sent**, because the API generates them, and they survive a round trip through the conversation unchanged.
- **Reranking can't invent candidates**: indexes outside the candidate list are dropped, and the result is always a subset of real chunks.

**Not guaranteed: depends on the data, the query and the model.**

- **That the right chunk is retrieved.** On the standard library, BM25's recall@5 was 6 out of 12. Hybrid search and reranking should raise it; only measurement says by how much.
- **That everything is indexed.** Macro-generated items, and files `syn` can't parse, are invisible to the chunker.
- **That the model says "not found" when the answer isn't in the results.**
- **That a cited passage supports the claim it's attached to.** The citation is real; whether the sentence follows from it is the model's judgment.
- **That the index is current.** Code changes; an index built yesterday describes yesterday's code (section 10).

## 8. Observe

**Measure retrieval separately from answers.** Keep a labelled set of questions, each with the chunk (or chunks) that answer it, and compute recall@k for every retrieval change. It's cheap: no generation, just searches, a few milliseconds each. It's also deterministic, so a change in recall is real, not noise. Write it as a test (`cargo test` can assert that recall@5 doesn't fall below today's number), and it becomes the most valuable test in a retrieval system.

**Log what was retrieved for every question.** Record the top candidates, their scores from each method, and which ones the model cited. When an answer is wrong, the first question is always "was the right chunk in the results?" With the log, it takes seconds to answer.

**Watch for empty or low-scoring results.** Queries whose best BM25 score is low matched little, and "make text all capitals" scored exactly zero on its answer. Track their frequency; they're the questions your corpus (or your tokenization) doesn't cover.

## 9. Break It

### Lexical search, wrong words

Run the query "stop a function from running too long" against the standard library index. BM25's top results are `ScopeData::overflow`, a Windows directory-rename helper and a stack-overflow handler: they matched "too", "long" and "running" in their doc comments. Nothing about timeouts appears. What to look for, if you try it with semantic search too: does the embedding model find `Condvar::wait_timeout` or `Receiver::recv_timeout`? Lexical search isn't wrong here; it's matching exactly what it was built to match.

### Lose code to macros

`from_str_radix` is one of the most-used functions in the standard library, and it isn't in the index. Neither are the arithmetic methods on integers (`checked_add`, `saturating_sub`, `pow`…), most of which are generated per type by macros in `core/src/num`. A syntax-level chunker sees `macro_rules! int_impl { … }` and a list of invocations, not the functions they expand to. Search for "add two integers without overflowing" and look at what comes back.

This is particular to languages with macros (and to code generators in any language), and there are three ways around it, none free: chunk the *macro definition* as a whole (it contains the doc comments and the function bodies, written with `$int_ty` placeholders), run `cargo expand` and chunk the expanded code (exact, but huge, and line numbers no longer match the source), or index the generated documentation instead of the source. Exercise 1 tries the first.

### Chunk by line count

Rechunk the corpus into fixed 40-line windows and rerun the twelve labelled questions (count a hit if the right item's first line falls inside a retrieved window). What to look for: windows that start mid-function, contain the end of one function and the start of the next, and match queries on whichever half has more matching words. Recall should drop. The model, shown a window that starts on line 23 of a function, also loses the doc comment and signature that explain it.

### Drop the location from the index

Index `chunk.text` instead of `chunk.indexed_text()`, so the path and qualified name aren't searchable. What to look for: queries that relied on type or module names ("vec", "path", "condvar") losing rank, because a method body often never mentions its own type. Then check how short methods (a three-line accessor without docs) fare: without their names, there's almost nothing left to match.

### Let the index go stale

Build the index, then rename a function in the repository, and ask about it. What to look for: the result points at a line that no longer contains that function. The model is shown old code, and cites it confidently.

## 10. Improve It

**Keep the index fresh.** Re-chunk only files whose modification time or content hash changed since the last build, and replace their chunks. For `tern`, check freshness before each question and re-index changed files then; parsing a file with `syn` takes well under a millisecond on average (967 files in about half a second).

**Add more structure to chunks.** Prepend the `impl` block's header to each method (so `impl<T: Ord> BinaryHeap<T>` travels with its methods), include constants and statics as their own chunks, and keep `use` lines with the file header. Each one helps a different class of question.

**Collapse duplicates.** When several chunks share a name and differ only by platform or cfg (the standard library's `sys/` tree), keep the public one in the index, or fuse them into one result with several locations.

**Expand queries.** Ask the model to rewrite the user's question into two or three search queries using the words code would use ("make text all capitals" becomes "to_uppercase", "uppercase string", "capitalize"). Search with all of them and fuse the results. This is a cheap, low-effort call that attacks vocabulary mismatch directly.

**Use the structure of code.** Retrieval doesn't have to be only text search. "Where is `swap_remove` called?" is answered exactly by searching for the identifier, not by ranking. Chapter 10 gives the agent a search tool for exactly this: let the model search the way a developer would, and keep ranked retrieval for questions phrased in natural language.

**Evaluate end to end, too.** Recall measures retrieval. Whether the final answer is right also depends on the model's reading of what it's shown. Chapter 8 builds the harness that measures both.

## 11. Exercises

1. Extend the chunker to emit a chunk for each `macro_rules!` definition (`syn::Item::Macro` with an ident) and for each `const` and `static`. Does `from_str_radix` become findable? What does the model see when that chunk is retrieved, and is it enough to answer the question?
2. Write the twelve-question recall evaluation as a function taking any `Fn(&str) -> Vec<usize>`, and make it a test that fails if recall@5 drops. Use it to compare BM25 with `k1` and `b` set to different values. How sensitive is recall to them?
3. Implement query expansion: one low-effort structured-output call producing three search queries, each searched with BM25, fused with `fuse`. Measure recall@5 before and after on your own labelled set, and on the twelve questions here.
4. Count tokens for the six search results that `ask_repo` sends for a typical question, and estimate the cost of answering 1,000 questions a day at Opus 5.5 prices, including the reranking call.
5. Make `tern` re-index only files that changed since the last run, using a JSON file of content hashes. How long does a no-change check take on a large repository? Then persist the BM25 index itself with serde: is loading it faster than rebuilding it?
6. Streaming and citations: with citations enabled, a streamed response sends `citations_delta` events. Add the variant to `Delta` and handle it in the `Accumulator`. Why was refusing unknown deltas (chapter 2) the right default here?
7. Find a question about your codebase where all three retrieval methods fail. What would a person do to find the answer, and can you turn that into a tool (chapter 10)?

## 12. Checkpoint

You should now be able to answer these:

- What are the stages of a retrieval pipeline, and where can each lose the answer?
- Why chunk code by item, why prepend the location to each chunk, and what does a syntax-level chunker miss in Rust?
- What does each part of the BM25 formula do, and when does lexical search fail?
- How do embeddings find matches that BM25 misses, and what are they weaker at? Why store the vectors in one flat buffer?
- Why combine rankings by rank instead of by score?
- What happened to cited answers before `Block::Text` gained a `citations` field, and why are the citations kept as raw JSON?
- What is recall@k, and why measure it separately from answer quality?

Next, [chapter 8](08-evals-measuring-a-non-deterministic-system.md) builds the harness this chapter kept pointing at: how to measure a system whose outputs vary, how many examples you need, and how to tell a real improvement from noise.
