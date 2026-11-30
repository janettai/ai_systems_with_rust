"""Compile-check a chapter's Rust samples offline (no API calls).

    python3 tools/check_samples.py src/tutorials/01-*.md [more files]

Each ```rust block is written to a scratch crate (dependencies in tools/check-Cargo.toml)
and checked with `cargo check`. mdBook's hidden lines (`# use ...;`) are included, so a
sample can carry the imports and context it needs without showing them. A block without
`fn main` gets an empty one. Directives, as the block's first line or as an invisible HTML
comment on the line before the fence (<!-- check: with 2 -->):

    // check: skip        don't check (pseudo-code, shell output, deliberate errors)
    // check: with 2 4    prepend blocks 2 and 4 (1-based) of the same file first
    // check: fail E0382  the block must FAIL to compile, with this error code
    // check: mod claude=2  replace the line `mod claude;` with block 2 as an inline module
                          (combine with `with`: `// check: with 3 mod claude=2`)

    // check: in claude.rs   don't compile the block; assert it appears verbatim (ignoring
                          whitespace) in that prelude module, which is compiled as a whole
    // check: standalone  don't prepend the chapter's prelude

Prelude: if tools/prelude/NN/ exists for chapter NN (the library as it stands at the end of
that chapter: claude.rs, stream.rs, ...), each module is inlined as `mod name { ... }` with
`use name::*;` before every block, so samples can use the chapter's types. Local items
shadow the glob imports. The prelude is also compiled on its own once per chapter.

Blocks fenced as ```rust,ignore or ```text are never checked. The scratch crate lives in
$CHECK_DIR (default: ~/.cache/ai_systems_with_rust/check) so builds are incremental.
"""

import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK_DIR = Path(os.environ.get("CHECK_DIR", Path.home() / ".cache/ai_systems_with_rust/check"))
FENCE = re.compile(r"(?:<!--\s*check:([^>]*)-->\s*\n)?```rust([^\n]*)\n(.*?)```", re.S)


def blocks(text: str) -> list[tuple[str, str, str]]:
    """(directive, info, code) for every ```rust block, in order."""
    out = []
    for m in FENCE.finditer(text):
        directive, info, code = (m.group(1) or "").strip(), m.group(2), m.group(3)
        first = code.split("\n", 1)[0].strip()
        if first.startswith("// check:"):
            directive = first[len("// check:"):].strip()
            code = code.split("\n", 1)[1] if "\n" in code else ""
        out.append((directive, info, code))
    return out


def unhide(code: str) -> str:
    """mdBook hidden lines: '# x' -> 'x', '#' alone -> ''. '#[attr]' and '#!' are kept."""
    lines = []
    for line in code.split("\n"):
        s = line.lstrip()
        indent = line[: len(line) - len(s)]
        if s == "#":
            lines.append("")
        elif s.startswith("# "):
            lines.append(indent + s[2:])
        else:
            lines.append(line)
    return "\n".join(lines)


def assemble(parts: list[str], prelude: str = "") -> str:
    seen_uses: set[str] = set()
    out = ["#![allow(unused, dead_code, unused_imports, unused_variables, unused_mut)]", prelude]
    for part in parts:
        for line in part.split("\n"):
            if line.startswith("use ") and line.strip() in seen_uses:
                continue
            if line.startswith("use "):
                seen_uses.add(line.strip())
            out.append(line)
    src = "\n".join(out)
    if not re.search(r"\bfn main\s*\(", src):
        src += "\nfn main() {}\n"
    return src


def setup() -> None:
    (CHECK_DIR / "src").mkdir(parents=True, exist_ok=True)
    manifest = (ROOT / "tools" / "check-Cargo.toml").read_text()
    target = CHECK_DIR / "Cargo.toml"
    if not target.exists() or target.read_text() != manifest:
        target.write_text(manifest)
    extra = ROOT / "tools" / "check-files"  # files samples include_str! (prompts, ...)
    if extra.is_dir():
        shutil.copytree(extra, CHECK_DIR, dirs_exist_ok=True)


def check(src: str) -> tuple[bool, str]:
    (CHECK_DIR / "src" / "main.rs").write_text(src)
    r = subprocess.run(
        ["cargo", "check", "--quiet", "--message-format", "short"],
        cwd=CHECK_DIR, capture_output=True, text=True,
    )
    errors = "\n".join(l for l in r.stderr.splitlines() if "error" in l and "warning" not in l)
    return r.returncode == 0, errors or r.stderr[-2000:]


def prelude_for(path: str) -> dict[str, str]:
    m = re.match(r"(\d\d|[a-d]\d*)-", Path(path).name)
    d = ROOT / "tools" / "prelude" / (m.group(1) if m else "none")
    return {f.stem: f.read_text() for f in sorted(d.glob("*.rs"))} if d.is_dir() else {}


def prelude_src(mods: dict[str, str]) -> str:
    out = []
    for name, src in mods.items():
        out.append(f"mod {name} {{\n{src}\n}}\nuse {name}::*;")
    return "\n".join(out)


def norm(s: str) -> str:
    return re.sub(r"\s+", " ", s).strip()


def main(paths: list[str]) -> int:
    if not shutil.which("cargo"):
        print("cargo not found", file=sys.stderr)
        return 2
    setup()
    failures = checked = skipped = 0
    for p in paths:
        bs = blocks(Path(p).read_text())
        pre = prelude_for(p)
        if pre:
            ok, errors = check(assemble([], prelude_src(pre)))
            checked += 1
            if not ok:
                failures += 1
                print(f"{p} prelude:\n{errors}\n")
        for i, (directive, info, code) in enumerate(bs, 1):
            words = directive.split()
            if "ignore" in info or (words and words[0] == "skip"):
                skipped += 1
                continue
            if words and words[0] == "in":
                checked += 1
                target = pre.get(Path(words[1]).stem, "")
                if norm(unhide(code)) not in norm(target):
                    failures += 1
                    print(f"{p} block {i}: not found verbatim in prelude {words[1]}")
                continue
            parts, mods, mode = [], {}, None
            use_pre = pre and "standalone" not in words and not (words and words[0] in ("with", "mod"))
            for w in words:
                if w in ("with", "mod", "fail", "standalone"):
                    mode = w
                elif mode == "with" and w.isdigit():
                    parts.append(unhide(bs[int(w) - 1][2]))
                elif mode == "mod" and "=" in w:
                    name, n = w.split("=", 1)
                    mods[name] = unhide(bs[int(n) - 1][2])
            body = unhide(code)
            for name, src in mods.items():
                body = re.sub(rf"^mod {name};$", lambda _m: f"mod {name} {{\n{src}\n}}", body, flags=re.M)
            parts.append(body)
            ok, errors = check(assemble(parts, prelude_src(pre) if use_pre else ""))
            checked += 1
            if words and words[0] == "fail":
                want = words[1] if len(words) > 1 else ""
                if ok or want not in errors:
                    failures += 1
                    print(f"{p} block {i}: expected a compile error {want}, got {'success' if ok else errors}")
                continue
            if not ok:
                failures += 1
                print(f"{p} block {i}:\n{errors}\n")
    print(f"checked {checked}, skipped {skipped}, failed {failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
