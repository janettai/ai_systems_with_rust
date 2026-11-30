//! Retrieval from first principles: chunk by item, BM25, vectors, fusion.
use std::collections::HashMap;
use std::path::Path;
use syn::spanned::Spanned;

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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokenizer() {
        for s in ["parse_http_header", "HTTPServer", "to_uppercase", "Vec::swap_remove", "u8x16", "IOError"] {
            println!("{s} -> {:?}", tokenize(s));
        }
    }
    #[test]
    fn fusion() {
        let bm25 = vec![3, 1, 7, 2];
        let vectors = vec![7, 5, 3, 9];
        println!("{:?}", fuse(&[bm25, vectors], 60.0));
    }
    #[test]
    fn vector_timing() {
        use rand::{RngExt, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        let vecs: Vec<Vec<f32>> = (0..16_598).map(|_| (0..384).map(|_| rng.random_range(-1.0..1.0)).collect()).collect();
        let t = std::time::Instant::now();
        let index = VectorIndex::build(vecs.clone());
        let tb = t.elapsed();
        let q = vecs[1234].clone();
        let t = std::time::Instant::now();
        let mut r = Vec::new();
        for _ in 0..100 { r = index.search(q.clone(), 50); }
        println!("build {:.1} ms; search {:.2} ms each; top = {:?}", tb.as_secs_f64()*1e3, t.elapsed().as_secs_f64()*1e3/100.0, &r[..2]);
    }
}
