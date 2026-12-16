#!/usr/bin/env python3
"""Classify the browser suite's skips, and fail on the ones that are not expected.

The gate may not paper over a spec that should have run. A skip is one of four
classes:

  auth-mode    the spec cannot run in this deployment mode (accounts vs
               anonymous); running its tier is the fix, not editing the spec
  lan-only     the spec needs a LAN origin (`-Lan`); the default venue is
               loopback, so it skips by design
  env-gated    an opt-in probe that only runs when its OPENROOM_* switch is set
               (audio-latency, clientload, native-interop, native-publish speech)
  venue-missing  anything else: a spec that was supposed to run and did not.
               This is a failure, not a footnote.

`auth-mode` and `lan-only` are benign. `env-gated` is benign -- the probes are
run by the separate `-Perf` tier (scripts/e2e.ps1 -Perf), not by `-Full`.
`venue-missing` fails the run. `--allow-skipped` (scripts/e2e.ps1
-AllowSkippedBrowser) is the only way to pass with a skip in the last class, and
the receipt records that it was used.

`--inject-venue <spec>` adds a synthetic venue-missing skip for the negative
control: it must make this script (and therefore the gate) fail.

Usage:
    python3 scripts/skip-classify.py <playwright-json-report> [--allow-skipped]
                                     [--inject-venue <spec.ts>]
Exit 0 = only benign skips (or --allow-skipped), 1 = a venue-missing skip.
"""
import json
import os
import sys

# A spec whose skips are known and benign, by class. A spec not listed here can
# only be benign by its reason text (see `reason_class`).
#
# `env-gated` is listed only for the opt-in probes the separate `-Perf` tier
# names (scripts/e2e.ps1 -Perf: audio-latency, clientload, native-interop). A
# spec that *should* run in the tier that invoked it is deliberately not here:
# `native-publish.spec.ts`'s tone and consent tests run under `-Native`, and
# their skip reasons carry the `OPENROOM_NATIVE_PUBLISH` switch, so `reason_class`
# keeps them benign in the plain/parity/audit steps without a blanket file rule
# that would also hide a consent test that skipped for the wrong reason.
BY_FILE = {
    "tls.spec.ts": "auth-mode",
    "http-cookie.spec.ts": "lan-only",
    "audio-latency.spec.ts": "env-gated",
    "clientload.spec.ts": "env-gated",
    "native-interop.spec.ts": "env-gated",
}

BENIGN = {"auth-mode", "lan-only", "env-gated"}


def reason_class(reason: str) -> str:
    low = reason.lower()
    if "auth mode" in low or "accounts mode" in low or "tls.spec" in low:
        return "auth-mode"
    if "lan origin" in low or "not a lan" in low or "-lan" in low:
        return "lan-only"
    if "opt-in" in low or "needs openroom_" in low or "set openroom_" in low:
        return "env-gated"
    return "venue-missing"


def skip_reason(test: dict) -> str:
    for a in test.get("annotations") or []:
        if a.get("type") == "skip":
            return a.get("description") or ""
    return ""


def walk(suites, file, out):
    for suite in suites or []:
        f = suite.get("file") or file
        for spec in suite.get("specs") or []:
            for test in spec.get("tests") or []:
                if test.get("status") != "skipped":
                    continue
                reason = skip_reason(test)
                cls = BY_FILE.get(os.path.basename(f or "")) or reason_class(reason)
                out.append((os.path.basename(f or "?"), spec.get("title", "?"), cls, reason))
        walk(suite.get("suites"), f, out)


def main(argv):
    if not argv:
        print(__doc__)
        return 2
    path = argv[0]
    allow = "--allow-skipped" in argv
    inject = None
    if "--inject-venue" in argv:
        inject = argv[argv.index("--inject-venue") + 1]

    try:
        with open(path, "r", encoding="utf-8") as fh:
            report = json.load(fh)
    except (OSError, ValueError) as e:
        print(f"skip-classes FAIL: cannot read report {path}: {e}")
        return 1

    rows = []
    walk(report.get("suites"), None, rows)

    # The negative control for the classifier: a skip that must fail the gate.
    if inject:
        rows.append((inject, "<injected>", "venue-missing",
                     "venue-missing: injected by --inject-venue (negative control)"))

    counts = {"auth-mode": 0, "lan-only": 0, "env-gated": 0, "venue-missing": 0}
    for _, _, cls, _ in rows:
        counts[cls] = counts.get(cls, 0) + 1

    if rows:
        print("skipped specs, by class:")
        for f, title, cls, reason in rows:
            print(f"  [{cls}] {f} - {title}" + (f" ({reason})" if reason else ""))
    print(
        "skip-classes: "
        f"auth-mode={counts['auth-mode']} lan-only={counts['lan-only']} "
        f"env-gated={counts['env-gated']} venue-missing={counts['venue-missing']}"
    )

    unexplained = [r for r in rows if r[2] not in BENIGN]
    if not unexplained:
        print("skip-classes PASS: every skip is auth-mode, lan-only or env-gated")
        return 0
    if allow:
        print(
            f"skip-classes PASS (--allow-skipped): {len(unexplained)} venue-missing "
            f"skip(s) tolerated on request"
        )
        return 0
    print(
        f"skip-classes FAIL: {len(unexplained)} venue-missing skip(s); the offending "
        "specs were expected to run. Fix the venue, or pass -AllowSkippedBrowser "
        "to record the override."
    )
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
