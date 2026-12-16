// Where the audit and parity harnesses write, and where their inputs live.
//
// A gate run (`scripts/e2e.ps1 -Audit` / `-Parity`) points `OPENROOM_UI_OUT` at a
// git-ignored directory, so the run leaves the tracked `docs/ui/` untouched and
// the gate receipt's HEAD is the pushed HEAD. A deliberate documentation update
// (`-UpdateDocs`, or `-Parity -Baseline`) leaves it unset and the artefacts land
// in the tracked docs/.
//
// The prototypes and the parity baseline are *inputs*, never redirected: parity
// compares against the versioned baseline, so the write root and the read root
// are deliberately different when a redirect is active.
import { join, resolve } from "node:path";

const repo = resolve(process.cwd(), "..");
const redirect = process.env.OPENROOM_UI_OUT?.trim();

/** The directory the audit/parity reports are written to (screenshots, parity/, .md). */
export const UI_ROOT = redirect ? resolve(repo, redirect) : resolve(repo, "docs/ui");

/** The tracked input tree: the prototypes, and the parity baseline. */
export const UI_INPUT = resolve(repo, "docs/ui");

/** Where the render-cost table goes. */
export const PERF_DOC = redirect
  ? join(resolve(repo, redirect), "ui-render.md")
  : resolve(repo, "docs/perf/ui-render.md");
