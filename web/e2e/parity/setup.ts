// `globalSetup`: start every parity run from an empty record.
//
// The measurements are accumulated in `docs/ui/parity/run.json` because
// Playwright restarts the worker after a failing test. Clearing it once, here,
// rather than in a worker's `beforeAll`, keeps a screen from inheriting the
// previous run's rows.

import { mkdirSync } from "node:fs";
import { clearRun, OUT } from "./report";

export default async function setup(): Promise<void> {
  mkdirSync(OUT, { recursive: true });
  clearRun();
}