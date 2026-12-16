import { defineConfig } from "@playwright/test";

// Design-parity gate: the four supplied prototypes against the shipped shell.
// Separate from the functional suite because it measures, it does not drive
// media, and it writes docs/ui/parity/ rather than asserting behaviour.
//
// Run through `scripts/e2e.ps1 -Parity`: it starts the openroomd the shell needs and
// sets OPENROOM_BASE_URL. `npm run parity` alone expects a server already on :8080.

const baseURL = process.env.OPENROOM_BASE_URL ?? "http://localhost:8080";

export default defineConfig({
  testDir: "./e2e/parity",
  outputDir: "./test-results/parity",
  workers: 1,
  fullyParallel: false,
  retries: 0,
  timeout: 420_000,
  expect: { timeout: 20_000 },
  reporter: [["list"]],
  // Each screen appends its rows to docs/ui/parity/run.json as it finishes, and
  // the teardown renders docs/ui/parity.md from the whole file: Playwright
  // restarts the worker after a failure, so anything held in module state would
  // be lost and the document would only ever hold the last screen.
  globalSetup: "./e2e/parity/setup.ts",
  globalTeardown: "./e2e/parity/report.ts",
  use: {
    baseURL,
    channel: "chrome",
    headless: true,
    // The pre-join screen really opens the camera; the fake device keeps the
    // run headless and deterministic, exactly as the functional gate does.
    launchOptions: {
      args: [
        "--use-fake-device-for-media-stream",
        "--use-fake-ui-for-media-stream",
        "--autoplay-policy=no-user-gesture-required",
      ],
    },
    trace: "off",
    screenshot: "off",
  },
});