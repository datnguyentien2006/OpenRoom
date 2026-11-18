// Design parity: the four supplied prototypes against the shipped shell.
//
// What this gate is: a per-role comparison of computed style and box, a token
// comparison, and a text-suppressed pixel diff recorded as a drift baseline.
// What it is not: a proof that the screens look the same. The prototypes are
// Vietnamese mockups with controls the product does not ship, so the copy and
// the control set differ by design — those differences are listed in
// docs/ui/parity.md and, where they touch a measured property, in
// `roles.ts`'s DEVIATIONS with the value on each side.
//
// Run: npm run parity   (needs a live zoomd; scripts/e2e.ps1 -Parity owns it)

import { expect, test, type Page } from "@playwright/test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { PNG } from "pngjs";
import pixelmatch from "pixelmatch";
import {
  BOX_TOLERANCE,
  DEVIATIONS,
  SCREENS,
  STYLE_TOLERANCE,
  VIEWPORTS,
  type Role,
  type Screen,
} from "./roles";
import { prepare } from "./states";

const OUT = resolve(process.cwd(), "../docs/ui/parity");
const DOCS = resolve(process.cwd(), "../docs/ui");
const PROTO_DIR = resolve(process.cwd(), "../docs/ui/prototype");
const BASELINE = join(OUT, "baseline.json");
const WRITE_BASELINE = process.env.ZR_PARITY_BASELINE === "write";
/** A run may drift by this much and still be the same build; more is a change. */
const PIXEL_SLACK = 0.02;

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

const norm = (v: string): string => v.trim().replace(/\s+/g, " ");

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

function deviation(screen: string, role: string, prop: string) {
  return DEVIATIONS.find((d) => d.screen === screen && d.role === role && d.prop === prop);
}

/** One mismatch, rendered so a failure reads as a table row. */
function row(screen: string, vp: string, role: string, prop: string, proto: string, shell: string): string {
  return `${screen}/${vp} ${role}.${prop}: prototype ${proto}, shell ${shell}`;
}

type Ratio = { screen: string; vp: string; ratio: number; note?: string };
const ratios: Ratio[] = [];

async function suppressedShot(page: Page, path: string): Promise<void> {
  await page.addStyleTag({ content: SUPPRESS });
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(120);
  await page.screenshot({ path, animations: "disabled", fullPage: false });
}

function compare(screen: string, vp: string, protoPng: string, shellPng: string, diffPng: string): Ratio {
  const a = PNG.sync.read(readFileSync(protoPng));
  const b = PNG.sync.read(readFileSync(shellPng));
  if (a.width !== b.width || a.height !== b.height) {
    return { screen, vp, ratio: 1, note: `size differs: ${a.width}x${a.height} vs ${b.width}x${b.height}` };
  }
  const diff = new PNG({ width: a.width, height: a.height });
  const n = pixelmatch(a.data, b.data, diff.data, a.width, a.height, { threshold: 0.1 });
  writeFileSync(diffPng, PNG.sync.write(diff));
  return { screen, vp, ratio: n / (a.width * a.height) };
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

test.beforeAll(() => {
  mkdirSync(OUT, { recursive: true });
});

for (const screen of SCREENS) {
  test(`${screen.id}: ${screen.title}`, async ({ browser }) => {
    test.setTimeout(420_000);
    const failures: string[] = [];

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
            const dev = deviation(screen.id, role.id, prop);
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

        // -- pixels ------------------------------------------------------
        const protoPng = join(OUT, `${tag}.prototype.png`);
        const shellPng = join(OUT, `${tag}.shell.png`);
        const diffPng = join(OUT, `${tag}.diff.png`);
        await suppressedShot(protoPage, protoPng);
        await suppressedShot(prepared.page, shellPng);
        const ratio = compare(screen.id, vp.name, protoPng, shellPng, diffPng);
        ratios.push(ratio);
        if (!WRITE_BASELINE) {
          const base = baseline()[tag];
          if (base === undefined) {
            failures.push(`${tag} pixel: no baseline entry (run with ZR_PARITY_BASELINE=write)`);
          } else if (ratio.ratio > base + PIXEL_SLACK) {
            failures.push(
              `${tag} pixel: ${(ratio.ratio * 100).toFixed(2)}% differs, baseline ${(base * 100).toFixed(2)}%`,
            );
          }
        }
      } finally {
        await prepared?.close();
        await protoPage.close();
      }
    }

    expect(failures, `parity mismatches (${failures.length}):\n${failures.join("\n")}`).toEqual([]);
  });
}

test.afterAll(() => {
  mkdirSync(OUT, { recursive: true });

  if (WRITE_BASELINE) {
    const out: Record<string, number> = {};
    for (const r of ratios) out[`${r.screen}.${r.vp}`] = Number(r.ratio.toFixed(6));
    writeFileSync(BASELINE, `${JSON.stringify(out, null, 2)}\n`);
  }

  const lines: string[] = [];
  lines.push("# Design parity against the four prototypes");
  lines.push("");
  lines.push(
    "`npm run parity` (`scripts/e2e.ps1 -Parity` owns the server). Real Chrome via Playwright, " +
      "three viewports — 390x844, 820x1180, 1440x900 — and every screen the prototypes cover.",
  );
  lines.push("");
  lines.push(
    "The prototypes are standalone Vietnamese mockups: different copy, a different DOM, and " +
      "controls the product does not ship. A whole-page diff would therefore measure the " +
      "translation, not the design, so the gate compares four things that are meant to be " +
      "identical and records the rest:",
  );
  lines.push("");
  lines.push("| check | what it asserts |");
  lines.push("|---|---|");
  lines.push("| design tokens | each mapped token resolves to the same value in the prototype and the shell |");
  lines.push(
    "| computed style | per role (top bar, hero, card, field, button, tile, dock…): colour, size, weight, radius, padding, border |",
  );
  lines.push("| geometry | the height of the roles whose box is the design (bars, inputs, buttons), ±4 px |");
  lines.push(
    "| pixel diff | both pages with text and media suppressed, compared with pixelmatch; the ratio is recorded below and asserted against `parity/baseline.json` |",
  );
  lines.push("");
  lines.push("Colour and font-weight are exact; lengths allow ±1 px; boxes allow ±4 px.");
  lines.push("");
  lines.push(
    "Boxes are compared by height only. The prototypes have no responsive layout — at 390 px " +
      "they still lay out their 759.86 px dashboard column and 418 px pre-join tracks and " +
      "overflow the viewport — so a width comparison would measure the mockups' missing " +
      "breakpoints rather than the design.",
  );
  lines.push("");
  lines.push("## Declared deviations");
  lines.push("");
  if (DEVIATIONS.length === 0) {
    lines.push(
      "**None of the measured properties deviates.** Every difference between a prototype and " +
        "the shell that lands on a measured property was closed in the port rather than declared.",
    );
  } else {
    lines.push("| screen | role | property | prototype | shell | why |");
    lines.push("|---|---|---|---|---|---|");
    for (const d of DEVIATIONS) {
      lines.push(`| ${d.screen} | ${d.role} | \`${d.prop}\` | \`${d.proto}\` | \`${d.shell}\` | ${d.reason} |`);
    }
  }
  lines.push("");
  lines.push("## Not compared, and why");
  lines.push("");
  lines.push(
    "These are visible differences the gate does not measure because there is no shared role to " +
      "measure. Each is intended:",
  );
  lines.push("");
  lines.push("| difference | why it is intended |");
  lines.push("|---|---|");
  lines.push(
    "| copy and language | the prototypes are Vietnamese; the product ships English and a Vietnamese catalogue, and parity runs in English |",
  );
  lines.push(
    "| the two prototype-only checkboxes on the welcome cards (\"P2P/E2EE\", \"mute on entry\") | the first is a security claim the server cannot back; `mute_mode` exists but is not surfaced on this screen yet |",
  );
  lines.push(
    "| the prototype footer (links to the four mockups) and its \"P2P CORE\" / \"E2EE\" badges | navigational chrome of the mockups themselves, and claims the product does not make |",
  );
  lines.push(
    "| the welcome card icons and the per-card icon column | the shell's cards are a form, not a poster; the icon column held no information the labels do not |",
  );
  lines.push(
    "| the room dashboard's device selects, and the meeting's timer / chat panel / QR modal | those surfaces are either not wired or live in the overflow, which ships them disabled and labelled (see `controls.spec.ts`) |",
  );
  lines.push(
    "| the pre-join's VU meter and room badge | the meter is a mockup animation and the badge repeats the room line the same card already prints; the shell spends that space on the real device lists |",
  );
  lines.push(
    "| the meeting's non-speaking tiles use `--border`, not white | four white frames read as four active speakers; only the speaker gets the white ring |",
  );
  lines.push(
    "| the QR canvas | its payload is the invite link, which is different on every run; it is hidden in the pixel diff |",
  );
  lines.push("");
  lines.push("## Pixel diff");
  lines.push("");
  lines.push(
    "Text and media are hidden before the capture, so what remains is the layout: backgrounds, " +
      "borders, radii, and the boxes they draw. The percentage is **not** a similarity score — it " +
      "counts structural drift between two documents with different content. It is asserted " +
      `against \`parity/baseline.json\` with ${(PIXEL_SLACK * 100).toFixed(0)} percentage points of ` +
      "slack so a future change to the stylesheet fails the gate instead of passing unnoticed.",
  );
  lines.push("");
  lines.push("| screen | viewport | mismatched pixels |");
  lines.push("|---|---|---|");
  for (const r of ratios) {
    lines.push(`| ${r.screen} | ${r.vp} | ${(r.ratio * 100).toFixed(2)}%${r.note ? ` — ${r.note}` : ""} |`);
  }
  lines.push("");
  lines.push("## What this does not prove");
  lines.push("");
  lines.push(
    "- **Not pixel equality.** The prototypes are a different document with different copy; the " +
      "pixel row above is a drift detector, and the style and box rows are the parity claim.",
  );
  lines.push(
    "- **Not dark-theme parity for screens 1–3.** Those prototypes are drawn light only, so dark is " +
      "covered by the axe sweep and the screenshot set (`docs/ui/a11y.md`, `docs/ui/index.md`) " +
      "rather than compared against a document that has no dark state.",
  );
  lines.push(
    "- **Not behaviour.** Every control's behaviour is proved by the functional suite " +
      "(`web/e2e/*.spec.ts`), not here.",
  );
  lines.push("");
  lines.push(
    "Raw captures and diff images: `docs/ui/parity/` — `<screen>.<viewport>.prototype.png`, `.shell.png` and `.diff.png`.",
  );
  lines.push("");

  writeFileSync(join(DOCS, "parity.md"), `${lines.join("\n")}\n`);
});