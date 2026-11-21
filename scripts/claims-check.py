#!/usr/bin/env python3
"""Fail when a document or a report names a repository path that does not exist.

Two modes, one implementation:

    python3 scripts/claims-check.py                # doc-reference mode
    python3 scripts/claims-check.py report.md ...  # claims mode

Doc-reference mode checks every `docs/**/*.md`, `docs/adr/*.md` and README.md.
Claims mode checks exactly the files given, for the report about to be posted.
Both are run by `scripts/gate.ps1` (the doc-reference step) and by hand on the
final report.

What counts as a named path: a token that starts with a repository top-level
directory (`crates/`, `scripts/`, `web/`, `docs/`, `spikes/`, `.github/`) or is
one of the root files named below. Globs, placeholders (`<...>`), URLs and
tokens with shell syntax are not paths this check can resolve, so they are
reported as skipped rather than silently passed. Exit 0 = every path exists,
1 = at least one missing (printed), 2 = usage error.
"""
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

TOP = r"(?:crates|scripts|web|docs|spikes|\.github)"
ROOT_FILES = r"(?:Cargo\.toml|Cargo\.lock|deny\.toml|IDENTITY\.toml|README\.md|AGENTS\.md)"
# A path token: a known top dir or root file, then further segments. Trailing
# punctuation is stripped after the match.
PATH_RE = re.compile(rf"(?<![\w./:-])((?:{TOP}/|{ROOT_FILES}\b)[A-Za-z0-9._/+:-]*)")
# Tokens we cannot resolve and should not pretend to.
SKIP_RE = re.compile(r"[*<>${}|`\\]")
# A URL or an absolute host path is not a repository path.
URL_HINT = ("://", "www.", "http")


def doc_files():
    files = []
    readme = ROOT / "README.md"
    if readme.exists():
        files.append(readme)
    docs = ROOT / "docs"
    if docs.exists():
        files.extend(sorted(docs.rglob("*.md")))
    return files


def strip_token(tok: str) -> str:
    tok = tok.split("#", 1)[0]
    # A trailing :line or :line:col is a reference, not part of the name.
    tok = re.sub(r":\d+(?::\d+)?$", "", tok)
    return tok.rstrip(".,;:)]}'\"`")


def check(files):
    missing = []
    skipped = []
    checked = 0
    for f in files:
        rel_doc = f.relative_to(ROOT) if f.is_absolute() and ROOT in f.parents else f
        try:
            text = f.read_text(encoding="utf-8", errors="replace")
        except OSError as e:
            missing.append((str(rel_doc), f"<unreadable: {e}>"))
            continue
        for m in PATH_RE.finditer(text):
            tok = m.group(1)
            start = m.start(1)
            before = text[max(0, start - 12):start]
            if any(h in before for h in URL_HINT):
                skipped.append((str(rel_doc), tok, "url"))
                continue
            # A glob or placeholder: the token is only the literal prefix. A
            # closing backtick is a delimiter, not a placeholder, so it is not
            # in this set - only the characters that start a wildcard/group.
            after = text[m.end(1):m.end(1) + 1]
            if after in "*<{([$|":
                skipped.append((str(rel_doc), tok, "glob/placeholder"))
                continue
            # A path inside an external clone (the S7 Rune study) is not a path
            # in this repository; the surrounding sentence says so.
            window = text[max(0, start - 80):start].lower()
            if "clone" in window or "upstream" in window or "rune repo" in window:
                skipped.append((str(rel_doc), tok, "external clone"))
                continue
            tok = strip_token(tok)
            if not tok:
                continue
            if SKIP_RE.search(tok):
                skipped.append((str(rel_doc), tok, "glob/placeholder"))
                continue
            checked += 1
            p = ROOT / tok
            if not p.exists():
                missing.append((str(rel_doc), tok))
    return checked, missing, skipped


def main(argv):
    if len(argv) > 1 and argv[1] in ("-h", "--help"):
        print(__doc__)
        return 0
    if len(argv) > 1:
        files = []
        for a in argv[1:]:
            p = Path(a)
            if not p.is_absolute():
                p = (Path.cwd() / p)
            if not p.exists():
                print(f"claims-check: {a}: no such file")
                return 2
            files.append(p)
    else:
        files = doc_files()

    checked, missing, skipped = check(files)
    print(f"claims-check: {len(files)} file(s), {checked} path(s) checked, "
          f"{len(skipped)} skipped (glob/placeholder/url)")
    if missing:
        print(f"claims-check: {len(missing)} MISSING path(s)")
        for doc, tok in missing:
            print(f"  {doc}: {tok}")
        return 1
    print("claims-check: every named repository path exists")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
