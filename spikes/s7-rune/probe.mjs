// S7 probe: serve the Rune web build, drive it in the installed Chrome, and
// report what a browser can actually see and do with a canvas-only UI.
//
// Everything here is measurement, not assertion theatre: adapter facts, frames,
// axe results, the accessibility tree, the model behind window.__zr, typing and
// IME composition, the QR decoded from the rendered pixels, and the alignment
// error of a DOM <video> positioned over a Rune element.
import { createServer } from "node:http";
import { readFile, writeFile, mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve, extname, sep, join } from "node:path";

const require = createRequire("C:/Zoom-Rust/web/package.json");
const { chromium, firefox, webkit } = require("playwright");
const jsQR = createRequire("C:/Zoom-Rust/target/s7/tools/package.json")("jsqr");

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
const want = (process.env.S7_PASSES ?? "main,fragment,engines").split(",");
const report = { url, args: [], gpu: null, load: {}, frames: {}, dom: {}, axe: null, ax: null, engines: {} };
report.args = ["--enable-unsafe-webgpu", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist", "--use-angle=default"];

/** Bound a pass so one wedged engine cannot hide the rest of the evidence. */
function within(ms, label, work) {
  return Promise.race([
    work,
    new Promise((_, reject) => setTimeout(() => reject(new Error(`${label} exceeded ${ms} ms`)), ms)),
  ]);
}

// Count the frames the runtime asks for, and the GPU submissions it makes, so
// "idle does not spin" is a number and not a claim.
const initScript = () => {
  window.__s7 = { rafs: 0, submits: 0, gpuErrors: [], firstSubmit: null, t0: performance.now() };
  const raf = window.requestAnimationFrame;
  window.requestAnimationFrame = (cb) => {
    window.__s7.rafs++;
    return raf.call(window, cb);
  };
  if (globalThis.GPUQueue) {
    const submit = GPUQueue.prototype.submit;
    GPUQueue.prototype.submit = function (...args) {
      window.__s7.submits++;
      if (window.__s7.firstSubmit === null) window.__s7.firstSubmit = performance.now();
      return submit.apply(this, args);
    };
  }
  if (globalThis.GPUAdapter) {
    const requestDevice = GPUAdapter.prototype.requestDevice;
    GPUAdapter.prototype.requestDevice = async function (...args) {
      const device = await requestDevice.apply(this, args);
      device.addEventListener("uncapturederror", (e) => window.__s7.gpuErrors.push(e.error.message));
      return device;
    };
  }
};

const launch = (deviceScaleFactor, colorScheme, engine = chromium) => {
  const isChromium = engine === chromium;
  return engine.launch({
    headless: true,
    ...(isChromium ? { channel: "chrome", args: report.args } : { timeout: 45000 }),
  }).then((browser) => browser.newContext({
    viewport: { width: 1280, height: 800 },
    deviceScaleFactor,
    colorScheme,
    // Clipboard grants are a Chromium extension of the Playwright API.
    ...(isChromium ? { permissions: ["clipboard-read", "clipboard-write"] } : {}),
  }).then((context) => ({ browser, context })));
};

/** The GPU the page can actually reach: measured on the page, after navigation. */
async function gpuReport(page) {
  return page.evaluate(async () => {
    const canWebGpu = !!navigator.gpu;
    const webgl2 = !!document.createElement("canvas").getContext("webgl2");
    if (!canWebGpu) return { canWebGpu, webgl2 };
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) return { canWebGpu, webgl2, adapter: null };
    const info = adapter.info ?? {};
    return {
      canWebGpu,
      webgl2,
      adapter: {
        vendor: info.vendor,
        architecture: info.architecture,
        device: info.device,
        description: info.description,
        isFallback: adapter.isFallbackAdapter ?? null,
        maxTexture2D: adapter.limits?.maxTextureDimension2D,
        features: [...adapter.features].slice(0, 8),
      },
    };
  });
}

async function pageRects(page) {
  return page.evaluate(() => {
    const canvas = document.querySelector("canvas");
    const scale = canvas.clientWidth ? canvas.width / canvas.clientWidth : 1;
    return { scale, origin: canvas.getBoundingClientRect() };
  });
}

async function rect(page, key) {
  const { scale, origin } = await pageRects(page);
  const device = await page.evaluate((k) => window.__zr?.rects?.[k] ?? null, key);
  if (!device) return null;
  const [x, y, w, h] = device;
  return { x: origin.x + x / scale, y: origin.y + y / scale, width: w / scale, height: h / scale };
}

async function clickKey(page, key) {
  const r = await rect(page, key);
  if (!r || r.width <= 0) throw new Error(`no rectangle for ${key}`);
  await page.mouse.click(r.x + r.width / 2, r.y + r.height / 2);
}

const state = (page) => page.evaluate(() => window.__zr?.state ?? null);

async function axeRun(page) {
  const axePath = resolve("C:/Zoom-Rust/web/node_modules/axe-core/axe.min.js");
  await page.addScriptTag({ path: axePath });
  return page.evaluate(async () => {
    const result = await axe.run(document, { resultTypes: ["violations", "incomplete", "passes"] });
    return {
      violations: result.violations.map((v) => ({ id: v.id, impact: v.impact, nodes: v.nodes.length })),
      incomplete: result.incomplete.map((v) => ({ id: v.id, impact: v.impact, nodes: v.nodes.length })),
      passes: result.passes.length,
      rulesEvaluated: result.passes.length + result.incomplete.length + result.violations.length,
    };
  });
}

async function axTree(page) {
  const cdp = await page.context().newCDPSession(page);
  const { nodes } = await cdp.send("Accessibility.getFullAXTree");
  const kept = nodes
    .filter((n) => !n.ignored)
    .map((n) => ({
      role: n.role?.value,
      name: (n.name?.value ?? "").slice(0, 48),
      focusable: n.properties?.some((p) => p.name === "focusable" && p.value?.value) ?? false,
    }));
  return {
    total: nodes.length,
    kept: kept.filter((n) => n.role !== "generic" && n.role !== "none"),
    roles: [...new Set(kept.map((n) => n.role))],
  };
}

/** Decode a PNG screenshot of one region by handing the pixels to jsQR. */
async function decodeShot(page, clip) {
  const shot = await page.screenshot({ clip });
  const pixels = await page.evaluate(async (bytes) => {
    const bmp = await createImageBitmap(new Blob([new Uint8Array(bytes)], { type: "image/png" }));
    const c = document.createElement("canvas");
    c.width = bmp.width;
    c.height = bmp.height;
    const ctx = c.getContext("2d");
    ctx.drawImage(bmp, 0, 0);
    const d = ctx.getImageData(0, 0, c.width, c.height).data;
    return { w: c.width, h: c.height, data: Array.from(d) };
  }, Array.from(shot));
  const hit = jsQR(new Uint8ClampedArray(pixels.data), pixels.w, pixels.h);
  return { shotPx: [pixels.w, pixels.h], text: hit?.data ?? null, version: hit?.version ?? null };
}

// ---------------------------------------------------------------- main pass
if (want.includes("main")) {
  const { browser, context } = await launch(1, "dark");
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (m) => {
    if (m.type() === "error" || m.type() === "warning") errors.push(`${m.type()}: ${m.text()}`);
  });
  await page.addInitScript(initScript);

  const t0 = Date.now();
  await page.goto(url, { waitUntil: "load" });
  await page.waitForFunction(() => (window.__zr?.reports ?? 0) > 0, { timeout: 40000 }).catch(() => {});
  await page.waitForFunction(() => window.__s7?.submits > 0, { timeout: 40000 }).catch(() => {});
  report.load.wallMs = Date.now() - t0;
  report.load.paints = await page.evaluate(() =>
    performance.getEntriesByType("paint").map((p) => [p.name, Math.round(p.startTime)]),
  );
  report.load.navigation = await page.evaluate(() => {
    const nav = performance.getEntriesByType("navigation")[0];
    return nav ? { dcl: Math.round(nav.domContentLoadedEventEnd), load: Math.round(nav.loadEventEnd) } : null;
  });
  report.load.firstSubmitMs = await page.evaluate(() => (window.__s7?.firstSubmit ? Math.round(window.__s7.firstSubmit) : null));
  report.gpu = await gpuReport(page);

  report.dom = await page.evaluate(() => ({
    children: [...document.body.children].map((el) => `${el.tagName.toLowerCase()}${el.id ? "#" + el.id : ""}`),
    text: document.body.innerText.trim().slice(0, 200),
    canvases: [...document.querySelectorAll("canvas")].map((c) => ({
      id: c.id || null,
      pixels: [c.width, c.height],
      css: [c.clientWidth, c.clientHeight],
    })),
    textarea: (() => {
      const t = document.querySelector("textarea");
      return t ? { present: true, visible: t.offsetWidth > 0, w: t.clientWidth } : { present: false };
    })(),
    fonts: performance.getEntriesByType("resource").filter((e) => /\.ttf$/.test(e.name)).map((e) => e.name.split("/").pop()),
    resources: performance.getEntriesByType("resource").map((e) => ({ name: e.name.split("/").pop(), bytes: e.encodedBodySize })),
  }));

  // Idle: after the first frame settles, does it keep asking for frames?
  await page.waitForTimeout(1200);
  const before = await page.evaluate(() => ({ ...window.__s7 }));
  await page.waitForTimeout(1000);
  const after = await page.evaluate(() => ({ ...window.__s7 }));
  report.frames.idle = { rafs: after.rafs - before.rafs, submits: after.submits - before.submits };
  report.frames.firstFrame = { rafsToFirstSubmit: before.rafs, firstSubmitMs: before.firstSubmit && Math.round(before.firstSubmit) };

  report.axe = await axeRun(page);
  report.ax = await axTree(page);
  await page.screenshot({ path: join(outDir, "01-welcome.png") });

  // Typing: the name field, including Vietnamese, by keys and by IME composition.
  await clickKey(page, "f-name");
  await page.keyboard.type("Nguyen");
  report.typing = { afterKeys: (await state(page)).name };

  const cdp = await context.newCDPSession(page);
  await cdp.send("Input.imeSetComposition", { text: "Tiếng Vi", selectionStart: 8, selectionEnd: 8 });
  const composing = await state(page);
  await cdp.send("Input.imeSetComposition", { text: "Tiếng Việt", selectionStart: 10, selectionEnd: 10 });
  const midComposition = await state(page);
  await cdp.send("Input.insertText", { text: "Tiếng Việt" });
  const committed = await state(page);
  report.typing.composition = {
    duringFirstComposition: composing.name,
    duringSecondComposition: midComposition.name,
    committed: committed.name,
  };

  // Random ID, then create: the welcome screen's own validation path.
  await clickKey(page, "b-random");
  const random = await state(page);
  report.welcome = { randomRoomId: random.new_room, randomMatchesPolicy: /^[A-Za-z]+-[a-z0-9]{4}[#!@%^&][a-z0-9]{3}$/.test(random.new_room) };
  await page.screenshot({ path: join(outDir, "02-typed.png") });

  await clickKey(page, "b-create");
  await page.waitForFunction(() => window.__zr?.state?.screen === "share", { timeout: 10000 });
  const share = await state(page);
  const qrModel = await page.evaluate(() => window.__zr.qr);
  report.share = {
    room: share.room,
    passcode: share.passcode,
    link: share.link,
    qr: { version: qrModel.version, modules: qrModel.modules, text: qrModel.text, matrixRows: qrModel.matrix.split("/").length },
    rects: Object.keys(await page.evaluate(() => window.__zr.rects)).filter((k) => k.startsWith("share") || k.startsWith("b-")),
  };
  await page.screenshot({ path: join(outDir, "03-share.png") });

  // The QR, twice: the module matrix the model carries (proves the encoder),
  // and the pixels Rune actually composited (proves the whole draw path).
  {
    const rows = qrModel.matrix.split("/");
    const n = rows.length;
    const quiet = 4;
    const px = 6;
    const side = (n + quiet * 2) * px;
    const rgba = new Uint8ClampedArray(side * side * 4).fill(255);
    for (let y = 0; y < n; y++) {
      for (let x = 0; x < n; x++) {
        if (rows[y][x] !== "1") continue;
        for (let dy = 0; dy < px; dy++) {
          for (let dx = 0; dx < px; dx++) {
            const at = (((y + quiet) * px + dy) * side + (x + quiet) * px + dx) * 4;
            rgba[at] = rgba[at + 1] = rgba[at + 2] = 0;
          }
        }
      }
    }
    const decoded = jsQR(rgba, side, side);
    const qrRect = await rect(page, "share-qr");
    const fromPixels = await decodeShot(page, qrRect);
    report.share.qrDecoded = {
      decoder: "jsQR (npm, local install)",
      matrix: {
        width: side,
        text: decoded?.data ?? null,
        matchesLink: decoded?.data === share.link,
      },
      rendered: {
        rect: qrRect,
        ...fromPixels,
        matchesLink: fromPixels.text === share.link,
      },
    };
  }

  // Copy link over the app's own clipboard path.
  await clickKey(page, "b-copy-link");
  await page.waitForTimeout(150);
  report.share.clipboard = await page.evaluate(() => navigator.clipboard.readText().catch((e) => `error: ${e}`));

  // The joined screen, and a DOM <video> aligned to the rectangle Rune computed.
  await clickKey(page, "b-enter");
  await page.waitForFunction(() => window.__zr?.state?.screen === "meeting", { timeout: 10000 });
  await page.evaluate(async () => {
    const stage = document.createElement("canvas");
    stage.width = 640;
    stage.height = 360;
    const ctx = stage.getContext("2d");
    let n = 0;
    const tick = () => {
      n++;
      ctx.fillStyle = "#123";
      ctx.fillRect(0, 0, 640, 360);
      ctx.fillStyle = "#6cf";
      for (let i = 0; i < 24; i++) {
        ctx.fillRect((i * 37 + n * 3) % 640, (i * 53) % 360, 24, 24);
      }
      ctx.fillStyle = "#fff";
      ctx.font = "20px sans-serif";
      ctx.fillText(`frame ${n}`, 16, 32);
      requestAnimationFrame(tick);
    };
    tick();
    const video = document.querySelector("#remote");
    video.srcObject = stage.captureStream(30);
    video.style.display = "block";
    await video.play();
    // The rectangle Rune computed, in CSS pixels of the page.
    window.__wantTile = () => {
      const canvas = document.querySelector("canvas");
      const scale = canvas.width / canvas.clientWidth;
      const [x, y, w, h] = window.__zr.rects["video-tile"];
      return { x: x / scale, y: y / scale, w: w / scale, h: h / scale };
    };
    // A real integration places the overlay when the model changes; this is that step.
    window.__placeVideo = () => {
      const want = window.__wantTile();
      video.style.left = `${want.x}px`;
      video.style.top = `${want.y}px`;
      video.style.width = `${want.w}px`;
      video.style.height = `${want.h}px`;
      return want;
    };
    const drift = (want, got) => ({
      dx: +(got.left - want.x).toFixed(2),
      dy: +(got.top - want.y).toFixed(2),
      dw: +(got.width - want.w).toFixed(2),
      dh: +(got.height - want.h).toFixed(2),
    });
    // The error a one-shot placement would show: overlay untouched, model fresh.
    window.__staleDrift = () => drift(window.__wantTile(), video.getBoundingClientRect());
    // The error after re-driving the overlay from the fresh model.
    window.__alignError = () => drift(window.__placeVideo(), video.getBoundingClientRect());
    window.__placeVideo();
  });
  await page.waitForTimeout(400);

  const sizes = [
    [1280, 800],
    [1024, 700],
    [900, 620],
    [1440, 900],
    [1280, 800],
  ];
  report.hybrid = { samples: [] };
  for (const [width, height] of sizes) {
    await page.setViewportSize({ width, height });
    // Let Rune re-lay out and re-report, but do not touch the overlay.
    await page.waitForTimeout(200);
    const withoutRedrive = await page.evaluate(() => window.__staleDrift());
    const afterRedrive = await page.evaluate(() => window.__alignError());
    report.hybrid.samples.push({ width, height, withoutRedrive, afterRedrive });
  }
  await page.screenshot({ path: join(outDir, "04-meeting-hybrid.png") });
  report.hybrid.videoReady = await page.evaluate(() => {
    const v = document.querySelector("#remote");
    return { readyState: v.readyState, videoWidth: v.videoWidth, paused: v.paused, rect: v.getBoundingClientRect().toJSON() };
  });

  report.errors = errors.slice(0, 12);
  await browser.close();
}

// ------------------------------------------------------------- fragment pass
if (want.includes("fragment")) {
  const { browser, context } = await launch(1, "light");
  const page = await context.newPage();
  await page.addInitScript(initScript);
  const room = "Huddle-Meet#2026";
  const pass = "bảo mật 1";
  await page.goto(`${url}#join=${encodeURIComponent(room)}&passcode=${encodeURIComponent(pass)}`, { waitUntil: "load" });
  await page.waitForFunction(() => (window.__zr?.reports ?? 0) > 0, { timeout: 40000 }).catch(() => {});
  const s = await state(page);
  report.fragment = {
    prefilled: s.prefilled,
    join_room: s.join_room,
    join_pass: s.join_pass,
    expected: { room, pass },
    hashKept: await page.evaluate(() => location.hash),
  };
  await page.screenshot({ path: join(outDir, "05-fragment-prefill.png") });

  // A second DPR: does the canvas and the DOM overlay agree at 2x?
  const dpr2 = await browser.newContext({ viewport: { width: 1100, height: 780 }, deviceScaleFactor: 2, colorScheme: "dark" });
  const page2 = await dpr2.newPage();
  await page2.addInitScript(initScript);
  await page2.goto(url, { waitUntil: "load" });
  await page2.waitForFunction(() => (window.__zr?.reports ?? 0) > 0, { timeout: 40000 }).catch(() => {});
  report.dpr2 = await page2.evaluate(() => {
    const c = document.querySelector("canvas");
    return { dpr: devicePixelRatio, canvas: [c.width, c.height], css: [c.clientWidth, c.clientHeight] };
  });
  await page2.screenshot({ path: join(outDir, "06-dpr2.png") });
  await browser.close();
}

// --------------------------------------------------------- other engines pass
// Firefox and WebKit: verified only if Playwright's own builds are installed.
if (want.includes("engines")) {
for (const [name, engine] of [["firefox", firefox], ["webkit", webkit]]) {
  try {
    report.engines[name] = await within(90_000, name, (async () => {
      const { browser, context } = await launch(1, "dark", engine);
      const page = await context.newPage();
      const errors = [];
      page.on("pageerror", (e) => errors.push(String(e)));
      await page.addInitScript(initScript);
      await page.goto(url, { waitUntil: "load", timeout: 30000 });
      const rendered = await page
        .waitForFunction(() => window.__s7ready === true && (window.__zr?.reports ?? 0) > 0, { timeout: 25000 })
        .then(() => true)
        .catch(() => false);
      const gpu = await gpuReport(page);
      await page.screenshot({ path: join(outDir, `07-${name}.png`) });
      await browser.close();
      return { launch: "ok", rendered, gpu, errors: errors.slice(0, 4) };
    })());
  } catch (error) {
    report.engines[name] = { launch: "failed", error: String(error).split("\n").slice(0, 3).join(" ") };
  }
}
}

await writeFile(join(outDir, "report.json"), JSON.stringify(report, null, 1));
console.log(JSON.stringify(report, null, 1));
// An abandoned engine (bounded by `within`) can still hold a keep-alive socket,
// so do not wait for connections to drain before exiting.
server.closeAllConnections?.();
server.close();
