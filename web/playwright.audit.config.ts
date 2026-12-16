import { defineConfig } from "@playwright/test";

// UI audit harness: screenshots, axe-core and render-cost measurements.
//
// Deliberately separate from playwright.config.ts (the Phase-1 media gate):
// these specs are slow, they write artefacts into docs/ui/, and they are not
// part of the pass/fail gate. Run them with:
//
//   npx playwright test --config playwright.audit.config.ts
//   ..\scripts\e2e.ps1 -Spec @("--config","playwright.audit.config.ts")
//
// Same browser and fake-media arguments as the gate, so what is captured is
// what the gate exercises.

const baseURL = process.env.OPENROOM_BASE_URL ?? "http://localhost:8080";

const args = [
  "--use-fake-device-for-media-stream",
  "--use-fake-ui-for-media-stream",
  "--autoplay-policy=no-user-gesture-required",
  "--disable-background-timer-throttling",
  "--disable-renderer-backgrounding",
  "--disable-backgrounding-occluded-windows",
  // Deterministic audio devices: the audit never judges audio, but a stable
  // device list keeps the pre-join screenshots identical run to run.
  "--use-fake-device-for-media-stream",
];

export default defineConfig({
  testDir: "./e2e/audit",
  outputDir: "./test-results/audit",
  workers: 1,
  fullyParallel: false,
  retries: 0,
  timeout: 180_000,
  expect: { timeout: 20_000 },
  reporter: [["list"]],
  use: {
    baseURL,
    channel: "chrome",
    headless: true,
    ignoreHTTPSErrors: process.env.OPENROOM_IGNORE_HTTPS_ERRORS === "1",
    launchOptions: { args },
    trace: "off",
    screenshot: "only-on-failure",
    // Freeze CSS transitions/animations so a screenshot is a stable frame.
    reducedMotion: "reduce",
  },
});
