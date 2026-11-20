# System changes — audit trail

Every change that reaches outside the Rust tree — a file under `web/`, a system
package, a user-level service config, a scheduled task, a CI workflow — is
logged here, one entry per change, with what changed, why, and how to undo it.
The operator reads this file to review, in one place, what the work did to the
machine and to the repo's non-Rust surface.

Newest first.

| # | What | Where | Why | Undo |
| :-- | :--- | :--- | :--- | :--- |
| 1 | Env-gated software-GL flags for Chrome, **default off** (`ZR_CHROME_SOFTWARE_GL=1` adds `--disable-gpu --disable-accelerated-video-decode --disable-accelerated-2d-canvas`) | `web/playwright.config.ts` (commit `5ff7da6`) | The fair software-path baseline in `docs/perf/desktop-budgets.md`: a browser CPU number comparable to the Rust client's lavapipe run. Without the env var the launch args are byte-for-byte what they were. | Delete the `if (process.env.ZR_CHROME_SOFTWARE_GL === "1")` block. |
| 2 | A high-entropy fixture clip `video-he` (H.264 + clip index JSON) and its generator | `web/e2e/fixtures/make-video.mjs`, `spikes/s6-load/assets/video-he.{h264,json}` (commit `945eff7`) | The decode-cost example needs content whose bitrate a real encoder would not collapse; the old flat clip measured a decoder on easy data. Additive: existing clips and their bytes are unchanged. | `git revert 945eff7`, or delete `video-he.*` and the generator's `he` mode. |

Confirmed at the time: the default behaviour of `web/playwright.config.ts` on
the committed tree is unchanged — `ZR_CHROME_SOFTWARE_GL` is unset in every gate
(`scripts/e2e.ps1` does not set it), so the browser launch args are the ones the
suites measured before the change.
