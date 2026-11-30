Author-side reference crate: the library the book builds, plus the tests and examples that
produced the numbers quoted in the chapters (`cargo test -- --nocapture`, and
`cargo run --release --example storm` / `--example stdlib -- "$(rustc --print sysroot)/lib/rustlib/src/rust/library" ...`).
Not part of the book. `tools/prelude/NN/` holds snapshots of `src/` at the end of each chapter.
