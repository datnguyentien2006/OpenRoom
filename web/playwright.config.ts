import { defineConfig } from "@playwright/test";

// Phase-1 browser gate. Everything here is dev-only: a real Chrome driven by
// Playwright, fake media devices, and one live zoomd started by
// scripts/e2e.ps1 (which is the entry point — it owns the server lifecycle and
// the config file this suite runs against).
//
// Rendering engine: the installed Chrome (`channel: "chrome"`), not the
// bundled Chromium — same browser a person would use, and no extra download.

const baseURL = process.env.ZR_BASE_URL ?? "http://localhost:8080";
const spki = process.env.ZR_CHROME_SPKI; // optional: pin the dev CA leaf key
const insecureTls = process.env.ZR_IGNORE_HTTPS_ERRORS === "1";
const audioFile = process.env.ZR_AUDIO_FILE; // known tone for the audio gate

const args = [
  // Fake camera/mic: a moving colour pattern + a tone, no hardware, no
  // permission prompt. The publisher still runs the real Chrome encoder.
  "--use-fake-device-for-media-stream",
  "--use-fake-ui-for-media-stream",
  "--autoplay-policy=no-user-gesture-required",
  "--disable-background-timer-throttling",
  "--disable-renderer-backgrounding",
  "--disable-backgrounding-occluded-windows",
];
// A known 440 Hz WAV instead of the fake device's default tone: the audio gate
// asserts energy on the *receiver*, and a deterministic signal keeps that
// measurable (fixtures/make-tone.mjs).
if (audioFile) args.push(`--use-file-for-fake-audio-capture=${audioFile}`);
// Trust exactly the dev certificate's key instead of bluntly ignoring every
// certificate error (the mkcert CA is not in the Windows root store of a
// non-interactive session — see docs/adr/0012).
if (spki) args.push(`--ignore-certificate-errors-spki-list=${spki}`);

export default defineConfig({
  testDir: "./e2e",
  // The audit harness (screenshots, axe, render cost) has its own config so it
  // never slows or fails the media gate: npx playwright test --config playwright.audit.config.ts
  testIgnore: ["audit/**", "parity/**"],
  outputDir: "./test-results",
  // Serial by construction: the drill measures a real encoder under load, and
  // two concurrent media sessions on one machine muddy those numbers.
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
    ignoreHTTPSErrors: insecureTls,
    launchOptions: { args },
    trace: "off",
    screenshot: "only-on-failure",
  },
});