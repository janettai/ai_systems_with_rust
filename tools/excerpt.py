"""Fill {{file.rs|start line|end line}} placeholders with verbatim prelude excerpts.
start/end are exact line prefixes (stripped) in the prelude file; end is inclusive.
Usage: python3 excerpt.py CHAPTER_NN template.md out.md"""
import re, sys
from pathlib import Path
nn, tpl, out = sys.argv[1:4]
pre = Path(__file__).resolve().parent / 'prelude' / nn
def grab(m):
    f, start, end = m.group(1), m.group(2), m.group(3)
    lines = (pre / f).read_text().split('\n')
    if start.isdigit():
        return '\n'.join(lines[int(start) - 1:int(end)])
    i = next(k for k, l in enumerate(lines) if l.strip().startswith(start))
    j = next(k for k in range(i, len(lines)) if lines[k].strip().startswith(end))
    return '\n'.join(lines[i:j + 1])
text = re.sub(r'\{\{([\w.]+)\|([^|]+)\|([^}]+)\}\}', grab, Path(tpl).read_text())
Path(out).write_text(text)
