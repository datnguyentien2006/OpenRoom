# Raw series

The `*.jsonl` files here are evidence, not results. Each row is one sample from
`s6-load` (`t_s`, `rss_kb`, `cpu_s`, `media_cpu_s`, and the SFU's counters),
appended as the run took it.

| File | What it is |
|---|---|
| `soak-4h-2026-11-19.jsonl` | **The 4-hour soak. This is the result.** 239 samples at 60 s, 20 participants, SFU on cpu 0 and the generator on 1–15. RSS fills to ≈406 MB by minute 60 and is flat after (+0.1 MB/h over the last two hours, R² 0.01). Analysis: [`../soak-2026-11-19.md`](../soak-2026-11-19.md). Started with `-Force` (28 Node processes were running), which is recorded in its `meta.json` and only weakens the CPU comparison, not the memory series. |
| `soak-4h-aborted-103min.jsonl` | **Aborted. 103 minutes. NOT a result.** The earlier 4-hour attempt was stopped on purpose so the machine could be shut down; 104 samples at 60 s. Kept because it is the series that first showed the trend sitting on the leak-suspect line (+3.2 MB/h, R² 0.75) instead of the +9.3 MB/h the 30-minute run suggested. Do not quote it as a 4-hour soak. |
| `soak-smoke-2min-2026-11-19.jsonl` | **Not a result.** The 2-minute run that exercised `scripts/soak.ps1` and `scripts/soak-analyze.ps1` end to end. |

A series is only a result when it is at least 2 hours, has no time jump, and has
been through `scripts/soak-analyze.ps1`. The analysis is written next to the
other perf docs as `docs/perf/soak-<date>.md`; this directory only holds the raw
input so the fit can be re-run.