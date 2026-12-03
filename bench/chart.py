"""Turns the benchmark's JSON lines into a chart (results.svg) and a Markdown table (results.md).

Usage: python3 chart.py <raw.jsonl> <out dir> [note]

A first line {"meta": {...}} may change the title, subtitle, series labels ("baseline",
"extension"), the scale ("linear" instead of log), the Markdown heading, and the file names
("name", instead of results).

The chart pairs the baseline (the pure PHP middleware) with the extension, per case, on a log
scale, and states the speedup beside each pair. The SVG carries its own light and dark colors
and a tooltip per bar; results.md holds the same numbers as a table.
"""
import json
import math
import sys
from collections import OrderedDict
from html import escape

IMPLS = OrderedDict([
    ("baseline", {"label": "PHP (opis/json-schema)", "var": "--series-2"}),
    ("extension", {"label": "Rust extension", "var": "--series-1"}),
])
TITLE = "OpenAPI validation middleware: time per request, lower is better"
SUBTITLE = "Customers 1st API spec, requests and responses generated from its schemas"
STYLE = """
.viz-root { --surface: #ffffff; --ink: #191919; --ink-2: #666666; --grid: #e7e7e7; --axis: #c2c2c2;
  --series-1: #257de0; --series-2: #f47230; }
@media (prefers-color-scheme: dark) {
  .viz-root { --surface: #191919; --ink: #efefef; --ink-2: #9c9c9c; --grid: #303030; --axis: #474747;
    --series-1: #338ced; --series-2: #e76624; }
}
text { font-family: system-ui, -apple-system, "Segoe UI", sans-serif; fill: var(--ink); }
.secondary { fill: var(--ink-2); }
.title { font-size: 16px; font-weight: 600; }
.small { font-size: 12px; }
.label { font-size: 13px; }
.speedup { font-size: 13px; font-weight: 600; }
.tick { font-size: 11px; font-variant-numeric: tabular-nums; }
.grid { stroke: var(--grid); stroke-width: 1; }
.axis { stroke: var(--axis); stroke-width: 1; }
"""

WIDTH = 960
PAD = 24
PLOT_RIGHT = WIDTH - 200
BAR = 12
GAP = 2
LABEL_LINE = 20
GROUP_GAP = 16
TOP = 112


def duration(us):
    if us < 1000:
        return f"{us:.0f} µs" if us >= 10 else f"{us:.1f} µs"
    if us < 1_000_000:
        ms = us / 1000
        return f"{ms:.0f} ms" if ms >= 100 else f"{ms:.1f} ms" if ms >= 10 else f"{ms:.2f} ms"
    return f"{us / 1_000_000:.2f} s"


def speedup(ratio):
    return f"{ratio:.0f}×" if ratio >= 10 else f"{ratio:.1f}×"


def decade(us):
    return {1: "1 µs", 10: "10 µs", 100: "100 µs", 1000: "1 ms", 10_000: "10 ms", 100_000: "100 ms",
            1_000_000: "1 s", 10_000_000: "10 s"}.get(us, duration(us))


def bar_path(x, y, width, height, radius=4):
    """A bar from the baseline at x, square there and rounded at its data end."""
    r = min(radius, width, height / 2)
    return (f"M{x:.1f},{y:.1f} h{width - r:.1f} a{r},{r} 0 0 1 {r},{r} v{height - 2 * r:.1f} "
            f"a{r},{r} 0 0 1 {-r},{r} h{-(width - r):.1f} z")


def chart(cases, note, linear=False):
    values = [v for row in cases.values() for v in row.values()]
    if linear:
        top = max(values)
        step = next(s for s in (1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10_000, 20_000, 50_000,
                                100_000, 200_000, 500_000, 1_000_000) if top / s <= 6)
        low, high = 0, step * math.ceil(top / step)

        def x(us):
            return PAD + us / high * (PLOT_RIGHT - PAD)
        ticks = [step * i for i in range(int(high / step) + 1)]
    else:
        low = 10 ** math.floor(math.log10(min(values)))
        high = 10 ** math.ceil(math.log10(max(values)))
        span = math.log10(high) - math.log10(low)

        def x(us):
            return PAD + (math.log10(us) - math.log10(low)) / span * (PLOT_RIGHT - PAD)
        ticks = []
        tick = low
        while tick <= high:
            ticks.append(tick)
            tick *= 10

    group = LABEL_LINE + 2 * BAR + GAP + GROUP_GAP
    bottom = TOP + group * len(cases)
    height = bottom + 44
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" class="viz-root" width="{WIDTH}" height="{height}" '
           f'viewBox="0 0 {WIDTH} {height}" role="img" aria-label="{escape(TITLE)}">',
           f"<style>{STYLE}</style>",
           f'<rect width="{WIDTH}" height="{height}" fill="var(--surface)"/>',
           f'<text class="title" x="{PAD}" y="34">{escape(TITLE)}</text>',
           f'<text class="small secondary" x="{PAD}" y="56">{escape(SUBTITLE)}. Median, {"linear" if linear else "log"} scale'
           f'{". " + escape(note) if note else ""}.</text>']
    legend_x = PAD
    for impl in IMPLS.values():
        out.append(f'<rect x="{legend_x}" y="74" width="12" height="12" rx="2" fill="var({impl["var"]})"/>')
        out.append(f'<text class="small" x="{legend_x + 18}" y="84">{escape(impl["label"])}</text>')
        legend_x += 18 + 8 * len(impl["label"]) + 24

    for tick in ticks:
        tx = x(tick)
        out.append(f'<line class="grid" x1="{tx:.1f}" x2="{tx:.1f}" y1="{TOP - 8}" y2="{bottom - GROUP_GAP + 4}"/>')
        label = (f"{tick / 1000:g} ms" if tick else "0") if linear else decade(tick)
        out.append(f'<text class="tick secondary" x="{tx:.1f}" y="{bottom + 8}" text-anchor="middle">{label}</text>')
    out.append(f'<line class="axis" x1="{PAD}" x2="{PAD}" y1="{TOP - 8}" y2="{bottom - GROUP_GAP + 4}"/>')

    y = TOP
    for case, row in cases.items():
        out.append(f'<text class="label" x="{PAD}" y="{y + 13}">{escape(case)}</text>')
        bar_y = y + LABEL_LINE
        for key, impl in IMPLS.items():
            if key in row:
                width = max(x(row[key]) - PAD, 1)
                out.append(f'<path d="{bar_path(PAD, bar_y, width, BAR)}" fill="var({impl["var"]})">'
                           f'<title>{escape(case)}\n{escape(impl["label"])}: {duration(row[key])}</title></path>')
            bar_y += BAR + GAP
        if "baseline" in row and "extension" in row:
            ratio = row["baseline"] / row["extension"]
            verdict = f"{speedup(ratio)} faster" if ratio >= 1 else f"{speedup(1 / ratio)} slower"
            out.append(f'<text class="speedup" x="{WIDTH - PAD}" y="{y + LABEL_LINE + 11}" text-anchor="end">{verdict}</text>')
            out.append(f'<text class="small secondary" x="{WIDTH - PAD}" y="{y + LABEL_LINE + 26}" text-anchor="end">'
                       f'{duration(row["baseline"])} → {duration(row["extension"])}</text>')
        y += group
    out.append("</svg>")
    return "\n".join(out) + "\n"


def table(cases):
    lines = [f"| Case | {IMPLS['baseline']['label']} | {IMPLS['extension']['label']} | Speedup |",
             "|---|---:|---:|---:|"]
    for case, row in cases.items():
        ratio = row["baseline"] / row["extension"] if "baseline" in row and "extension" in row else None
        verdict = "–" if not ratio else speedup(ratio) if ratio >= 1 else f"{speedup(1 / ratio)} slower"
        lines.append(f"| {case} | {duration(row['baseline']) if 'baseline' in row else '–'} | "
                     f"{duration(row['extension']) if 'extension' in row else '–'} | {verdict} |")
    return "\n".join(lines) + "\n"


def main():
    raw, out_dir = sys.argv[1], sys.argv[2]
    note = sys.argv[3] if len(sys.argv) > 3 else ""
    global TITLE, SUBTITLE
    cases = OrderedDict()
    records = []
    meta = {}
    with open(raw) as f:
        for line in f:
            if not line.startswith("{"):
                continue
            record = json.loads(line)
            if "meta" in record:
                meta = record["meta"]
                continue
            records.append(record)
            cases.setdefault(record["case"], {})[record["impl"]] = record["median_us"]
    TITLE = meta.get("title", TITLE)
    SUBTITLE = meta.get("subtitle", SUBTITLE)
    for impl in IMPLS:
        IMPLS[impl]["label"] = meta.get(impl, IMPLS[impl]["label"])
    name = meta.get("name", "results")
    heading = meta.get("heading", "Median time per request through the middleware, on the Customers 1st API spec.")

    with open(f"{out_dir}/{name}.json", "w") as f:
        json.dump({"note": note, "meta": meta, "results": records}, f, indent=1, ensure_ascii=False)
    with open(f"{out_dir}/{name}.svg", "w") as f:
        f.write(chart(cases, note, meta.get("scale") == "linear"))
    with open(f"{out_dir}/{name}.md", "w") as f:
        f.write("\n".join([
            "# Benchmark results", "",
            heading + (f" {note}." if note else ""), "",
            f"![Benchmark results]({name}.svg)", "",
            table(cases),
        ]))

if __name__ == "__main__":
    main()
