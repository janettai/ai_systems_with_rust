# Designing AI Systems from First Principles in Rust

The book's landing page is [`src/README.md`](src/README.md); the plan is in [`PLAN.md`](PLAN.md).

```text
src/          book source (SUMMARY.md, tutorials/, appendices/, diagrams/*.svg)
diagrams/     diagram sources (*.json) and editable *.excalidraw exports
tools/        diagrams.py renders diagrams; check_samples.py compile-checks the Rust samples;
              prelude/NN/ holds each chapter's library snapshot; reference/ the full crate with its
              tests; templates/ + excerpt.py generate chapters 7-22 and appendices B-C from the crate
```

```console
$ mdbook serve --open                                  # read the book
$ python3 tools/diagrams.py                            # re-render diagrams after editing diagrams/*.json
$ python3 tools/check_samples.py src/tutorials/*.md src/appendices/*.md   # cargo check every ```rust sample
$ (cd tools/reference && cargo test)                   # the reference crate's offline tests
```
