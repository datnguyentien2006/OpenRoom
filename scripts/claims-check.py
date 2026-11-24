#!/usr/bin/env python3
"""Fail when a document or a report names a repository path or a cited Rust
item that does not exist.

Two modes, one implementation:

    python3 scripts/claims-check.py                # doc-reference mode
    python3 scripts/claims-check.py report.md ...  # claims mode

Doc-reference mode checks every `docs/**/*.md`, `docs/adr/*.md` and README.md.
Claims mode checks exactly the files given, for the report about to be posted.
Both are run by `scripts/gate.ps1` (the doc-reference step) and by hand on the
final report.

Two kinds of claim are resolved, in both modes:

* Repository paths. A token that starts with a repository top-level directory
  (`crates/`, `scripts/`, `web/`, `docs/`, `spikes/`, `.github/`) or is one of
  the root files named below. Globs, placeholders (`<...>`), URLs and tokens
  with shell syntax are not paths this check can resolve, so they are reported
  as skipped rather than silently passed.
* Cited Rust items. A backticked token of the form
  `<crate>::<mod...>::<ident>` whose first segment names a crate directory
  under `crates/` and whose last segment looks like a function — snake_case,
  i.e. it has an underscore or is all-lowercase. The check requires a
  `fn <ident>` to exist somewhere in that crate's `.rs` files (both `src/` and
  `tests/`). CamelCase last segments are types, not functions, and are left
  alone; a token with no recognizable crate prefix, or with placeholders,
  globs, calls, generics or shell syntax, is skipped.

A short allowlist (below) skips a cited name that is genuinely not a function;
each entry carries its reason.

Exit 0 = every path and cited item exists, 1 = at least one missing (printed),
2 = usage error.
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

# A cited Rust item lives in backticks: `crate::mod...::ident`. The first
# segment must name a crate directory under `crates/`; the rest must be plain
# identifiers (no dashes, calls, generics or shell syntax).
LINK_RE = re.compile(r"`([^`\n]+)`")
CRATE_SEG_RE = re.compile(r"^[a-z0-9][a-z0-9-]*$")
IDENT_SEG_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
# Characters that mean the span is not a plain item path: placeholders, globs,
# generics, calls, or prose/shell around the name.
LINK_SKIP_RE = re.compile(r"[<>*$`|(){}\[\]\\!;&=\"'\s]")
# A definition of any function, however qualified (`pub async fn`, `fn` in an
# impl block).
FN_DEF_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")

# Cited names that are genuinely not functions, so no `fn` can back them.
LINK_ALLOWLIST = {
    # `crate::...::tests` names a whole test module rather than one test.
    "tests": "a test module, which has no `fn` of its own",
}

_FN_CACHE = {}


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


def crate_fn_names(crate: str):
    """The set of `fn` names defined anywhere in a crate, cached per run.

    Both `src/` and `tests/` are searched: a cited test may live in either, and
    a name that exists in neither is the failure this check is for.
    """
    names = _FN_CACHE.get(crate)
    if names is not None:
        return names
    names = set()
    for p in (ROOT / "crates" / crate).rglob("*.rs"):
        if "target" in p.parts:
            continue
        try:
            text = p.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        names.update(m.group(1) for m in FN_DEF_RE.finditer(text))
    _FN_CACHE[crate] = names
    return names


def cited_items(text):
    """Yield `(token, segments)` for each backticked `crate::...::ident` span."""
    for m in LINK_RE.finditer(text):
        tok = m.group(1).strip()
        if "::" not in tok or LINK_SKIP_RE.search(tok):
            continue
        parts = tok.split("::")
        if len(parts) < 3:
            continue
        if not CRATE_SEG_RE.match(parts[0]):
            continue
        if not all(IDENT_SEG_RE.match(p) for p in parts[1:]):
            continue
        if not (ROOT / "crates" / parts[0]).is_dir():
            # No recognizable crate prefix: not a citation this can resolve.
            continue
        yield tok, parts


def looks_like_a_function(seg: str) -> bool:
    """Snake_case: an underscore, or all-lowercase. `CamelCase` is a type."""
    return "_" in seg or seg.islower()


def check_symbols(files):
    missing = []
    skipped = []
    checked = 0
    for f in files:
        rel_doc = f.relative_to(ROOT) if f.is_absolute() and ROOT in f.parents else f
        try:
            text = f.read_text(encoding="utf-8", errors="replace")
        except OSError:
            # Already reported by the path pass; do not double-report.
            continue
        for tok, parts in cited_items(text):
            last = parts[-1]
            if not looks_like_a_function(last):
                skipped.append((str(rel_doc), tok, "type, not function"))
                continue
            if last in LINK_ALLOWLIST:
                skipped.append((str(rel_doc), tok, "module, not function"))
                continue
            checked += 1
            if last not in crate_fn_names(parts[0]):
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
    sym_checked, sym_missing, sym_skipped = check_symbols(files)
    print(f"claims-check: {len(files)} file(s), {checked} path(s) checked, "
          f"{len(skipped)} skipped (glob/placeholder/url)")
    print(f"claims-check: {sym_checked} cited Rust item(s) checked, "
          f"{len(sym_skipped)} skipped (type/module)")
    if missing or sym_missing:
        if missing:
            print(f"claims-check: {len(missing)} MISSING path(s)")
            for doc, tok in missing:
                print(f"  {doc}: {tok}")
        if sym_missing:
            print(f"claims-check: {len(sym_missing)} MISSING cited item(s)")
            for doc, tok in sym_missing:
                print(f"  {doc}: {tok}")
        return 1
    print("claims-check: every named repository path and cited Rust item exists")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
