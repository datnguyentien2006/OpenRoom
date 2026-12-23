// Design parity: the four supplied prototypes against the shipped shell.
//
// Three separate things are asserted, and they answer different questions:
//
//   1. fidelity          how far the product's pixels are from the prototype's,
//                        against a threshold written down per screen with a
//                        reason. This is the claim "this screen looks like that
//                        design".
//   2. regression guard  today's drift, pinned. This is *not* a fidelity claim:
//                        it only stops a future change from making things worse
//                        without anyone noticing.
//   3. style and box     per role: colour, size, weight, radius, padding,
//                        border, and the boxes that come from the design.
//
// Regions that cannot be compared — the mockups' own footer, a real camera feed
// where the prototype draws a placeholder — are masked in both images and
// listed in docs/ui/parity.md with the reason. Nothing else is masked.
//
// Run: npm run parity   (needs a live openroomd; scripts/e2e.ps1 -Parity owns it)

import { expect, test, type Page } from "@playwright/test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PNG } from "pngjs";
import pixelmatch from "pixelmatch";
import {
  BOX_TOLERANCE,
  DEVIATIONS,
  MEASUREMENT,
  SCREENS,
  STYLE_TOLERANCE,
  VIEWPORTS,
  type Block,
  type Role,
} from "./roles";
import { prepare } from "./states";
import { appendRun, BASELINE, OUT } from "./report";
import { UI_INPUT } from "../ui-out";

const PROTO_DIR = join(UI_INPUT, "prototype");
const WRITE_BASELINE = process.env.OPENROOM_PARITY_BASELINE === "write";
/** A run may drift by this much and still be the same build; more is a change. */
const PIXEL_SLACK = 0.02;
/** Attribution grid, in CSS px. */
const CELL = 16;
/** A cell counts as a cause when this share of it differs. */
const CELL_SHARE = 0.3;

const SUPPRESS = `
  *, *::before, *::after {
    color: transparent !important;
    -webkit-text-fill-color: transparent !important;
    text-shadow: none !important;
    caret-color: transparent !important;
  }
  img, video, canvas { visibility: hidden !important; }
`;

type RoleSample = { box: Record<string, number>; style: Record<string, string> };
type Measured = { roles: Record<string, RoleSample | null>; tokens: Record<string, string> };
type Rect = { label: string; x: number; y: number; w: number; h: number };
type Size = { w: number; h: number; right: number };
type Cause = [string, number];

/** Read the mapped roles and tokens from whichever document is loaded. */
async function read(page: Page, roles: Role[], selectorOf: (r: Role) => string, tokens: string[]): Promise<Measured> {
  return page.evaluate(
    ({ items, selectors, tokenNames }) => {
      const out: Record<string, { box: Record<string, number>; style: Record<string, string> } | null> = {};
      for (const [id, props] of items) {
        const el = document.querySelector(selectors[id]);
        if (!el) {
          out[id] = null;
          continue;
        }
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const style: Record<string, string> = {};
        for (const p of props) style[p] = cs.getPropertyValue(p);
        out[id] = { box: { width: r.width, height: r.height }, style };
      }
      const root = getComputedStyle(document.documentElement);
      const tok: Record<string, string> = {};
      for (const name of tokenNames) tok[name] = root.getPropertyValue(name).trim();
      return { roles: out, tokens: tok };
    },
    {
      items: roles.map((r) => [r.id, r.props] as [string, string[]]),
      selectors: Object.fromEntries(roles.map((r) => [r.id, selectorOf(r)])),
      tokenNames: tokens,
    },
  );
}

/** The size of the blocks whose box is part of the design. */
async function boxes(page: Page, blocks: Block[], side: "proto" | "shell"): Promise<(Size | null)[]> {
  return page.evaluate(
    (selectors) =>
      selectors.map((s) => {
        const el = document.querySelector(s);
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1) };
      }),
    blocks.map((b) => (side === "proto" ? b.proto : b.shell)),
  );
}

/** How far the document is wider than the viewport, in px. */
async function overflow(page: Page): Promise<number> {
  return page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
}

/**
 * Every visible element, by a short label, with its box.
 *
 * Used to say *what* the differing pixels belong to: a bare percentage is a
 * number, and "the 18 px between the prototype's card padding and ours" is a
 * cause. The deepest containing rect wins, so a diff inside a field is
 * attributed to the field rather than to the page.
 */
async function labelledRects(page: Page): Promise<Rect[]> {
  return page.evaluate(() => {
    const out: { label: string; x: number; y: number; w: number; h: number }[] = [];
    for (const el of Array.from(document.querySelectorAll("body *"))) {
      const r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) continue;
      if (r.bottom < 0 || r.top > window.innerHeight) continue;
      const tag = el.tagName.toLowerCase();
      const cls =
        typeof el.className === "string" ? (el.className.split(/\s+/).filter(Boolean)[0] ?? "") : "";
      out.push({
        label: `${tag}${el.id ? `#${el.id}` : ""}${cls ? `.${cls}` : ""}`,
        x: r.left,
        y: r.top,
        w: r.width,
        h: r.height,
      });
    }
    return out;
  });
}

function deepest(rects: Rect[], x: number, y: number): string {
  let best: Rect | null = null;
  for (const r of rects) {
    if (x < r.x || x > r.x + r.w || y < r.y || y > r.y + r.h) continue;
    if (!best || r.w * r.h < best.w * best.h) best = r;
  }
  return best ? best.label : "(background)";
}

/** Group the differing pixels into 16 px cells and name the pair they sit in. */
function attribute(diff: Uint8Array, w: number, h: number, proto: Rect[], shell: Rect[]): Cause[] {
  const counts = new Map<string, number>();
  for (let y = 0; y < h; y += CELL) {
    for (let x = 0; x < w; x += CELL) {
      let differs = 0;
      let total = 0;
      for (let dy = 0; dy < CELL && y + dy < h; dy++) {
        for (let dx = 0; dx < CELL && x + dx < w; dx++) {
          total++;
          if (diff[((y + dy) * w + (x + dx)) * 4 + 3] > 200) differs++;
        }
      }
      if (total === 0 || differs / total < CELL_SHARE) continue;
      const key = `${deepest(proto, x + CELL / 2, y + CELL / 2)} ↔ ${deepest(shell, x + CELL / 2, y + CELL / 2)}`;
      counts.set(key, (counts.get(key) ?? 0) + differs);
    }
  }
  return [...counts.entries()].sort((p, q) => q[1] - p[1]).slice(0, 8);
}

const norm = (v: string): string => v.trim().replace(/\s+/g, " ");

/** One decimal is enough for a box: the tolerance is 4 px. */
const fmt = (n: number): string => (Math.round(n * 10) / 10).toString();
/** `+3.2` / `-1.5` / `0` — the shell minus the prototype. */
const fmtDelta = (proto: number, shell: number): string => {
  const d = Math.round((shell - proto) * 10) / 10;
  return d > 0 ? `+${d}` : `${d}`;
};

/** Custom properties come back as authored ("0.85") or as serialised (".85"). */
const canon = (v: string): string =>
  v.toLowerCase().replace(/\s+/g, "").replace(/(^|[^\d])0\.(\d)/g, "$1.$2");
const isColour = (v: string): boolean => /^(rgb|rgba|color)\(/.test(v) || v.startsWith("#");

function sameStyle(prop: string, proto: string, shell: string): boolean {
  const a = norm(proto).toLowerCase();
  const b = norm(shell).toLowerCase();
  if (a === b) return true;
  if (isColour(a) || isColour(b)) return false;
  const na = Number.parseFloat(a);
  const nb = Number.parseFloat(b);
  if (Number.isFinite(na) && Number.isFinite(nb) && a.endsWith("px") && b.endsWith("px")) {
    return Math.abs(na - nb) <= STYLE_TOLERANCE;
  }
  return false;
}

function deviation(screen: string, role: string, prop: string, vp?: string) {
  return DEVIATIONS.find(
    (d) =>
      d.screen === screen &&
      d.role === role &&
      d.prop === prop &&
      (d.vp === undefined || d.vp === vp),
  );
}

/** One mismatch, rendered so a failure reads as a table row. */
function row(screen: string, vp: string, role: string, prop: string, proto: string, shell: string): string {
  return `${screen}/${vp} ${role}.${prop}: prototype ${proto}, shell ${shell}`;
}

type Ratio = {
  screen: string;
  vp: string;
  ratio: number;
  causes: Cause[];
  note?: string;
};
type Row = {
  tag: string;
  block: string;
  pw: number;
  ph: number;
  sw: number;
  sh: number;
  spill: number;
  fits: boolean;
  aspect: boolean;
};

async function suppressedShot(page: Page, path: string, hide: string[]): Promise<void> {
  // A click in `prepare` may have scrolled the page (a phone has the controls
  // below the fold). The prototypes are captured at the top of the document, so
  // comparing anything else would measure the scroll position, not the layout.
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.addStyleTag({ content: SUPPRESS });
  if (hide.length) {
    await page.addStyleTag({ content: hide.map((s) => `${s} { visibility: hidden !important; }`).join("\n") });
  }
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(120);
  await page.screenshot({ path, animations: "disabled", fullPage: false });
}

function compare(
  screen: string,
  vp: string,
  protoPng: string,
  shellPng: string,
  diffPng: string,
  protoRects: Rect[],
  shellRects: Rect[],
): Ratio {
  const a = PNG.sync.read(readFileSync(protoPng));
  const b = PNG.sync.read(readFileSync(shellPng));
  if (a.width !== b.width || a.height !== b.height) {
    return {
      screen,
      vp,
      ratio: 1,
      causes: [],
      note: `size differs: ${a.width}x${a.height} vs ${b.width}x${b.height}`,
    };
  }
  const diff = new PNG({ width: a.width, height: a.height });
  // `diffMask` makes unchanged pixels transparent, so the saved diff is the
  // differing pixels alone and every count below reads the same channel.
  const n = pixelmatch(a.data, b.data, diff.data, a.width, a.height, {
    threshold: 0.1,
    diffMask: true,
  });
  writeFileSync(diffPng, PNG.sync.write(diff));
  return {
    screen,
    vp,
    ratio: n / (a.width * a.height),
    causes: attribute(diff.data, a.width, a.height, protoRects, shellRects),
  };
}

function readOrNull(path: string): string | null {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return null;
  }
}

function baseline(): Record<string, number> {
  const text = readOrNull(BASELINE);
  return text ? (JSON.parse(text) as Record<string, number>) : {};
}

for (const screen of SCREENS) {
  test(`${screen.id}: ${screen.title}`, async ({ browser }) => {
    test.setTimeout(420_000);
    const failures: string[] = [];
    const measure = MEASUREMENT[screen.id];
    // Drained into the run file after each viewport, so a crash in a later one
    // does not take this viewport's measurements with it.
    const ratios: Ratio[] = [];
    const geometry: Row[] = [];

    for (const vp of VIEWPORTS) {
      const tag = `${screen.id}.${vp.name}`;
      const protoPage = await browser.newPage({
        viewport: { width: vp.width, height: vp.height },
        deviceScaleFactor: 1,
        colorScheme: screen.theme,
      });
      let prepared: Awaited<ReturnType<typeof prepare>> | null = null;
      try {
        await protoPage.goto(`file:///${join(PROTO_DIR, screen.proto).replace(/\\/g, "/")}`);
        await protoPage.evaluate(() => document.fonts.ready);
        await protoPage.waitForTimeout(250);

        prepared = await prepare(browser, vp, screen.id);

        const proto = await read(protoPage, screen.roles, (r) => r.proto, screen.tokens.map(([p]) => p));
        const shell = await read(prepared.page, screen.roles, (r) => r.shell, screen.tokens.map(([, s]) => s));

        // -- tokens ------------------------------------------------------
        for (const [pt, st] of screen.tokens) {
          const pv = proto.tokens[pt] ?? "";
          const sv = shell.tokens[st] ?? "";
          if (!pv || !sv) {
            failures.push(row(screen.id, vp.name, "token", `${pt}->${st}`, JSON.stringify(pv), JSON.stringify(sv)));
          } else if (canon(pv) !== canon(sv)) {
            failures.push(row(screen.id, vp.name, "token", `${pt}->${st}`, pv, sv));
          }
        }

        // -- roles -------------------------------------------------------
        for (const role of screen.roles) {
          const p = proto.roles[role.id];
          const s = shell.roles[role.id];
          if (!p || !s) {
            failures.push(
              row(
                screen.id,
                vp.name,
                role.id,
                "selector",
                p ? `found (${role.proto})` : `missing (${role.proto})`,
                s ? `found (${role.shell})` : `missing (${role.shell})`,
              ),
            );
            continue;
          }

          const check = (prop: string, pv: string, sv: string, ok: boolean) => {
            if (ok) return;
            const dev = deviation(screen.id, role.id, prop, vp.name);
            if (dev && norm(pv) === norm(dev.proto) && norm(sv) === norm(dev.shell)) return;
            const stale = dev ? ` (declared deviation is stale: was ${dev.proto} / ${dev.shell})` : "";
            failures.push(row(screen.id, vp.name, role.id, prop, pv, sv) + stale);
          };

          for (const prop of role.props) {
            const pv = p.style[prop] ?? "";
            const sv = s.style[prop] ?? "";
            check(prop, pv, sv, sameStyle(prop, pv, sv));
          }

          for (const part of role.box ?? []) {
            const pv = String(p.box[part]);
            const sv = String(s.box[part]);
            check(`box.${part}`, pv, sv, Math.abs(Number(pv) - Number(sv)) <= BOX_TOLERANCE);
          }
        }

        // -- widths of the blocks that come from the design ---------------
        // A prototype that is wider than its viewport is laid out to a width
        // the design does not have, so only its heights mean anything there.
        const spill = await overflow(protoPage);
        const protoBoxes = await boxes(protoPage, measure.blocks, "proto");
        const shellBoxes = await boxes(prepared.page, measure.blocks, "shell");
        measure.blocks.forEach((block, i) => {
          const p = protoBoxes[i];
          const s = shellBoxes[i];
          if (!p || !s) {
            failures.push(row(screen.id, vp.name, `block.${block.id}`, "selector", String(!!p), String(!!s)));
            return;
          }
          // A block that runs past the viewport is outside the design: the
          // mockup has no rule to shrink it, so its width measures the missing
          // breakpoint, not the layout. Its height still means something.
          const widthComparable = spill === 0 && block.parts.includes("width");
          if (widthComparable && Math.abs(p.w - s.w) > BOX_TOLERANCE) {
            const dev = deviation(screen.id, `block.${block.id}`, "box.width", vp.name);
            // Both sides pinned: a stale shell value is a real drift too.
            const declared =
              dev &&
              Math.abs(Number.parseFloat(dev.proto) - p.w) < 0.5 &&
              Math.abs(Number.parseFloat(dev.shell) - s.w) <= BOX_TOLERANCE;
            if (!declared) {
              failures.push(row(screen.id, vp.name, `block.${block.id}`, "box.width", `${p.w}px`, `${s.w}px`));
            }
          }
          // A box whose height is its width's is not comparable either, for the
          // same reason: both edges describe a width the design never had.
          const heightComparable = block.parts.includes("height") && !(spill > 0 && block.aspect);
          if (heightComparable && Math.abs(p.h - s.h) > BOX_TOLERANCE) {
            // Same rule as the width above: a declared deviation that still
            // pins BOTH sides silences the row; a stale one does not.
            const dev = deviation(screen.id, `block.${block.id}`, "box.height", vp.name);
            const declared =
              dev &&
              Math.abs(Number.parseFloat(dev.proto) - p.h) < 0.5 &&
              Math.abs(Number.parseFloat(dev.shell) - s.h) <= BOX_TOLERANCE;
            if (!declared) {
              failures.push(row(screen.id, vp.name, `block.${block.id}`, "box.height", `${p.h}px`, `${s.h}px`));
            }
          }
          geometry.push({
            screen: screen.id,
            vp: vp.name,
            block: block.id,
            pw: p.w,
            ph: p.h,
            sw: s.w,
            sh: s.h,
            spill,
            fits: p.right <= vp.width + 0.5,
            aspect: block.aspect === true,
          });
        });

        // -- pixels ------------------------------------------------------
        const protoPng = join(OUT, `${tag}.prototype.png`);
        const shellPng = join(OUT, `${tag}.shell.png`);
        const diffPng = join(OUT, `${tag}.diff.png`);
        const protoRects = await labelledRects(protoPage);
        const shellRects = await labelledRects(prepared.page);
        const hideProto = measure.masks.flatMap((m) => (m.proto ? [m.proto] : []));
        const hideShell = measure.masks.flatMap((m) => (m.shell ? [m.shell] : []));
        await suppressedShot(protoPage, protoPng, hideProto);
        await suppressedShot(prepared.page, shellPng, hideShell);
        const ratio = compare(screen.id, vp.name, protoPng, shellPng, diffPng, protoRects, shellRects);
        ratios.push(ratio);

        const pct = ratio.ratio * 100;

        // The fidelity claim. This one is about the product looking like the
        // design, so it is a per-screen number and it does not move with a
        // baseline.
        const allowed = measure.fidelity.max[vp.name];
        if (pct > allowed) {
          failures.push(
            `${tag} fidelity: ${pct.toFixed(2)}% of the viewport differs, threshold ${allowed}% ` +
              `— ${ratio.causes[0]?.[0] ?? "no attributed cause"}`,
          );
        }
        if (!WRITE_BASELINE) {
          const base = baseline()[tag];
          if (base === undefined) {
            failures.push(`${tag} regression: no baseline entry (run with OPENROOM_PARITY_BASELINE=write)`);
          } else if (ratio.ratio > base + PIXEL_SLACK) {
            failures.push(
              `${tag} regression: ${pct.toFixed(2)}% differs, baseline ${(base * 100).toFixed(2)}% ` +
                `(allowance ${(PIXEL_SLACK * 100).toFixed(0)} points)`,
            );
          }
        }

        // Hand this viewport's rows to the run file now: the worker is
        // restarted after a failing test, and that would otherwise drop them.
        appendRun({
          ratios: ratios.splice(0),
          geometry: geometry.splice(0),
          overflow: { [tag]: spill },
          fidelity: { [tag]: pct },
        });
      } finally {
        await prepared?.close();
        await protoPage.close();
      }
    }

    expect(failures, `parity mismatches (${failures.length}):\n${failures.join("\n")}`).toEqual([]);
  });
}
