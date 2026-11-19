# Raw series

The `*.jsonl` files here are evidence, not results. Each row is one sample from
`s6-load` (`t_s`, `rss_kb`, `cpu_s`, `media_cpu_s`, and the SFU's counters),
appended as the run took it.

| File | What it is |
|---|---|
| `soak-4h-aborted-103min.jsonl` | **Aborted soak. 103 minutes. NOT a result.** The 4-hour run was stopped on purpose so the machine could be shut down; 104 samples at 60 s. It is kept because it is the longest series that exists, and because it is what the leak-suspect rule was first applied to — not because it verifies anything. Do not quote it as a 4-hour soak. |

A series is only a result when it is at least 2 hours, has no time jump, and has
been through `scripts/soak-analyze.ps1`. The analysis is written next to the
other perf docs as `docs/perf/soak-<date>.md`; this directory only holds the raw
input so the fit can be re-run.