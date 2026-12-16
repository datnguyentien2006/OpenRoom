#!/usr/bin/env python3
"""Hard KPI gate runner (W2-L14): evaluates docs/perf/kpi-thresholds.json
against measured KPI_METRIC values from the Rust KPI probe binaries
(crates/openroom-client-media/tests/kpi_gate.rs and the openroom-desktop
kpi_tests module) plus optional release-binary size/stamp checks.

Exit 1 on ANY missing, invalid, or breaching required KPI. Structural
and ratio rules are strict in both profiles; wall-time rules carry
per-profile thresholds in the manifest so debug builds never false-fail
on optimization differences. Operator-only rows are listed, never faked.
"""
import argparse
import json
import math
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
METRIC_RE = re.compile(r"KPI_METRIC (\{.*\})")


def cargo_env():
    import os
    env = dict(os.environ)
    env["OPENROOM_KPI"] = "1"
    return env


def run_cargo(args, label, timeout=1200):
    print(f"[kpi] {label}: {' '.join(args)}")
    try:
        proc = subprocess.run(
            args, cwd=str(ROOT), env=cargo_env(), text=True,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        print(f"[kpi] FAIL {label}: timed out after {timeout}s")
        return None
    out = proc.stdout or ""
    if proc.returncode != 0:
        print(f"[kpi] FAIL {label}: cargo exited {proc.returncode}")
        for line in out.splitlines()[-25:]:
            print(f"    {line}")
        return None
    return out


def collect_from_cargo(profile, platform):
    metrics = {}
    wins = platform == "windows-msvc"
    rel = ["--release"] if profile == "release" else []
    if wins:
        tool = ["cargo", "+1.100.0-x86_64-pc-windows-msvc"]
        tgt = ["--target", "x86_64-pc-windows-msvc"]
        feats = ["--features", "audio-device,camera-mf,screen-wgc"]
    else:
        tool = ["cargo"]
        tgt = []
        feats = []
    jobs = [
        ("media kpi probes", tool + ["test"] + rel + ["-p", "openroom-client-media", "--test", "kpi_gate"] + feats + tgt + ["--", "--nocapture"]),
        ("desktop kpi probes", tool + ["test"] + rel + ["-p", "openroom-desktop", "--bin", "openroom-desktop"] + feats + tgt + ["kpi", "--", "--nocapture"]),
    ]
    for label, cmd in jobs:
        out = run_cargo(cmd, label)
        if out is None:
            continue
        for line in out.splitlines():
            m = METRIC_RE.search(line)
            if not m:
                continue
            try:
                obj = json.loads(m.group(1))
                metrics[str(obj["id"])] = obj["value"]
            except Exception as exc:
                print(f"[kpi] WARN unparseable KPI_METRIC line ({exc}): {line.strip()}")
    return metrics


def collect_from_input(path):
    try:
        data = json.loads(Path(path).read_text())
    except Exception as exc:
        print(f"[kpi] FAIL cannot read input json {path}: {exc}")
        return {}
    items = data["metrics"] if isinstance(data, dict) and "metrics" in data else data
    out = {}
    if isinstance(items, dict):
        return {str(k): v for k, v in items.items()}
    for it in items:
        out[str(it["id"])] = it["value"]
    return out


def head_sha():
    try:
        p = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(ROOT), text=True,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30)
        return p.stdout.strip() if p.returncode == 0 else ""
    except Exception:
        return ""


def finite_or_none(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    if isinstance(value, int):
        return value
    try:
        return value if math.isfinite(value) else None
    except OverflowError:
        return None


def collect_binaries():
    metrics = {}
    sha = head_sha()
    stamp_ok = 1
    for name, exe in (("binary_size_openroomd_mb", "openroomd.exe"),
                      ("binary_size_openroom_desktop_mb", "openroom-desktop.exe")):
        path = ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / exe
        if not path.exists():
            print(f"[kpi] FAIL binary missing: {path}")
            stamp_ok = 0
            continue
        metrics[name] = path.stat().st_size / 1_000_000.0
        try:
            v = subprocess.run([str(path), "--version"], text=True,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=30)
            text = v.stdout or ""
        except Exception as exc:
            print(f"[kpi] FAIL binary --version failed for {exe}: {exc}")
            stamp_ok = 0
            continue
        if not sha:
            print(f"[kpi] FAIL cannot determine git HEAD for stamp check ({exe})")
            stamp_ok = 0
        elif sha not in text:
            print(f"[kpi] FAIL {exe} --version does not stamp HEAD {sha}: {text.strip()}")
            stamp_ok = 0
        if "dirty" in text:
            print(f"[kpi] FAIL {exe} --version is dirty: {text.strip()}")
            stamp_ok = 0
    metrics["binary_stamp_clean"] = stamp_ok
    return metrics


def threshold_for(rule, profile):
    if "thresholds" in rule:
        return rule["thresholds"][profile]
    return rule["threshold"]


def compare(measured, comparator, threshold):
    if comparator == "<=":
        return measured <= threshold
    if comparator == ">=":
        return measured >= threshold
    if comparator == "==":
        return abs(float(measured) - float(threshold)) <= 1e-6
    raise ValueError(f"unknown comparator {comparator!r}")


def margin(measured, comparator, threshold):
    try:
        m = float(measured)
        t = float(threshold)
    except (OverflowError, ValueError, TypeError):
        return None
    if comparator == "<=":
        return t - m
    if comparator == ">=":
        return m - t
    return m - t


def main(argv=None):
    ap = argparse.ArgumentParser(description="Hard KPI gate runner (see docs/perf/kpi-thresholds.json)")
    ap.add_argument("--thresholds", default="docs/perf/kpi-thresholds.json")
    ap.add_argument("--profile", choices=["debug", "release"], default="debug")
    ap.add_argument("--platform", choices=["wsl", "windows-msvc"], default=None)
    ap.add_argument("--check-binaries", action="store_true")
    ap.add_argument("--input-json", default=None, help="evaluate metrics from a JSON file instead of running cargo probes")
    ap.add_argument("--receipt-out", default=None, help="write a machine-readable JSON receipt to this path")
    args = ap.parse_args(argv)
    platform = args.platform or ("wsl" if sys.platform.startswith("linux") else "windows-msvc")
    profile = args.profile
    started = time.time()

    manifest = json.loads((ROOT / args.thresholds).read_text())
    rules = manifest.get("rules", [])

    if args.input_json:
        metrics = collect_from_input(args.input_json)
    else:
        metrics = collect_from_cargo(profile, platform)
    if args.check_binaries:
        metrics.update(collect_binaries())

    results = []
    verdict_all = "PASS"
    for rule in rules:
        rid = rule["id"]
        if rule.get("platform", "all") not in ("all", platform):
            continue
        if rule.get("profile", "all") not in ("all", profile):
            continue
        if rule.get("binaries") and not args.check_binaries:
            continue
        threshold = threshold_for(rule, profile)
        comparator = rule["comparator"]
        measured = metrics.get(rid, None)
        if measured is None:
            verdict, note = "MISSING", "required KPI not measured"
        elif isinstance(measured, bool) or not isinstance(measured, (int, float)) or (isinstance(measured, float) and (math.isnan(measured) or math.isinf(measured))):
            verdict, note = "INVALID", f"non-numeric measured value {measured!r}"
        elif compare(measured, comparator, threshold):
            verdict, note = "PASS", ""
        else:
            verdict, note = "FAIL", "threshold breached"
        entry = {
            "id": rid,
            "measured": finite_or_none(measured),
            "comparator": comparator,
            "threshold": threshold,
            "unit": rule.get("unit", ""),
            "verdict": verdict,
            "margin": finite_or_none(margin(measured, comparator, threshold)) if verdict in ("PASS", "FAIL") else None,
            "note": note,
        }
        results.append(entry)
        if verdict != "PASS":
            verdict_all = "FAIL"
        print(f"KPI {verdict:7s} {rid} measured={measured!r} threshold={comparator}{threshold} unit={rule.get('unit','')} margin={entry['margin']}")

    if not results:
        verdict_all = "FAIL"
        print("KPI FAIL no active rules evaluated (empty selection is never a pass)")
    operator_ids = [o["id"] for o in manifest.get("operator_only", [])]
    elapsed = round(time.time() - started, 3)
    print(f"KPI-GATE verdict={verdict_all} platform={platform} profile={profile} rules={len(results)} elapsed_s={elapsed}")
    if operator_ids:
        print("KPI OPERATOR-ONLY (not evaluated): " + ", ".join(operator_ids))

    if args.receipt_out:
        receipt = {
            "gate": "kpi_gate",
            "platform": platform,
            "profile": profile,
            "check_binaries": bool(args.check_binaries),
            "verdict": verdict_all,
            "elapsed_s": elapsed,
            "rules": results,
            "operator_only": operator_ids,
        }
        out = Path(args.receipt_out)
        if not out.is_absolute():
            out = ROOT / out
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(receipt, indent=2) + "\n")
        print(f"KPI receipt written: {out}")

    return 0 if verdict_all == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())