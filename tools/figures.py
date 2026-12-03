"""Draw the validation figures in docs/figures/ as standalone SVG.

    python tools/figures.py

Standard library only. The numbers are copied from docs/validation/results.md
(written by `ingest validate`); update them here when that report changes.
The SVGs follow the viewer's light or dark theme, and each mark has a <title>
tooltip.
"""

from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "docs" / "figures"

# Fixed identity per method across every figure.
KRIGING, IDW, NEAREST = "s1", "s2", "s3"

STYLE = """
<style>
  svg { --surface:#ffffff; --ink:#191919; --ink2:#666666; --grid:#e7e7e7; --axis:#c2c2c2;
        --s1:#257de0; --s2:#f47230; --s3:#00b894; }
  @media (prefers-color-scheme: dark) {
    svg { --surface:#191919; --ink:#efefef; --ink2:#9c9c9c; --grid:#303030; --axis:#474747;
          --s1:#338ced; --s2:#e76624; --s3:#00a888; }
  }
  text { font-family: system-ui, -apple-system, "Segoe UI", sans-serif; fill: var(--ink2); font-size: 12px; }
  .title { fill: var(--ink); font-size: 15px; font-weight: 600; }
  .sub { font-size: 12px; }
  .lab { fill: var(--ink); font-size: 12px; }
  .tick { font-variant-numeric: tabular-nums; }
  .grid { stroke: var(--grid); stroke-width: 1; }
  .axis { stroke: var(--axis); stroke-width: 1; }
  .bg { fill: var(--surface); }
  .ref { stroke: var(--axis); stroke-width: 1.5; stroke-dasharray: 4 4; fill: none; }
  .s1 { stroke: var(--s1); fill: var(--s1); }
  .s2 { stroke: var(--s2); fill: var(--s2); }
  .s3 { stroke: var(--s3); fill: var(--s3); }
  .muted { stroke: var(--ink2); fill: var(--ink2); }
  .line { fill: none; stroke-width: 2; stroke-linejoin: round; stroke-linecap: round; }
  .dash { stroke-dasharray: 5 4; }
  .ring { stroke: var(--surface); stroke-width: 2; }
  .hollow { fill: var(--surface); stroke-width: 2; }
</style>
"""


def svg(w, h, body, label):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" '
        f'role="img" aria-label="{label}">{STYLE}<rect class="bg" width="{w}" height="{h}" rx="8"/>'
        + "".join(body)
        + "</svg>\n"
    )


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def marker(shape, cls, x, y, tip, r=4.5):
    t = f"<title>{esc(tip)}</title>"
    if shape == "square":
        return f'<rect class="{cls} ring" x="{x - r:.1f}" y="{y - r:.1f}" width="{2 * r}" height="{2 * r}" rx="1.5">{t}</rect>'
    if shape == "diamond":
        d = r * 1.25
        return f'<path class="{cls} ring" d="M{x:.1f} {y - d:.1f}L{x + d:.1f} {y:.1f}L{x:.1f} {y + d:.1f}L{x - d:.1f} {y:.1f}Z">{t}</path>'
    if shape == "hollow":
        return f'<circle class="{cls} hollow" cx="{x:.1f}" cy="{y:.1f}" r="{r - 0.5}">{t}</circle>'
    return f'<circle class="{cls} ring" cx="{x:.1f}" cy="{y:.1f}" r="{r}">{t}</circle>'


def legend(x, y, items):
    """items: (shape, cls, dashed, text). Laid out in one row."""
    out = []
    for shape, cls, dashed, text in items:
        d = " dash" if dashed else ""
        out.append(f'<line class="{cls} line{d}" x1="{x}" y1="{y}" x2="{x + 22}" y2="{y}"/>')
        out.append(marker(shape, cls, x + 11, y, text, r=4))
        out.append(f'<text x="{x + 28}" y="{y + 4}">{esc(text)}</text>')
        x += 36 + 6.6 * len(text) + 18
    return out


# ---------------------------------------------------------------- reliability

# (mean prediction, observed share), raw and calibrated indicator kriging.
RELIABILITY = {
    "Dakota": {
        "raw": [(0.02, 0.12), (0.15, 0.24), (0.25, 0.36), (0.35, 0.40), (0.45, 0.49),
                (0.55, 0.56), (0.65, 0.61), (0.75, 0.66), (0.85, 0.72), (0.98, 0.86)],
        "cal": [(0.16, 0.12), (0.26, 0.17), (0.35, 0.35), (0.45, 0.46), (0.55, 0.56),
                (0.65, 0.64), (0.76, 0.78), (0.83, 0.86)],
        "lam": 0.66,
    },
    "Otter Tail": {
        "raw": [(0.04, 0.18), (0.15, 0.24), (0.25, 0.31), (0.35, 0.35), (0.45, 0.41),
                (0.55, 0.48), (0.65, 0.56), (0.75, 0.62), (0.85, 0.70), (0.95, 0.78)],
        "cal": [(0.18, 0.16), (0.25, 0.24), (0.35, 0.33), (0.45, 0.43), (0.55, 0.56),
                (0.65, 0.67), (0.73, 0.78)],
        "lam": 0.59,
    },
}


def reliability():
    W, H = 850, 500
    size, top = 300, 136
    body = [
        '<text class="title" x="24" y="34">Sand and gravel probabilities: predicted vs observed</text>',
        '<text class="sub" x="24" y="54">Held-out wells (5 km blocks). On the dashed diagonal a prediction of 30% '
        "comes true 30% of the time.</text>",
    ]
    body += legend(24, 92, [
        ("circle", "s1", False, "Calibrated (as the app shows)"),
        ("hollow", "muted", True, "Raw indicator kriging"),
    ])
    for i, (county, d) in enumerate(RELIABILITY.items()):
        x0 = 70 + i * 390
        X = lambda v: x0 + v * size
        Y = lambda v: top + size - v * size
        body.append(f'<text class="lab" x="{x0}" y="{top - 8}" font-weight="600">{county} '
                    f'<tspan class="sub" font-weight="400" style="fill:var(--ink2)">(pulled {1 - d["lam"]:.0%} '
                    "towards the mean)</tspan></text>")
        for t in (0, 0.25, 0.5, 0.75, 1):
            body.append(f'<line class="grid" x1="{X(0)}" x2="{X(1)}" y1="{Y(t)}" y2="{Y(t)}"/>')
            body.append(f'<line class="grid" x1="{X(t)}" x2="{X(t)}" y1="{Y(0)}" y2="{Y(1)}"/>')
            body.append(f'<text class="tick" x="{X(t)}" y="{Y(0) + 18}" text-anchor="middle">{t:.0%}</text>')
            body.append(f'<text class="tick" x="{X(0) - 8}" y="{Y(t) + 4}" text-anchor="end">{t:.0%}</text>')
        body.append(f'<line class="axis" x1="{X(0)}" x2="{X(1)}" y1="{Y(0)}" y2="{Y(0)}"/>')
        body.append(f'<line class="ref" x1="{X(0)}" y1="{Y(0)}" x2="{X(1)}" y2="{Y(1)}"/>')
        for key, cls, shape, dash in (("raw", "muted", "hollow", " dash"), ("cal", "s1", "circle", "")):
            pts = d[key]
            path = "M" + "L".join(f"{X(p):.1f} {Y(o):.1f}" for p, o in pts)
            body.append(f'<path class="{cls} line{dash}" d="{path}"/>')
            name = "raw" if key == "raw" else "calibrated"
            for p, o in pts:
                body.append(marker(shape, cls, X(p), Y(o),
                                   f"{county}, {name}: predicted {p:.0%}, observed {o:.0%}"))
        body.append(f'<text x="{X(0.5)}" y="{Y(0) + 38}" text-anchor="middle">Predicted chance of sand and gravel</text>')
        if i == 0:
            body.append(f'<text x="{x0 - 50}" y="{Y(0.5)}" text-anchor="middle" '
                        f'transform="rotate(-90 {x0 - 50} {Y(0.5)})">Observed share</text>')
        # Direct label on the raw curve's overconfident end.
        p, o = d["raw"][-2]
        body.append(f'<text x="{X(p) + 8}" y="{Y(o) + 18}">raw: too sure</text>')
    return svg(W, H, body, "Reliability diagram for sand and gravel probabilities, Dakota and Otter Tail")


# ------------------------------------------------------------- hold-out scheme

HOLDOUT = {  # RMSE, Dakota bedrock depth
    "schemes": ["Random wells", "2 km blocks", "5 km blocks", "10 km blocks"],
    IDW: ("IDW", "square", [9.12, 15.02, 19.55, 23.37]),
    KRIGING: ("Ordinary kriging", "circle", [9.30, 14.02, 18.07, 21.65]),
}


def holdout():
    W, H = 640, 400
    L, R, T, B = 70, 150, 100, 340
    X = lambda i: L + i * (W - L - R) / 3
    Y = lambda v: B - v / 25 * (B - T)
    body = [
        '<text class="title" x="24" y="34">How the hold-out scheme changes the score</text>',
        '<text class="sub" x="24" y="54">Dakota bedrock depth, error at held-out wells (RMSE, metres). '
        "Bigger held-out blocks</text>",
        '<text class="sub" x="24" y="70">mean further to the nearest training well. The app reports 5 km blocks.</text>',
    ]
    for v in (0, 5, 10, 15, 20, 25):
        body.append(f'<line class="grid" x1="{L}" x2="{X(3)}" y1="{Y(v)}" y2="{Y(v)}"/>')
        body.append(f'<text class="tick" x="{L - 8}" y="{Y(v) + 4}" text-anchor="end">{v} m</text>')
    body.append(f'<line class="axis" x1="{L}" x2="{X(3)}" y1="{Y(0)}" y2="{Y(0)}"/>')
    body.append(f'<line class="grid" x1="{X(2)}" x2="{X(2)}" y1="{T - 6}" y2="{B}" style="stroke:var(--axis);stroke-dasharray:2 3"/>')
    for i, s in enumerate(HOLDOUT["schemes"]):
        body.append(f'<text x="{X(i)}" y="{B + 20}" text-anchor="middle">{s}</text>')
    for cls in (IDW, KRIGING):
        name, shape, vals = HOLDOUT[cls]
        path = "M" + "L".join(f"{X(i):.1f} {Y(v):.1f}" for i, v in enumerate(vals))
        body.append(f'<path class="{cls} line" d="{path}"/>')
        for i, v in enumerate(vals):
            body.append(marker(shape, cls, X(i), Y(v), f"{name}, {HOLDOUT['schemes'][i]}: RMSE {v:.1f} m"))
        dy = -6 if cls == IDW else 12
        body.append(f'<text class="lab" x="{X(3) + 12}" y="{Y(vals[3]) + dy}">{name} {vals[3]:.1f} m</text>')
    body += legend(24, 380, [("square", IDW, False, "IDW"), ("circle", KRIGING, False, "Ordinary kriging")])
    return svg(W, H, body, "RMSE of IDW and ordinary kriging under four hold-out schemes")


# ------------------------------------------------------------ formation tops

UNITS = [  # top to bottom: name, n, nearest, IDW, kriging (RMSE m)
    ("Decorah Shale", 26, 20.18, 15.62, 11.89),
    ("Platteville and Glenwood", 209, 14.67, 5.16, 5.07),
    ("St. Peter Sandstone", 1152, 14.39, 7.30, 5.33),
    ("Prairie du Chien Group", 2441, 16.97, 9.44, 7.61),
    ("Jordan Sandstone (reference)", 3537, 16.81, 14.79, 11.46),
    ("St. Lawrence Formation", 725, 26.18, 25.20, 17.28),
    ("Tunnel City Group", 460, 29.44, 28.80, 20.37),
    ("Wonewoc Sandstone", 130, 22.54, 23.82, 25.20),
    ("Eau Claire Formation", 116, 26.05, 20.16, 30.52),
    ("Mt. Simon Sandstone", 82, 26.70, 20.32, 30.40),
    ("Precambrian", 40, 30.78, 21.55, 29.79),
]


def formations():
    row = 30
    L, R, T = 250, 40, 116
    W = 760
    B = T + row * len(UNITS)
    H = B + 50
    X = lambda v: L + v / 35 * (W - L - R)
    body = [
        '<text class="title" x="24" y="34">Formation tops at held-out wells, Dakota County</text>',
        '<text class="sub" x="24" y="54">RMSE in metres, units in stratigraphic order. Kriging hangs every top '
        "from the Jordan Sandstone,</text>",
        '<text class="sub" x="24" y="70">so it wins near it and loses on the deep, sparsely drilled units below '
        "the Tunnel City.</text>",
    ]
    body += legend(24, 96, [
        ("circle", KRIGING, False, "Kriging (the app)"),
        ("square", IDW, False, "IDW"),
        ("diamond", NEAREST, False, "Nearest well"),
    ])
    for v in range(0, 36, 5):
        body.append(f'<line class="grid" x1="{X(v)}" x2="{X(v)}" y1="{T}" y2="{B}"/>')
        body.append(f'<text class="tick" x="{X(v)}" y="{B + 18}" text-anchor="middle">{v} m</text>')
    for i, (name, n, near, idw, kr) in enumerate(UNITS):
        y = T + row * (i + 0.5)
        body.append(f'<text class="lab" x="{L - 12}" y="{y + 4}" text-anchor="end">{esc(name)}'
                    f'<tspan style="fill:var(--ink2)"> · {n:,}</tspan></text>')
        lo, hi = min(near, idw, kr), max(near, idw, kr)
        body.append(f'<line class="axis" x1="{X(lo)}" x2="{X(hi)}" y1="{y}" y2="{y}"/>')
        for v, cls, shape, m in ((near, NEAREST, "diamond", "Nearest well"), (idw, IDW, "square", "IDW"),
                                 (kr, KRIGING, "circle", "Kriging")):
            body.append(marker(shape, cls, X(v), y, f"{name}, {m}: {v:.1f} m (n = {n:,})"))
    body.append(f'<text x="{L - 12}" y="{B + 36}" text-anchor="end">· held-out tops</text>')
    return svg(W, H, body, "RMSE of formation tops by unit and method, Dakota County")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    for name, f in (("reliability", reliability), ("holdout", holdout), ("formations", formations)):
        p = OUT / f"{name}.svg"
        p.write_text(f(), encoding="utf-8")
        print(p)


if __name__ == "__main__":
    main()
