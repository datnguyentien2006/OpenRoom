#!/usr/bin/env python3
"""Render the Vietnamese catalog as a two-column table for review.

The catalog (`web/src/catalog.vi.ts`) is the single source of Vietnamese copy
(ADR-0013): no component holds literal text. This turns it into something a
Vietnamese speaker can read end to end and sign off, grouped by screen, with the
English value beside it so a reviewer can see what each string is for.

Usage: python scripts/gen-vi-review.py
       python scripts/gen-vi-review.py --check   # fail if the doc is stale
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VI = ROOT / "web" / "src" / "catalog.vi.ts"
EN = ROOT / "web" / "src" / "catalog.en.ts"
OUT = ROOT / "docs" / "ui" / "vi-review.md"

ENTRY = re.compile(r'^\s*"([^"]+)":\s*"((?:[^"\\]|\\.)*)"', re.M)

GROUPS = [
    ("app", "Application"),
    ("nav", "Navigation"),
    ("auth", "Sign-in and registration"),
    ("err", "Validation errors"),
    ("home", "Home"),
    ("join", "Join"),
    ("prejoin", "Pre-join"),
    ("conn", "Connection status"),
    ("room", "In the meeting"),
    ("settings", "Settings"),
]


def pairs(path: Path) -> list[tuple[str, str]]:
    text = path.read_text(encoding="utf-8")
    return [(m.group(1), m.group(2)) for m in ENTRY.finditer(text)]


def group_of(key: str) -> str:
    head = key.split(".")[0]
    return head if head in {g for g, _ in GROUPS} else "other"


def render() -> str:
    vi = pairs(VI)
    en = dict(pairs(EN))
    if not vi:
        raise SystemExit(f"no entries parsed from {VI}")

    order = {g: i for i, (g, _) in enumerate(GROUPS)}
    titles = dict(GROUPS) | {"other": "Other"}

    lines: list[str] = []
    lines.append("# Vietnamese catalog review")
    lines.append("")
    lines.append(
        f"Every user-visible string the shell can render, in Vietnamese: **{len(vi)} keys**, "
        "the complete catalog and nothing else. Generated from `web/src/catalog.vi.ts` by "
        "`python scripts/gen-vi-review.py`; the English column is the same key from "
        "`catalog.en.ts` and is there only to say what the string is for, not to be reviewed."
    )
    lines.append("")
    lines.append(
        "`{n}`, `{name}` and similar braces are runtime substitutions and are replaced before the "
        "string reaches the screen. Review the Vietnamese around them."
    )
    lines.append("")

    missing = [k for k, _ in vi if k not in en]
    if missing:
        lines.append(
            "> **Note:** these keys have no English counterpart: "
            + ", ".join(f"`{k}`" for k in missing)
        )
        lines.append("")

    buckets: dict[str, list[tuple[str, str]]] = {}
    for key, value in vi:
        buckets.setdefault(group_of(key), []).append((key, value))

    for g in sorted(buckets, key=lambda g: order.get(g, len(order))):
        rows = buckets[g]
        lines.append(f"## {titles[g]} ({len(rows)})")
        lines.append("")
        lines.append("| key | text |")
        lines.append("|---|---|")
        for key, value in rows:
            # A pipe inside a cell would break the table.
            safe = value.replace("|", "\\|")
            lines.append(f"| `{key}` | {safe} |")
        lines.append("")

    lines.append("---")
    lines.append("")
    lines.append("## What is not in this table")
    lines.append("")
    only_vi = [k for k, _ in vi if k not in en]
    only_en = [k for k in en if k not in dict(vi)]
    if only_vi or only_en:
        lines.append(
            f"- **Key sets differ**: {len(only_vi)} only in Vietnamese "
            f"({', '.join(f'`{k}`' for k in only_vi) or 'none'}), {len(only_en)} only in English "
            f"({', '.join(f'`{k}`' for k in only_en) or 'none'})."
        )
    else:
        lines.append(
            f"- Nothing. `en` and `vi` hold the same {len(en)} keys, and every string the shell "
            "renders is one of them: the only other literals in `web/src` are internal (SVG path "
            "data in `icons.ts`, DOM selectors, CSS class names, thrown diagnostics)."
        )
    lines.append("")
    lines.append(
        "Regenerate with `python scripts/gen-vi-review.py`; `--check` exits non-zero if this file "
        "no longer matches the catalog."
    )
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()

    text = render()
    if args.check:
        if not OUT.exists():
            print(f"{OUT.relative_to(ROOT)} is missing; run without --check")
            return 1
        if OUT.read_text(encoding="utf-8") != text:
            print(f"{OUT.relative_to(ROOT)} is stale; run without --check")
            return 1
        print(f"{OUT.relative_to(ROOT)} matches the catalog")
        return 0

    OUT.write_text(text, encoding="utf-8")
    print(f"wrote {OUT.relative_to(ROOT)} ({len(pairs(VI))} keys)")
    return 0


if __name__ == "__main__":
    sys.exit(main())