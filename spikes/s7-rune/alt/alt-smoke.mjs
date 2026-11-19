// S7 alt-spike smoke: serve a Leptos/Dioxus wasm build, drive the welcome form
// in Chrome, and record the two facts that matter for the comparison — it works
// in the real DOM, and axe returns 0 violations on it.
import { createServer } from "node:http";
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve, extname, join } from "node:path";

// Playwright lives in the product's web/node_modules; resolve it there exactly
// as the Rune probe does.
const require = createRequire("C:/Zoom-Rust/web/package.json");
const { chromium } = require("playwright");

const root = resolve(process.argv[2] ?? ".");
const label = process.argv[3] ?? "alt";
const outJson = process.argv[4] ?? null;
const shotDir = process.env.S7_SHOT_DIR ?? "target/s7/proof";

const mime = {
  ".wasm": "application/wasm", ".js": "text/javascript", ".html": "text/html",
  ".css": "text/css", ".json": "application/json", ".png": "image/png",
};
const server = createServer(async (req, res) => {
  const path = req.url.split("?")[0];
  const file = join(root, path === "/" ? "index.html" : path);
  try {
    const body = await readFile(file);
    res.writeHead(200, { "content-type": mime[extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch { res.writeHead(404); res.end("404"); }
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const url = `http://127.0.0.1:${server.address().port}/`;

const report = { label, url, mounted: false, interactions: {}, axe: null, ax: null, errors: [] };
const browser = await chromium.launch({ channel: "chrome", headless: true });
const page = await browser.newPage({ viewport: { width: 1000, height: 760 } });
page.on("pageerror", (e) => report.errors.push(String(e)));

try {
  await page.goto(url, { waitUntil: "load" });
  await page.waitForSelector("#f-name", { timeout: 15000 });
  report.mounted = true;
  await page.screenshot({ path: resolve(shotDir, `${label}-welcome.png`) });

  // Random ID fills the field, matching randomRoomId()'s shape.
  await page.click("#b-random");
  const room = await page.inputValue("#f-new-room");
  report.interactions.randomId = { value: room, shapeOk: /^[A-Za-z]+-[a-z0-9]{4}[#!@%^&][a-z0-9]{3}$/.test(room) };

  // Empty name -> the empty-name error, same text as the TypeScript UI.
  await page.click("#b-create");
  const err = (await page.textContent("#welcome-error")) ?? "";
  report.interactions.emptyNameError = { text: err.trim(), matchesTs: err.includes("Enter your name first.") };

  // Typing reaches the reactive model.
  await page.fill("#f-name", "Nguyen");
  report.interactions.nameRoundtrip = (await page.inputValue("#f-name")) === "Nguyen";

  // The DOM advantage, measured: axe on the real DOM.
  await page.addScriptTag({ path: resolve("C:/Zoom-Rust/web/node_modules/axe-core/axe.min.js") });
  const axe = await page.evaluate(async () => {
    const r = await axe.run(document, { resultTypes: ["violations", "incomplete", "passes"] });
    const map = (list) => list.map((v) => ({ id: v.id, impact: v.impact, nodes: v.nodes.length, targets: v.nodes.map((n) => n.target.join(" ")) }));
    return {
      violations: map(r.violations),
      incomplete: map(r.incomplete),
      passCount: r.passes.length,
    };
  });
  report.axe = axe;

  // The accessibility tree the browser actually builds from the markup.
  const snap = await page.accessibility.snapshot();
  const roles = {};
  const walk = (n) => { if (!n) return; roles[n.role] = (roles[n.role] ?? 0) + 1; (n.children ?? []).forEach(walk); };
  walk(snap);
  report.ax = { roles, nodes: Object.values(roles).reduce((a, b) => a + b, 0) };
} catch (e) {
  report.errors.push("fatal: " + String(e));
} finally {
  await browser.close();
  server.close();
}
console.log(JSON.stringify(report, null, 2));
if (outJson) await (await import("node:fs/promises")).writeFile(outJson, JSON.stringify(report, null, 2));
