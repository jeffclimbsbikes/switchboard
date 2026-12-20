"""Fallback when the drawio CLI is missing: draw the same cells as SVG (HTML labels in foreignObject), PNG via headless chromium."""
import html
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


def _style(s):
    return dict(p.split("=", 1) for p in s.split(";") if "=" in p)


def _anchor(g, st, kind, other):
    x, y, w, h = g
    ax, ay = st.get(kind + "X"), st.get(kind + "Y")
    if ax is not None:
        return x + float(ax) * w, y + float(ay) * h, float(ax), float(ay)
    ox, oy = other[0] + other[2] / 2, other[1] + other[3] / 2
    dx, dy = ox - (x + w / 2), oy - (y + h / 2)
    if abs(dx) * h > abs(dy) * w:
        return (x + w, y + h / 2, 1, .5) if dx > 0 else (x, y + h / 2, 0, .5)
    return (x + w / 2, y + h, .5, 1) if dy > 0 else (x + w / 2, y, .5, 0)


def render(d):
    root = ET.fromstring(d.xml())
    cells = {c.get("id"): c for c in root.iter("mxCell")}
    geo = {}
    for cid, c in cells.items():
        g = c.find("mxGeometry")
        if c.get("vertex") and g is not None:
            geo[cid] = tuple(float(g.get(k)) for k in ("x", "y", "width", "height"))
    out = []
    for cid, c in cells.items():
        if cid not in geo:
            continue
        x, y, w, h = geo[cid]
        st = _style(c.get("style", ""))
        val = c.get("value", "").replace("<br>", "<br/>")
        if st.get("text") != "1":
            dash = ' stroke-dasharray="6 4"' if st.get("dashed") == "1" else ""
            filt = ' filter="url(#sh)"' if st.get("shadow") == "1" else ""
            out.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{float(st.get("arcSize", 0))}" fill="{st.get("fillColor")}" '
                       f'stroke="{st.get("strokeColor")}" stroke-width="{st.get("strokeWidth", 1)}"{dash}{filt}/>')
        if st.get("verticalAlign") == "top":
            pad = f'padding:{st.get("spacingTop", 0)}px 0 0 {st.get("spacingLeft", 0)}px;align-items:flex-start;justify-content:flex-start'
        elif st.get("text") == "1":
            pad = "align-items:flex-start;justify-content:flex-start"
        else:
            pad = "align-items:center;justify-content:center;text-align:center;padding:6px"
        color = st.get("fontColor", "#0f172a")
        size = st.get("fontSize", "12")
        out.append(f'<foreignObject x="{x}" y="{y}" width="{w}" height="{h}"><div xmlns="http://www.w3.org/1999/xhtml" '
                   f'style="display:flex;box-sizing:border-box;width:100%;height:100%;font-family:Helvetica,Arial,sans-serif;'
                   f'font-size:{size}px;color:{color};{pad}"><div>{val}</div></div></foreignObject>')
    for c in cells.values():
        if not c.get("edge"):
            continue
        st = _style(c.get("style", ""))
        a, b = geo[c.get("source")], geo[c.get("target")]
        x0, y0, hx0, hy0 = _anchor(a, st, "exit", b)
        x1, y1, hx1, hy1 = _anchor(b, st, "entry", a)
        pts = [(float(p.get("x")), float(p.get("y"))) for p in c.iter("mxPoint")]
        path = [(x0, y0)] + pts
        if not pts and x0 != x1 and y0 != y1:
            if hx0 in (0, 1):
                mx = (x0 + x1) / 2
                path += [(mx, y0), (mx, y1)]
            else:
                my = (y0 + y1) / 2
                path += [(x0, my), (x1, my)]
        elif pts:
            lx, ly = pts[-1]
            if lx != x1 and ly != y1:
                path.append((x1, ly) if hx1 in (0, 1) else (lx, y1))
        path.append((x1, y1))
        col, sw = st.get("strokeColor", "#334155"), st.get("strokeWidth", "2")
        dash = ' stroke-dasharray="6 4"' if st.get("dashed") == "1" else ""
        mk = "a" + col.strip("#")
        out.insert(0, f'<defs><marker id="{mk}" markerWidth="6" markerHeight="6" refX="5" refY="3" orient="auto-start-reverse">'
                      f'<path d="M0,0 L6,3 L0,6 z" fill="{col}"/></marker></defs>')
        ms = f' marker-end="url(#{mk})"' + (f' marker-start="url(#{mk})"' if st.get("startArrow", "none") != "none" else "")
        out.append(f'<polyline points="{" ".join(f"{px},{py}" for px, py in path)}" fill="none" stroke="{col}" stroke-width="{sw}"{dash}{ms}/>')
        label = (c.get("value") or "").replace("<br>", "<br/>")
        if label:
            best = max(zip(path, path[1:]), key=lambda s: abs(s[0][0] - s[1][0]) + abs(s[0][1] - s[1][1]))
            mx, my = (best[0][0] + best[1][0]) / 2, (best[0][1] + best[1][1]) / 2
            out.append(f'<foreignObject x="{mx - 110}" y="{my - 24}" width="220" height="48"><div xmlns="http://www.w3.org/1999/xhtml" '
                       f'style="display:flex;width:100%;height:100%;align-items:center;justify-content:center;font-family:Helvetica,Arial,sans-serif;'
                       f'font-size:{st.get("fontSize", 11)}px;color:{col};text-align:center"><div style="background:#fff;padding:1px 4px">{label}</div></div></foreignObject>')
    W, H = d.w, d.h
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">'
            f'<defs><filter id="sh"><feDropShadow dx="0" dy="1" stdDeviation="1.5" flood-opacity=".15"/></filter></defs>'
            f'<rect width="{W}" height="{H}" fill="#fff"/>' + "".join(out) + "</svg>")


def save(d, out_dir="."):
    out = Path(out_dir)
    (out / f"{d.name}.drawio").write_text(d.xml())
    svg = out / f"{d.name}.svg"
    svg.write_text(render(d))
    subprocess.run(["chromium", "--headless", "--no-sandbox", "--disable-gpu", f"--window-size={d.w},{d.h}",
                    "--force-device-scale-factor=1.5", f"--screenshot={out / (d.name + '.png')}", f"file://{svg.resolve()}"],
                   check=True, capture_output=True)
    print(f"wrote {d.name}.drawio, .svg, .png (fallback renderer)", file=sys.stderr)
