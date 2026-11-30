#!/usr/bin/env python3
"""Render book diagrams from compact Excalidraw-style JSON.

Source:   diagrams/<name>.json       ({"title": alt text, "elements": [...]} in Excalidraw MCP format:
                                      rectangle/ellipse/diamond/arrow/line/text,
                                      optional "label" on shapes and arrows)
Outputs:  src/diagrams/<name>.svg    (embedded in the book)
          diagrams/<name>.excalidraw (open/edit at excalidraw.com, then port
                                      changes back to the source JSON)

Usage:    python3 tools/diagrams.py            # render all
          python3 tools/diagrams.py ch01-layers
"""

import json
import math
import random
import sys
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "diagrams"
SVG_OUT = ROOT / "src" / "diagrams"
EDIT_OUT = ROOT / "diagrams"

FONT = "'Chalkboard SE','Comic Neue','Segoe Print','Bradley Hand',sans-serif"
MONO = "'SF Mono',Menlo,Consolas,monospace"
INK = "#1e1e1e"
PAD = 24


def text_size(text, size, mono=False):
    lines = text.split("\n")
    k = 0.62 if mono else 0.56
    return max(len(l) for l in lines) * size * k, len(lines) * size * 1.25


# ---------- hand-drawn strokes ----------

def jitter(rng, amount):
    return rng.uniform(-amount, amount)


def rough_line(rng, x1, y1, x2, y2, rough):
    """A slightly bowed line, like Excalidraw's roughness=1."""
    length = math.hypot(x2 - x1, y2 - y1)
    j = min(rough * 1.2, length / 40 + 0.4)
    mx, my = (x1 + x2) / 2 + jitter(rng, j), (y1 + y2) / 2 + jitter(rng, j)
    return (f"M{x1 + jitter(rng, j / 2):.1f},{y1 + jitter(rng, j / 2):.1f} "
            f"Q{mx:.1f},{my:.1f} {x2 + jitter(rng, j / 2):.1f},{y2 + jitter(rng, j / 2):.1f}")


def rough_poly(rng, pts, rough, closed=True):
    segs = list(zip(pts, pts[1:] + ([pts[0]] if closed else [])))
    return " ".join(rough_line(rng, *a, *b, rough) for a, b in segs)


def rounded_rect_path(x, y, w, h, r):
    r = min(r, w / 2, h / 2)
    return (f"M{x + r},{y} H{x + w - r} Q{x + w},{y} {x + w},{y + r} V{y + h - r} "
            f"Q{x + w},{y + h} {x + w - r},{y + h} H{x + r} Q{x},{y + h} {x},{y + h - r} "
            f"V{y + r} Q{x},{y} {x + r},{y} Z")


# ---------- SVG rendering ----------

def stroke_attrs(el):
    color = el.get("strokeColor", INK)
    if color == "transparent":
        return 'stroke="none"'
    width = el.get("strokeWidth", 2)
    dash = {"dashed": ' stroke-dasharray="8 6"', "dotted": ' stroke-dasharray="2 5"'}.get(
        el.get("strokeStyle", "solid"), "")
    return f'stroke="{color}" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round" fill="none"{dash}'


def svg_text(cx, cy, text, size, color, mono=False, anchor="middle"):
    lines = text.split("\n")
    lh = size * 1.25
    y0 = cy - lh * (len(lines) - 1) / 2
    family = MONO if mono else FONT
    tspans = "".join(
        f'<tspan x="{cx:.1f}" y="{y0 + i * lh:.1f}">{escape(l)}</tspan>' for i, l in enumerate(lines))
    return (f'<text font-family="{family}" font-size="{size}" fill="{color}" '
            f'text-anchor="{anchor}" dominant-baseline="central" xml:space="preserve">{tspans}</text>')


def render_shape(el, rng):
    x, y, w, h = el["x"], el["y"], el["width"], el["height"]
    t = el["type"]
    bg = el.get("backgroundColor", "transparent")
    rough = el.get("roughness", 1)
    op = el.get("opacity", 100) / 100
    parts = []
    if t == "rectangle":
        r = 12 if el.get("roundness") else 0
        fill_d = rounded_rect_path(x, y, w, h, r)
        if r:
            # approximate rounded outline with a rough rect on a slightly inset box
            pts = [(x + r * 0.3, y), (x + w - r * 0.3, y), (x + w, y + r * 0.3), (x + w, y + h - r * 0.3),
                   (x + w - r * 0.3, y + h), (x + r * 0.3, y + h), (x, y + h - r * 0.3), (x, y + r * 0.3)]
        else:
            pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    elif t == "diamond":
        pts = [(x + w / 2, y), (x + w, y + h / 2), (x + w / 2, y + h), (x, y + h / 2)]
        fill_d = "M" + " L".join(f"{a:.1f},{b:.1f}" for a, b in pts) + " Z"
    else:  # ellipse
        fill_d = None
        pts = None
    if bg != "transparent":
        if fill_d:
            parts.append(f'<path d="{fill_d}" fill="{bg}" stroke="none"/>')
        else:
            parts.append(f'<ellipse cx="{x + w / 2}" cy="{y + h / 2}" rx="{w / 2}" ry="{h / 2}" fill="{bg}"/>')
    sa = stroke_attrs(el)
    if pts and rough > 0:
        for _ in range(2 if el.get("strokeStyle", "solid") == "solid" else 1):
            parts.append(f'<path d="{rough_poly(rng, pts, rough)}" {sa}/>')
    elif pts:
        parts.append(f'<path d="{fill_d}" {sa}/>')
    else:
        for i in range(2 if rough > 0 else 1):
            rx, ry = w / 2 + jitter(rng, rough * i), h / 2 + jitter(rng, rough * i)
            parts.append(f'<ellipse cx="{x + w / 2:.1f}" cy="{y + h / 2:.1f}" rx="{rx:.1f}" ry="{ry:.1f}" {sa}/>')
    if "label" in el:
        lab = el["label"]
        parts.append(svg_text(x + w / 2, y + h / 2, lab["text"], lab.get("fontSize", 20),
                              lab.get("strokeColor", INK), lab.get("mono", False)))
    return f'<g opacity="{op}">' + "".join(parts) + "</g>"


def arrowhead(x1, y1, x2, y2, color, width, kind):
    if not kind:
        return ""
    ang = math.atan2(y2 - y1, x2 - x1)
    size = 12 + width * 1.5
    a1, a2 = ang + math.radians(150), ang - math.radians(150)
    p1 = (x2 + size * math.cos(a1), y2 + size * math.sin(a1))
    p2 = (x2 + size * math.cos(a2), y2 + size * math.sin(a2))
    if kind == "triangle":
        return (f'<path d="M{x2:.1f},{y2:.1f} L{p1[0]:.1f},{p1[1]:.1f} L{p2[0]:.1f},{p2[1]:.1f} Z" '
                f'fill="{color}" stroke="{color}" stroke-width="{width}"/>')
    if kind == "dot":
        return f'<circle cx="{x2:.1f}" cy="{y2:.1f}" r="{3 + width}" fill="{color}"/>'
    if kind == "bar":
        b1 = (x2 + 8 * math.cos(ang + math.pi / 2), y2 + 8 * math.sin(ang + math.pi / 2))
        b2 = (x2 + 8 * math.cos(ang - math.pi / 2), y2 + 8 * math.sin(ang - math.pi / 2))
        return (f'<path d="M{b1[0]:.1f},{b1[1]:.1f} L{b2[0]:.1f},{b2[1]:.1f}" stroke="{color}" '
                f'stroke-width="{width}" stroke-linecap="round"/>')
    return (f'<path d="M{p1[0]:.1f},{p1[1]:.1f} L{x2:.1f},{y2:.1f} L{p2[0]:.1f},{p2[1]:.1f}" fill="none" '
            f'stroke="{color}" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round"/>')


def render_arrow(el, rng):
    pts = [(el["x"] + dx, el["y"] + dy) for dx, dy in el["points"]]
    color = el.get("strokeColor", INK)
    width = el.get("strokeWidth", 2)
    rough = el.get("roughness", 1)
    op = el.get("opacity", 100) / 100
    if rough > 0:
        d = rough_poly(rng, pts, rough * 0.6, closed=False)
    else:
        d = "M" + " L".join(f"{a:.1f},{b:.1f}" for a, b in pts)
    parts = [f'<path d="{d}" {stroke_attrs(el)}/>']
    end_kind = el.get("endArrowhead", "arrow" if el["type"] == "arrow" else None)
    parts.append(arrowhead(*pts[-2], *pts[-1], color, width, end_kind))
    parts.append(arrowhead(*pts[1], *pts[0], color, width, el.get("startArrowhead")))
    if "label" in el:
        lab = el["label"]
        size = lab.get("fontSize", 16)
        # midpoint along the polyline
        segs = [(a, b, math.dist(a, b)) for a, b in zip(pts, pts[1:])]
        half = sum(s[2] for s in segs) / 2
        for a, b, l in segs:
            if half <= l or (a, b, l) == segs[-1]:
                f = half / l if l else 0
                mx, my = a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f
                break
            half -= l
        tw, th = text_size(lab["text"], size, lab.get("mono", False))
        parts.append(f'<rect x="{mx - tw / 2 - 4:.1f}" y="{my - th / 2 - 2:.1f}" width="{tw + 8:.1f}" '
                     f'height="{th + 4:.1f}" rx="4" fill="#ffffff"/>')
        parts.append(svg_text(mx, my, lab["text"], size, lab.get("strokeColor", color), lab.get("mono", False)))
    return f'<g opacity="{op}">' + "".join(parts) + "</g>"


def render_text(el):
    size = el.get("fontSize", 20)
    mono = el.get("mono", False)
    tw, th = text_size(el["text"], size, mono)
    # Excalidraw: x,y is the top-left of the text box
    lines = el["text"].split("\n")
    lh = size * 1.25
    family = MONO if mono else FONT
    tspans = "".join(
        f'<tspan x="{el["x"]:.1f}" y="{el["y"] + lh * (i + 0.5):.1f}">{escape(l)}</tspan>'
        for i, l in enumerate(lines))
    return (f'<text font-family="{family}" font-size="{size}" fill="{el.get("strokeColor", INK)}" '
            f'dominant-baseline="central" xml:space="preserve" opacity="{el.get("opacity", 100) / 100}">{tspans}</text>')


def bounds(elements):
    xs, ys = [], []
    for el in elements:
        t = el["type"]
        if t in ("arrow", "line"):
            for dx, dy in el["points"]:
                xs.append(el["x"] + dx)
                ys.append(el["y"] + dy)
        elif t == "text":
            tw, th = text_size(el["text"], el.get("fontSize", 20), el.get("mono", False))
            xs += [el["x"], el["x"] + tw]
            ys += [el["y"], el["y"] + th]
        else:
            xs += [el["x"], el["x"] + el["width"]]
            ys += [el["y"], el["y"] + el["height"]]
    return min(xs) - PAD, min(ys) - PAD, max(xs) + PAD, max(ys) + PAD


def to_svg(elements, title):
    drawn = [e for e in elements if e["type"] not in ("cameraUpdate", "delete", "restoreCheckpoint")]
    x0, y0, x1, y1 = bounds(drawn)
    w, h = x1 - x0, y1 - y0
    body = []
    for el in drawn:
        rng = random.Random(el["id"])
        t = el["type"]
        if t in ("rectangle", "ellipse", "diamond"):
            body.append(render_shape(el, rng))
        elif t in ("arrow", "line"):
            body.append(render_arrow(el, rng))
        elif t == "text":
            body.append(render_text(el))
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x0:.0f} {y0:.0f} {w:.0f} {h:.0f}" '
            f'width="{w:.0f}" height="{h:.0f}" role="img" aria-label="{escape(title)}">'
            f'<title>{escape(title)}</title>'
            f'<rect x="{x0:.0f}" y="{y0:.0f}" width="{w:.0f}" height="{h:.0f}" rx="10" fill="#ffffff"/>'
            + "\n".join(body) + "</svg>\n")


# ---------- .excalidraw export ----------

def to_excalidraw(elements):
    out = []
    seed = 1

    def base(el, **kw):
        nonlocal seed
        seed += 1
        d = {
            "id": el["id"], "type": el["type"], "x": el["x"], "y": el["y"],
            "width": el.get("width", 0), "height": el.get("height", 0), "angle": 0,
            "strokeColor": el.get("strokeColor", INK), "backgroundColor": el.get("backgroundColor", "transparent"),
            "fillStyle": el.get("fillStyle", "solid"), "strokeWidth": el.get("strokeWidth", 2),
            "strokeStyle": el.get("strokeStyle", "solid"), "roughness": el.get("roughness", 1),
            "opacity": el.get("opacity", 100), "groupIds": [], "frameId": None,
            "roundness": el.get("roundness"), "seed": seed, "version": 1, "versionNonce": seed * 7919,
            "isDeleted": False, "boundElements": [], "updated": 1, "link": None, "locked": False,
        }
        d.update(kw)
        return d

    def text_el(tid, x, y, text, size, color, container=None, mono=False):
        tw, th = text_size(text, size, mono)
        return base({"id": tid, "type": "text", "x": x, "y": y, "strokeColor": color},
                    width=tw, height=th, text=text, originalText=text, fontSize=size,
                    fontFamily=3 if mono else 1, textAlign="center" if container else "left",
                    verticalAlign="middle" if container else "top", containerId=container,
                    lineHeight=1.25, autoResize=True)

    for el in elements:
        t = el["type"]
        if t in ("cameraUpdate", "delete", "restoreCheckpoint"):
            continue
        if t == "text":
            out.append(text_el(el["id"], el["x"], el["y"], el["text"], el.get("fontSize", 20),
                               el.get("strokeColor", INK), mono=el.get("mono", False)))
            continue
        if t in ("arrow", "line"):
            xs = [p[0] for p in el["points"]]
            ys = [p[1] for p in el["points"]]
            d = base(el, width=max(xs) - min(xs), height=max(ys) - min(ys), points=el["points"],
                     lastCommittedPoint=None, startBinding=None, endBinding=None,
                     startArrowhead=el.get("startArrowhead"),
                     endArrowhead=el.get("endArrowhead", "arrow" if t == "arrow" else None))
        else:
            d = base(el)
        out.append(d)
        if "label" in el:
            lab = el["label"]
            tid = el["id"] + "-label"
            size = lab.get("fontSize", 20 if t != "arrow" else 16)
            tw, th = text_size(lab["text"], size, lab.get("mono", False))
            if t in ("arrow", "line"):
                cx = el["x"] + sum(p[0] for p in el["points"]) / len(el["points"])
                cy = el["y"] + sum(p[1] for p in el["points"]) / len(el["points"])
            else:
                cx, cy = el["x"] + el["width"] / 2, el["y"] + el["height"] / 2
            d["boundElements"].append({"type": "text", "id": tid})
            out.append(text_el(tid, cx - tw / 2, cy - th / 2, lab["text"], size,
                               lab.get("strokeColor", INK), container=el["id"], mono=lab.get("mono", False)))
    return {"type": "excalidraw", "version": 2, "source": "systems_with_rust/tools/diagrams.py",
            "elements": out, "appState": {"viewBackgroundColor": "#ffffff", "gridSize": None}, "files": {}}


def main(names):
    sources = sorted(SRC.glob("*.json"))
    if names:
        sources = [SRC / f"{n}.json" for n in names]
    for src in sources:
        spec = json.loads(src.read_text())
        title, elements = spec["title"], spec["elements"]
        (SVG_OUT / f"{src.stem}.svg").write_text(to_svg(elements, title))
        (EDIT_OUT / f"{src.stem}.excalidraw").write_text(json.dumps(to_excalidraw(elements), indent=1))
        print(f"rendered {src.stem}")


if __name__ == "__main__":
    main(sys.argv[1:])
