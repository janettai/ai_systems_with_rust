#[path = "../src/retrieval.rs"]
mod retrieval;
use retrieval::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if p.is_dir() {
            if name != "tests" && name != "benches" { files(&p, out); }
        } else if name.ends_with(".rs") && name != "tests.rs" {
            out.push(p);
        }
    }
}

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).unwrap());
    let mut paths = Vec::new();
    for c in ["core", "alloc", "std"] { files(&root.join(c).join("src"), &mut paths); }
    paths.sort();
    let t = Instant::now();
    let chunks: Vec<Chunk> = paths.iter().flat_map(|p| chunk_file(p, &root)).collect();
    let t_chunk = t.elapsed();
    let unparsed = paths.iter().filter(|p| syn::parse_file(&std::fs::read_to_string(p).unwrap()).is_err()).count();
    let docs: Vec<String> = chunks.iter().map(Chunk::indexed_text).collect();
    let t = Instant::now();
    let index = Bm25::new(&docs);
    let t_index = t.elapsed();
    println!("{} files ({} unparsable), {} chunks; chunking {:.2}s, indexing {:.2}s", paths.len(), unparsed, chunks.len(), t_chunk.as_secs_f64(), t_index.as_secs_f64());
    let mode = std::env::args().nth(2).unwrap_or_default();
    if mode == "q" {
        for q in std::env::args().skip(3) {
            let t = Instant::now(); let r = index.search(&q); let el = t.elapsed();
            println!("query: {q:?}  ({:.1} ms, {} matches)", el.as_secs_f64()*1e3, r.len());
            for (rank, (s, i)) in r.iter().take(5).enumerate() { let c=&chunks[*i]; println!("  {} {:6.2}  {}:{}  {}", rank+1, s, c.path, c.start, c.name); }
        }
    }
    if mode == "find" {
        let pat = std::env::args().nth(3).unwrap();
        for c in chunks.iter().filter(|c| c.name.ends_with(&pat)).take(15) { println!("{}:{} {}", c.path, c.start, c.name); }
    }
    if mode == "rank" {
        // args: question|||chunkname|||pathsubstring
        for spec in std::env::args().skip(3) {
            let parts: Vec<&str> = spec.split("|||").collect();
            let (q, name, path) = (parts[0], parts[1], parts[2]);
            let r = index.search(q);
            let pos = r.iter().position(|(_, i)| chunks[*i].name == name && chunks[*i].path.contains(path));
            let exists = chunks.iter().any(|c| c.name == name && c.path.contains(path));
            println!("{:>5}  {q}  ->  {name} ({path}) {}", pos.map(|p| (p+1).to_string()).unwrap_or("-".into()), if exists {""} else {"[NOT CHUNKED]"});
        }
    }
}
