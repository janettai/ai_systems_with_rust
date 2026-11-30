use std::path::Path;
fn main() {
    let base = std::env::temp_dir().join("tern-oldwrite");
    let repo = base.join("a").join("repo");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&repo).unwrap();
    let root = repo.canonicalize().unwrap();
    let relative = Path::new("../../tern-escape/x.rs");
    // the first version: create the parent, then check it
    let parent = root.join(relative.parent().unwrap_or(Path::new("")));
    std::fs::create_dir_all(&parent).unwrap();
    let checked = parent.canonicalize().unwrap();
    let inside = checked.starts_with(&root);
    println!("refused: {}; escape dir exists afterwards: {} ({})", !inside, base.join("tern-escape").exists(), checked.display());
}
