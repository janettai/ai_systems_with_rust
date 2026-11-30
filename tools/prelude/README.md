The library as it stands at the end of each chapter (`NN/claude.rs`, `NN/stream.rs`, ...).
`tools/check_samples.py` compiles each prelude, prepends it to that chapter's samples, and checks
that library samples marked `<!-- check: in FILE -->` appear in it verbatim. Tests live in the
author's scratch crate, not here.
