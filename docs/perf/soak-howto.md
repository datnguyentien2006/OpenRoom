# How to run the 4-hour soak

This is the procedure for the one measurement the project still owes: does the
SFU's memory stay flat over hours, or does it creep? Everything here is about
producing a series that can be trusted. The tooling is `scripts/soak.ps1` (start)
and `scripts/soak-analyze.ps1` (read), and the run is the evidence — not the
report written from it.

**What a soak can prove:** that at 20 participants on this machine, for this
duration, RSS does not trend upward and the media thread's CPU does not drift.
**What it cannot prove:** anything about a real encoder, real networks, a
different machine, or the code paths the participant set does not exercise
(joins, leaves, reconnects, screen share). A clean 4-hour run is a strong
statement about a leak; it is not a statement about correctness.

## Before you start (five minutes, and they matter)

1. **Plug the laptop in.** A run on battery is a run whose CPU is being
   throttled by a power policy you did not intend to measure.
2. **Disable sleep.** Note the current value first, so you can put it back.

   ```powershell
   powercfg /q SCHEME_CURRENT SUB_SLEEP STANDBYIDLE   # current AC value
   powercfg /change standby-timeout-ac 0              # never sleep (plugged in)
   powercfg /change hibernate-timeout-ac 0
   ```

   To revert, put back the minutes you read from `powercfg /q`:

   ```powershell
   powercfg /change standby-timeout-ac 30
   powercfg /change hibernate-timeout-ac 180
   ```

   Turning the **display** off is fine and saves power; only suspend and
   hibernate break the series. Do not close the lid.
3. **Close what competes for the CPU.** The script refuses to start if `cargo`,
   `rustc`, Chrome, Edge, Playwright or another `s6-load` is running, and warns
   about Node and editors. Close browsers and games; they are what turns
   "0.23 cores" into a number about the machine's mood.
4. **Leave the machine alone.** No builds, no video calls, no large copies. If
   you must use it, do it and accept the run may be flagged.

## Start it

```powershell
.\scripts\soak.ps1 -Hours 4 -Peers 20
```

- **Minimum useful duration: 2 hours.** **Preferred: 4 hours.** Below two hours
  the post-warm-up window is too short for the slope rule to mean anything, and
  the analyzer will say "not judged" rather than invent a verdict.
- The script builds release, creates `~/s6-runs/<timestamp>/` (it never
  overwrites), writes `meta.json`, and starts `s6-load` as a transient systemd
  **user** unit, so closing the terminal does not kill it.
- It prints the PID, the expected end time (UTC and local), the exact command to
  watch progress, the command to stop it, and the command to analyse it.
- Default sample interval is **60 s** (240 rows for 4 hours). `-SampleSecs 10`
  gives five times the resolution and 1,440 rows; use it only if you have a
  reason, because it costs a little CPU itself.
- The load is `--peers 20` with the SFU pinned to CPU 0 and the generator on
  CPUs 1..15, exactly as in S6, so the new run is comparable to the 30-minute
  reference.

## While it runs

```powershell
# how many samples and the last two rows
wsl -d Ubuntu-24.04 -- bash -c 'wc -l ~/s6-runs/<timestamp>/soak.jsonl && tail -n 2 ~/s6-runs/<timestamp>/soak.jsonl'
```

The series is appended to disk as it is taken, so an interrupted run still
leaves everything up to the interruption.

## Stop it early (if you have to)

```powershell
wsl -d Ubuntu-24.04 -- bash ~/s6-runs/<timestamp>/stop.sh
```

The series stays. The analyzer will report it as **INVALID — ended early**,
which is the correct reading: a partial run is not a 4-hour result.

## Read the result

```powershell
.\scripts\soak-analyze.ps1 '~/s6-runs/<timestamp>'
```

It writes `docs/perf/soak-<date>.md` and prints the verdict. The rules it
applies, in the order it applies them:

| Question | Rule | If it fails |
|---|---|---|
| Was the clock continuous? | no gap over **2× the sample interval** | **INVALID**, every jump listed |
| Did the run finish? | at least ~95 % of the samples the requested duration implies | **INVALID — ended early** |
| Did anyone drop? | `sfu_clients` never below `2 × peers` after ramp-up | **INVALID**, sessions lost counted |
| Did the media loop stall? | `sfu_loop_iters` advances every window | **INVALID**, stalls listed |
| Is memory trending? | post-warm-up slope **> +3 MB/h** with **R² > 0.5** | **LEAK SUSPECT** |
| Is the window long enough? | ≥ 20 min after warm-up | otherwise **not judged** |

Warm-up is `clamp(10 % of the run, 10 min, 30 min)`; for runs of 20 minutes or
less it is the first quarter. The analyzer states which warm-up it used.

## What to send back

The run directory name (`~/s6-runs/<timestamp>/`) and the generated
`docs/perf/soak-<date>.md`. If the run was flagged, say what you were doing when
it was flagged — a suspension you know about is worth more than a clean-looking
fit. The raw `soak.jsonl` is the evidence and should be copied into
`docs/perf/raw/` if the result is quoted anywhere.