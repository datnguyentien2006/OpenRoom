// S7 follow-up: what DOM does Rune's web target actually create beside the canvas?
// The probe found accessibility roles and a text mirror in the tree; this dumps
// their shape so the report can say whether Rune ships a mirror or not, and cost it.
import { createServer } from "node:http";
import { readFile, writeFile, mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve, extname, sep, join } from "node:path";

const require = createRequire("C:/Zoom-Rust/web/package.json");
const { chromium } = require("playwright");

const root = resolve(process.argv[2] ?? "C:/Zoom-Rust/target/s7/web");
const outDir = resolve(process.argv[3] ?? "C:/Zoom-Rust/target/s7/proof");
await mkdir(outDir, { recursive: true });

const mime = { ".wasm": "application/wasm", ".js": "text/javascript", ".html": "text/html", ".ttf": "font/ttf" };
const server = createServer(async (req, res) => {
  const path = resolve(root, "." + new URL(req.url, "http://x").pathname.replace(/\/$/, "/index.html"));
  if (!path.startsWith(root + sep)) return res.writeHead(403).end();
  try {
    const bytes = await readFile(path);
    res.setHeader("Content-Type", mime[extname(path)] ?? "application/octet-stream");
    res.end(bytes);
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const url = `http://127.0.0.1:${server.address().port}/`;

const browser = await chromium.launch({
  headless: true,
  channel: "chrome",
  args: ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist", "--use-angle=default"],
});
const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: "dark" });
const page = await context.newPage();
await page.goto(url, { waitUntil: "load" });
await page.waitForFunction(() => (window.__zr?.reports ?? 0) > 0, { timeout: 40000 }).catch(() => {});

const beforeFocus = await page.evaluate(() => {
  const describe = (el) => ({
    tag: el.tagName.toLowerCase(),
    id: el.id || null,
    class: el.className || null,
    role: el.getAttribute("role"),
    ariaHidden: el.getAttribute("aria-hidden"),
    ariaLabel: el.getAttribute("aria-label"),
    tabIndex: el.tabIndex,
    nodes: el.querySelectorAll("*").length + 1,
    text: (el.innerText ?? "").replace(/\s+/g, " ").trim().slice(0, 80),
    html: el.outerHTML.replace(/\s+/g, " ").slice(0, 160),
  });
  return {
    bodyChildren: [...document.body.children].map(describe),
    domNodes: document.querySelectorAll("*").length,
  };
});

// Focus a text field, then look again: Rune moves a mirror input under the field.
await page.mouse.click(640, 0); // no-op
await page.evaluate(() => {
  const ta = document.querySelector("textarea");
  if (ta) ta.focus();
});
await page.waitForTimeout(200);
const afterFocus = await page.evaluate(() => ({
  active: document.activeElement?.tagName,
  textareas: [...document.querySelectorAll("textarea")].map((t) => ({
    id: t.id || null,
    class: t.className || null,
    ariaLabel: t.getAttribute("aria-label"),
    placeholder: t.getAttribute("placeholder"),
    type: t.type ?? null,
    style: t.getAttribute("style"),
    rect: t.getBoundingClientRect().toJSON(),
    value: t.value,
  })),
  inputs: [...document.querySelectorAll("input")].map((i) => ({
    id: i.id || null,
    type: i.type,
    ariaLabel: i.getAttribute("aria-label"),
    placeholder: i.getAttribute("placeholder"),
    rect: i.getBoundingClientRect().toJSON(),
  })),
  domNodes: document.querySelectorAll("*").length,
}));

const report = { url, beforeFocus, afterFocus };
await writeFile(join(outDir, "dom.json"), JSON.stringify(report, null, 1));
console.log(JSON.stringify(report, null, 1));
await browser.close();
server.closeAllConnections?.();
server.close();
