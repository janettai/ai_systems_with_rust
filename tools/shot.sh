#!/bin/sh
# Render diagrams and screenshot them with headless Chrome: tools/shot.sh OUTDIR name...
out=$1; shift
python3 tools/diagrams.py "$@" >/dev/null
for n in "$@"; do
  set -- $(python3 -c "import re;s=open('src/diagrams/$n.svg').read();m=re.search(r'width=\"(\d+)\" height=\"(\d+)\"',s);print(m[1],m[2])")
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new --disable-gpu --hide-scrollbars \
    --screenshot="$out/$n.png" --window-size="$1,$2" "file://$PWD/src/diagrams/$n.svg" 2>/dev/null
done
