use std::collections::HashMap;
fn main() {
    let names = ["read_file", "list_files", "search_code", "edit_file", "write_file", "run_command"];
    let registry: HashMap<&str, usize> = names.iter().map(|n| (*n, 0)).collect();
    println!("{:?}", registry.keys().collect::<Vec<_>>());
}
