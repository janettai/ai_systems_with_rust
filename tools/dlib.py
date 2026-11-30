"""Small helpers for writing diagram JSON sources from Python (used ad hoc)."""
import json

GRAY = "#757575"; RED = "#b91c1c"; DARK = "#343a40"; GREEN = "#15803d"; BLUE = "#1e40af"


def R(id, x, y, w, h, text=None, fs=16, bg=None, mono=False, dashed=False, stroke=None, color=None,
      round=False, rough=None, sw=None, op=None):
    e = {"type": "rectangle", "id": id, "x": x, "y": y, "width": w, "height": h}
    if bg: e["backgroundColor"] = bg
    if dashed: e["strokeStyle"] = "dashed"
    if stroke: e["strokeColor"] = stroke
    if sw: e["strokeWidth"] = sw
    if op: e["opacity"] = op
    if round: e["roundness"] = {"type": 3}
    if rough is not None: e["roughness"] = rough
    if text is not None:
        e["label"] = {"text": text, "fontSize": fs}
        if mono: e["label"]["mono"] = True
        if color: e["label"]["strokeColor"] = color
    return e


def T(id, x, y, text, fs=16, mono=False, color=None):
    e = {"type": "text", "id": id, "x": x, "y": y, "text": text, "fontSize": fs}
    if mono: e["mono"] = True
    if color: e["strokeColor"] = color
    return e


def A(id, x, y, pts, color=None, dashed=False, width=None, label=None, fs=15, mono=False, lcolor=None,
      head="arrow", start=None):
    e = {"type": "arrow", "id": id, "x": x, "y": y, "width": 0, "height": 0, "points": pts, "endArrowhead": head}
    if start: e["startArrowhead"] = start
    if color: e["strokeColor"] = color
    if dashed: e["strokeStyle"] = "dashed"
    if width: e["strokeWidth"] = width
    if label:
        e["label"] = {"text": label, "fontSize": fs}
        if mono: e["label"]["mono"] = True
        if lcolor: e["label"]["strokeColor"] = lcolor
    return e


def L(id, x, y, pts, color="#adb5bd", width=1, dashed=True):
    e = {"type": "line", "id": id, "x": x, "y": y, "width": 0, "height": 0, "points": pts,
         "strokeColor": color, "strokeWidth": width, "roughness": 0}
    if dashed: e["strokeStyle"] = "dashed"
    return e


def Z(id, x, y, w, h, bg, stroke):
    return {"type": "rectangle", "id": id, "x": x, "y": y, "width": w, "height": h, "backgroundColor": bg,
            "strokeColor": stroke, "strokeWidth": 1, "roughness": 0, "opacity": 40, "roundness": {"type": 3}}


def save(name, title, elements):
    with open(f"diagrams/{name}.json", "w") as f:
        json.dump({"title": title, "elements": elements}, f, indent=1)
