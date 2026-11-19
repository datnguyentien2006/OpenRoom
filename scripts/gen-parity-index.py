#!/usr/bin/env python3
"""Write docs/ui/parity/index.html from the run's own artefacts.

The parity run already writes everything a reviewer needs - run.json with the
numbers and the causes, and three PNGs per screen/viewport - but the numbers
live in a Markdown table and the images are 36 loose files. This page puts each
screen's prototype, shell and diff side by side, with the measured fidelity
share and the top causes under it, so "how close is it" is one scroll instead of
three documents.

Inputs (all written by `scripts/e2e.ps1 -Parity`):
  docs/ui/parity/run.json
  docs/ui/parity/<screen>.<vp>.{prototype,shell,diff}.png

Usage:
  python scripts/gen-parity-index.py            # write the page
  python scripts/gen-parity-index.py --check    # fail if the page is stale
"""

from __future__ import annotations

import json
import sys
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PARITY = ROOT / "docs" / "ui" / "parity"
RUN = PARITY / "run.json"
OUT = PARITY / "index.html"

SCREENS = ["welcome", "share", "prejoin", "meeting"]
VIEWPORTS = [("phone", 390, 844), ("tablet", 820, 1180), ("desktop", 1440, 900)]

# The gate's fidelity thresholds, from web/e2e/parity.spec.ts. A screen over its
# line is a failure, and the page should show that without being asked.
THRESHOLDS = {"welcome": 1.0, "share": 1.0, "prejoin": 1.0, "meeting": 4.0}


def render() -> str:
    run = json.loads(RUN.read_text(encoding="utf-8"))
    fidelity = run["fidelity"]
    overflow = run["overflow"]
    causes = {(c["screen"], c["vp"]): c["causes"] for c in run["ratios"]}
    geometry = run["geometry"]

    rows: list[str] = []
    for screen in SCREENS:
        cells: list[str] = []
        for vp, w, h in VIEWPORTS:
            key = f"{screen}.{vp}"
            pct = fidelity[key]
            limit = THRESHOLDS[screen]
            state = "pass" if pct <= limit else "fail"
            # A prototype that overflows its own viewport cannot be compared on
            # width; the run says so and skips those edges.
            spill = overflow.get(key, 0)
            spill_note = f'<p class="note">prototype overflows by {spill}px; widths not compared</p>' if spill else ""
            top = causes.get(key, [])[:3]
            cause_list = ""
            if top:
                items = "".join(
                    f'<li><code>{escape(sel)}</code> <span class="{"x" if n >= 500 else "y"}">{n}</span></li>'
                    for sel, n in top
                )
                cause_list = f'<ul class="causes">{items}</ul>'
            cells.append(
                f"""      <figure class="shot {state}">
        <figcaption><b>{vp}</b> {w}&times;{h} &middot; <span class="pct">{pct:.2f}%</span> differ &middot; limit {limit:.0f}%</figcaption>
        <div class="tri">
          <a href="{screen}.{vp}.prototype.png"><img loading="lazy" src="{screen}.{vp}.prototype.png" alt="{screen} {vp} prototype"></a>
          <a href="{screen}.{vp}.shell.png"><img loading="lazy" src="{screen}.{vp}.shell.png" alt="{screen} {vp} shell"></a>
          <a href="{screen}.{vp}.diff.png"><img loading="lazy" src="{screen}.{vp}.diff.png" alt="{screen} {vp} diff mask"></a>
        </div>
        <p class="legend">prototype &middot; shell &middot; diff (red = differs)</p>
        {spill_note}
        {cause_list}
      </figure>"""
            )
        rows.append(
            f"""    <section id="{screen}">
      <h2>{screen}</h2>
      <div class="row">
{chr(10).join(cells)}
      </div>
    </section>"""
        )

    blocked = [g for g in geometry if not g["fits"]]
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Design parity - Zoom Rust</title>
<style>
  :root {{ color-scheme: light dark; --bg: #f7f7f8; --fg: #1b1b1f; --mut: #5c5c66; --line: #d8d8dd; --bad: #b3261e; --ok: #1e6f3e; }}
  @media (prefers-color-scheme: dark) {{ :root {{ --bg: #141417; --fg: #ececf1; --mut: #a0a0ab; --line: #33333a; --bad: #ff8a80; --ok: #7fd39b; }} }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; padding: 24px; background: var(--bg); color: var(--fg);
         font: 14px/1.45 system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; }}
  h1 {{ font-size: 20px; margin: 0 0 4px; }}
  p.lede {{ color: var(--mut); margin: 0 0 20px; max-width: 78ch; }}
  h2 {{ font-size: 15px; text-transform: uppercase; letter-spacing: .08em; color: var(--mut);
        margin: 28px 0 8px; border-bottom: 1px solid var(--line); padding-bottom: 6px; }}
  .row {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 16px; }}
  .shot {{ margin: 0; padding: 10px; border: 1px solid var(--line); border-radius: 8px; background: var(--bg); }}
  .shot.fail {{ border-color: var(--bad); }}
  .shot figcaption {{ font-size: 12px; color: var(--mut); margin-bottom: 8px; }}
  .shot .pct {{ color: var(--fg); font-variant-numeric: tabular-nums; }}
  .shot.fail .pct {{ color: var(--bad); }}
  .tri {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 4px; }}
  .tri img {{ width: 100%; height: auto; display: block; border: 1px solid var(--line); border-radius: 4px; background: #fff; }}
  .legend {{ font-size: 11px; color: var(--mut); margin: 6px 0 0; }}
  .note {{ font-size: 11px; color: var(--bad); margin: 6px 0 0; }}
  ul.causes {{ margin: 6px 0 0; padding-left: 16px; font-size: 11px; color: var(--mut); }}
  ul.causes code {{ font-size: 10.5px; }}
  ul.causes .x {{ color: var(--bad); }}
  ul.causes .y {{ color: var(--mut); }}
  footer {{ margin-top: 32px; color: var(--mut); font-size: 12px; border-top: 1px solid var(--line); padding-top: 12px; }}
  a {{ color: inherit; }}
</style>
</head>
<body>
<h1>Design parity</h1>
<p class="lede">
  Prototype, shipped shell and the diff mask for every screen and viewport,
  from the last <code>npm run parity</code>. The percentage is the share of
  viewport pixels that differ after text is made transparent and
  <code>img</code>/<code>video</code>/<code>canvas</code> are hidden, so it
  measures layout, not copy. Red in the mask is a differing pixel. Numbers and
  the "what is deliberately not compared" list are in
  <a href="../parity.md">parity.md</a>; this page is generated by
  <code>scripts/gen-parity-index.py</code> and never edited by hand.
</p>
{chr(10).join(rows)}
<footer>
  {len(blocked)} geometry edge(s) skipped because the prototype itself overflows
  its viewport; the notes under each shot name them. Fidelity limits:
  welcome/share/prejoin 1%, meeting 4% (the meeting bar's chip and dock split
  are design differences, documented in parity.md).
</footer>
</body>
</html>
"""


def main() -> int:
    if not RUN.exists():
        print(f"{RUN.relative_to(ROOT)} is missing; run `npm run parity` first", file=sys.stderr)
        return 2
    page = render()
    if "--check" in sys.argv:
        if not OUT.exists():
            print(f"{OUT.relative_to(ROOT)} is missing; run without --check", file=sys.stderr)
            return 1
        if OUT.read_text(encoding="utf-8") != page:
            print(f"{OUT.relative_to(ROOT)} is stale; run without --check", file=sys.stderr)
            return 1
        print(f"{OUT.relative_to(ROOT)} is current")
        return 0
    OUT.write_text(page, encoding="utf-8")
    print(f"wrote {OUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())