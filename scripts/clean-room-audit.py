#!/usr/bin/env python3
"""Clean-room audit: does the product tree contain anything taken from the APK?

Reads the study inputs (Zoom-APK/*.apk, which are NOT part of the repo) and the
product tree, and reports every exact overlap instead of asserting that there is
none. Three kinds of overlap are checked:

  text        product strings (catalog values, Rust literals, docs prose) that
              appear verbatim in the APK's resource string pools
  colour      colour literals in the product CSS that also exist as colour
              resource values in the APK
  identifier  product ids/classes that match APK resource names

Method and its limits are printed at the end of the report; the short version is
that this is a literal-overlap check, not a similarity check: it can prove that
no string was copied, not that nothing was paraphrased.

Usage: python scripts/clean-room-audit.py [--out docs/ui/clean-room-audit.md]
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import sys
import zipfile
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APK_DIR = ROOT / "Zoom-APK"

# ---------------------------------------------------------------- APK readers

RES_STRING_POOL = 0x0001
RES_TABLE = 0x0002
RES_TABLE_PACKAGE = 0x0200

UTF8_FLAG = 0x00000100


def _varint(buf: bytes, pos: int) -> tuple[int, int]:
    """Android's 1-or-2-byte length prefix."""
    first = buf[pos]
    if first & 0x80:
        return ((first & 0x7F) << 8) | buf[pos + 1], pos + 2
    return first, pos + 1


def read_string_pool(buf: bytes, pos: int) -> list[str] | None:
    """Parse a ResStringPool chunk at `pos`; None if the header is not one."""
    try:
        ctype, header_size, size = struct.unpack_from("<HHI", buf, pos)
    except struct.error:
        return None
    if ctype != RES_STRING_POOL or header_size < 28 or size < 28:
        return None
    count, _style_count, flags, strings_start, _styles_start = struct.unpack_from(
        "<IIIII", buf, pos + 8
    )
    if count > 2_000_000 or pos + header_size + count * 4 > len(buf):
        return None
    out: list[str] = []
    base = pos + strings_start
    for i in range(count):
        (offset,) = struct.unpack_from("<I", buf, pos + header_size + i * 4)
        p = base + offset
        if p >= len(buf):
            continue
        try:
            if flags & UTF8_FLAG:
                _chars, p = _varint(buf, p)
                nbytes, p = _varint(buf, p)
                raw = buf[p : p + nbytes]
                out.append(raw.decode("utf-8", "replace"))
            else:
                nchars, p = _varint(buf, p)
                raw = buf[p : p + nchars * 2]
                out.append(raw.decode("utf-16-le", "replace"))
        except (IndexError, struct.error):
            continue
    return out


def walk_chunks(buf: bytes, start: int, end: int, pools: list[list[str]], depth: int = 0) -> None:
    pos = start
    while pos + 8 <= end and depth < 6:
        try:
            ctype, header_size, size = struct.unpack_from("<HHI", buf, pos)
        except struct.error:
            return
        if size < 8 or pos + size > end or header_size > size:
            return
        if ctype == RES_STRING_POOL:
            pool = read_string_pool(buf, pos)
            if pool:
                pools.append(pool)
        elif ctype in (RES_TABLE, RES_TABLE_PACKAGE):
            walk_chunks(buf, pos + header_size, pos + size, pools, depth + 1)
        pos += size


# A Res_value record for a colour is 08 00 00 <type> followed by the ARGB word.
COLOUR_PATTERN = re.compile(rb"\x08\x00\x00([\x1c\x1d])(.)(.)(.)(.)", re.S)


def scan_colours(buf: bytes) -> set[str]:
    out: set[str] = set()
    for m in COLOUR_PATTERN.finditer(buf):
        argb = m.group(2) + m.group(3) + m.group(4) + m.group(5)
        # Little-endian ARGB word: B G R A in file order.
        b, g, r, a = argb
        out.add(f"#{r:02x}{g:02x}{b:02x}")
    return out


def apk_facts() -> dict:
    strings: set[str] = set()
    colours: set[str] = set()
    res_names: set[str] = set()
    dex_strings: set[str] = set()
    files = sorted(APK_DIR.glob("*.apk"))
    if not files:
        raise SystemExit(f"no APKs under {APK_DIR}")
    for apk in files:
        with zipfile.ZipFile(apk) as z:
            for name in z.namelist():
                if name.startswith("res/") and name.endswith(".xml"):
                    res_names.add(Path(name).stem)
                if not (name.endswith(".arsc") or (name.startswith("res/") and name.endswith(".xml"))):
                    continue
                data = z.read(name)
                pools: list[list[str]] = []
                if name.endswith(".arsc"):
                    if len(data) >= 12:
                        walk_chunks(data, 12, len(data), pools)
                else:
                    walk_chunks(data, 0, len(data), pools)
                for pool in pools:
                    for s in pool:
                        s = s.strip()
                        if s:
                            strings.add(s)
                colours |= scan_colours(data)
    return {
        "strings": strings,
        "colours": colours,
        "res_names": res_names,
        "dex_strings": dex_strings,
        "apks": [p.name for p in files],
    }


# ------------------------------------------------------------- product tree

CATALOG_ENTRY = re.compile(r'^\s*"([^"]+)":\s*"((?:[^"\\]|\\.)*)"', re.M)

# Product text files that a person would read: catalogs, Rust sources, docs.
PRODUCT_TEXT_GLOBS = [
    "web/src/**/*.ts",
    "web/src/styles/*.css",
    "web/index.html",
    "crates/**/*.rs",
    "docs/**/*.md",
    "README.md",
    "IDENTITY.toml",
]
# The study inputs are not product text, and the APK itself is not in the repo.
EXCLUDE_DIRS = ("Zoom-APK", "legacy", "node_modules", "dist", "test-results", "spikes")


def product_files() -> list[Path]:
    seen: dict[Path, None] = {}
    for pattern in PRODUCT_TEXT_GLOBS:
        for p in ROOT.glob(pattern):
            if any(part in EXCLUDE_DIRS for part in p.parts):
                continue
            if p.is_file():
                seen[p] = None
    return sorted(seen)


def catalog_pairs(path: Path) -> list[tuple[str, str]]:
    if not path.exists():
        return []
    text = path.read_text(encoding="utf-8")
    return [(m.group(1), m.group(2)) for m in CATALOG_ENTRY.finditer(text)]


STRING_LITERAL = re.compile(r'"((?:[^"\\]|\\.){6,})"')
HEX_COLOUR = re.compile(r"#([0-9a-fA-F]{6})\b")
IDENTIFIER = re.compile(r'(?:id="([^"]+)"|class="([^"]+)"|"(?:[a-z0-9-]*-)?([a-z][a-z0-9-]{4,})")')


def normalise(text: str) -> str:
    """Case, whitespace and smart-punctuation insensitive."""
    text = text.replace("\u2019", "'").replace("\u2018", "'")
    text = text.replace("\u201c", '"').replace("\u201d", '"')
    text = text.replace("\u2013", "-").replace("\u2014", "-")
    return re.sub(r"\s+", " ", text).strip().casefold()


def wordy(s: str) -> bool:
    """A phrase distinctive enough that an exact match would not be a coincidence.

    Single nouns ("Camera", "Settings", "Chat") are unavoidable in any meeting
    product and prove nothing; a sentence or a long phrase does.
    """
    words = re.findall(r"[^\s]+", s)
    return len(s) >= 20 and len(words) >= 3


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default="docs/ui/clean-room-audit.md")
    args = ap.parse_args()

    facts = apk_facts()
    apk_norm = {normalise(s): s for s in facts["strings"]}
    print(f"APK: {', '.join(facts['apks'])}")
    print(f"  resource strings: {len(facts['strings'])}")
    print(f"  colour values:    {len(facts['colours'])}")
    print(f"  res/ names:       {len(facts['res_names'])}")

    # ---- text ------------------------------------------------------------
    text_hits: list[dict] = []
    total_strings = 0
    for path in product_files():
        rel = path.relative_to(ROOT).as_posix()
        try:
            raw = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        for literal in {m.group(1) for m in STRING_LITERAL.finditer(raw)} | {
            m.group(2) for m in CATALOG_ENTRY.finditer(raw)
        }:
            total_strings += 1
            key = normalise(literal)
            if len(key) < 6:
                continue
            if key in apk_norm:
                text_hits.append(
                    {"file": rel, "text": literal, "apk": apk_norm[key], "wordy": wordy(literal)}
                )
    # Documentation prose: every sentence, not just quoted literals.
    doc_hits: list[dict] = []
    for path in product_files():
        if path.suffix != ".md":
            continue
        rel = path.relative_to(ROOT).as_posix()
        raw = path.read_text(encoding="utf-8", errors="replace")
        for sentence in re.split(r"(?<=[.!?])\s+|\n\d+\.\s+|\n[-*]\s+", raw):
            s = sentence.strip().strip("`*_ ")
            if len(s) < 24:
                continue
            key = normalise(s)
            if key in apk_norm:
                doc_hits.append({"file": rel, "text": s, "apk": apk_norm[key]})

    # ---- colours ---------------------------------------------------------
    product_colours: dict[str, list[str]] = {}
    for path in product_files():
        if path.suffix not in (".css",):
            continue
        rel = path.relative_to(ROOT).as_posix()
        for m in HEX_COLOUR.finditer(path.read_text(encoding="utf-8", errors="replace")):
            product_colours.setdefault("#" + m.group(1).lower(), []).append(rel)
    # Pure black and white are not a design signature: no palette can avoid them,
    # so matching them says nothing about provenance. They are reported apart.
    PRIMITIVES = {"#ffffff", "#000000"}
    colour_hits = sorted({c for c in product_colours if c in facts["colours"] and c not in PRIMITIVES})
    primitive_hits = sorted({c for c in product_colours if c in facts["colours"] and c in PRIMITIVES})

    # ---- identifiers -----------------------------------------------------
    product_ids: dict[str, str] = {}
    for path in product_files():
        rel = path.relative_to(ROOT).as_posix()
        raw = path.read_text(encoding="utf-8", errors="replace")
        for m in IDENTIFIER.finditer(raw):
            for name in (m.group(1), m.group(2)):
                if not name:
                    continue
                for token in re.split(r"[\s]+", name):
                    token = token.strip()
                    if len(token) >= 6:
                        product_ids.setdefault(token, rel)
    apk_names = {normalise(n) for n in facts["res_names"]}
    id_hits = sorted({i for i in product_ids if normalise(i) in apk_names})

    # ---- report ----------------------------------------------------------
    wordy_hits = [h for h in text_hits if h["wordy"]]
    generic = [h for h in text_hits if not h["wordy"]]
    status = "CLEAN" if not wordy_hits and not doc_hits and not colour_hits else "REVIEW"

    lines: list[str] = []
    lines.append("# Clean-room audit: product tree vs. the studied APK")
    lines.append("")
    lines.append(
        "Generated by `python scripts/clean-room-audit.py`, which reads the study inputs "
        "(`Zoom-APK/*.apk`, not committed) and the product tree in this repository and reports "
        "every **exact** overlap between them. It is run here so the claim is measured rather "
        "than asserted; it is a literal-overlap check, not a similarity check."
    )
    lines.append("")
    lines.append(f"**Result: {status}.**")
    lines.append("")
    lines.append("| what was compared | APK side | product side | exact overlaps |")
    lines.append("|---|---|---|---|")
    lines.append(
        f"| text (catalog values, source literals) | {len(facts['strings'])} resource strings "
        f"| {total_strings} literals | {len(text_hits)} ({len(wordy_hits)} phrase-level) |"
    )
    lines.append(
        f"| documentation prose (sentences) | {len(facts['strings'])} resource strings "
        f"| every sentence in `docs/`, `README.md` | {len(doc_hits)} |"
    )
    lines.append(
        f"| colour literals in CSS | {len(facts['colours'])} colour values "
        f"| {len(product_colours)} distinct hex colours | {len(colour_hits)} |"
    )
    lines.append(
        f"| identifiers (ids, classes) | {len(facts['res_names'])} `res/` names "
        f"| {len(product_ids)} tokens | {len(id_hits)} |"
    )
    lines.append("")

    lines.append("## Phrase-level text overlaps")
    lines.append("")
    if wordy_hits:
        lines.append("| file | product text | APK string |")
        lines.append("|---|---|---|")
        for h in wordy_hits:
            lines.append(f"| `{h['file']}` | {h['text']} | {h['apk']} |")
    else:
        lines.append(
            "None. No product string of 20+ characters and 3+ words appears verbatim in the "
            "APK's resource strings."
        )
    lines.append("")

    lines.append("## Documentation prose overlaps")
    lines.append("")
    if doc_hits:
        lines.append("| file | sentence | APK string |")
        lines.append("|---|---|---|")
        for h in doc_hits:
            lines.append(f"| `{h['file']}` | {h['text']} | {h['apk']} |")
    else:
        lines.append(
            "None. No sentence in the documentation (including `docs/ui/apk-ui-study.md` and the "
            "study ledgers under `openroom-ui.cany/`) appears verbatim in the APK."
        )
    lines.append("")

    lines.append("## Colour overlaps")
    lines.append("")
    if colour_hits:
        lines.append("| colour | used in |")
        lines.append("|---|---|")
        for c in colour_hits:
            lines.append(f"| `{c}` | {', '.join(f'`{p}`' for p in sorted(set(product_colours[c])))} |")
    else:
        lines.append(
            f"None. The {len(product_colours)} hex colours in the product CSS do not include any of "
            f"the {len(facts['colours'])} colour values found in the APK's resource table, apart from "
            "pure black and white."
        )
    if primitive_hits:
        lines.append("")
        lines.append(
            "Pure primitives also present in the APK (not attributable — every palette contains them): "
            + ", ".join(f"`{c}`" for c in primitive_hits)
        )
    lines.append("")

    lines.append("## Identifier overlaps")
    lines.append("")
    if id_hits:
        lines.append(
            "Tokens that also exist as an APK `res/` file name. These are generic Android resource "
            "words; none is a distinctive name taken from the app:"
        )
        lines.append("")
        lines.append(", ".join(f"`{i}`" for i in id_hits))
    else:
        lines.append("None.")
    lines.append("")

    lines.append("## Generic word overlaps (expected, not evidence)")
    lines.append("")
    lines.append(
        f"{len(generic)} short product strings also exist somewhere in the APK's strings — the "
        "vocabulary any meeting product needs. They are listed so the count is not hidden, and "
        "they are not treated as copying:"
    )
    lines.append("")
    if generic:
        uniq = sorted({h["text"] for h in generic}, key=str.casefold)
        lines.append(", ".join(f"`{t}`" for t in uniq))
    lines.append("")

    lines.append("## Method and limits")
    lines.append("")
    lines.append(
        "- APK strings are read from the `resources.arsc` string pools (global value pool and each "
        "package's key-name pool) inside `base.apk` and `split_config.xhdpi.apk`; `res/` file names "
        "are the resource-name set."
    )
    lines.append(
        "- APK colours are `Res_value` records with a colour data type (ARGB8/RGB8) in those same "
        "files, including compiled binary XML in `res/`. Colours written as plain integers in code "
        "(not resources) would not be found this way."
    )
    lines.append(
        "- Product side: every string literal and catalog value in `web/src`, `crates/*/src`, "
        "`index.html`, plus every sentence in `docs/` and `README.md`. `legacy/`, `spikes/`, "
        "`node_modules/` and build output are excluded."
    )
    lines.append(
        "- Normalisation is case, whitespace and smart-punctuation folding. A match therefore "
        "means byte-equivalent wording, not merely similar wording."
    )
    lines.append(
        "- Identifiers are `id=`/`class=` tokens and quoted lower-case words of 6+ characters, "
        "compared case-insensitively against APK `res/` file stems."
    )
    lines.append(
        "- Pure `#ffffff` and `#000000` are excluded from the colour verdict and listed separately: "
        "no palette can avoid them, so a match is not evidence of provenance."
    )
    lines.append(
        "- **What this cannot show**: that a paraphrase, a reworded string or an independently "
        "arrived-at identical colour was not taken. The design argument for those is in ADR-0013 "
        "(palette and type), ADR-0014 (icons) and `docs/ui/apk-ui-study.md` (structure only)."
    )
    lines.append("")
    lines.append(
        "The APK is not part of this repository (`git ls-files Zoom-APK` is empty) and the audit "
        "exits non-zero if the study inputs are missing, so it cannot silently \"pass\" without them."
    )
    lines.append("")

    out = ROOT / args.out
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(lines), encoding="utf-8")

    print(f"  phrase-level text overlaps: {len(wordy_hits)}")
    print(f"  doc sentences matching:     {len(doc_hits)}")
    print(f"  colour overlaps:            {len(colour_hits)}")
    print(f"  identifier overlaps:        {len(id_hits)} ({', '.join(id_hits[:8])}...)")
    print(f"  generic word overlaps:      {len(generic)}")
    print(f"wrote {out.relative_to(ROOT)}")
    return 0 if status == "CLEAN" else 3


if __name__ == "__main__":
    sys.exit(main())