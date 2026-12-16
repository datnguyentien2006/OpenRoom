// The parity run's record and the document it produces.
//
// The measurements cannot be accumulated in module state: Playwright restarts
// the worker after a failing test, which throws that state away and left the
// report holding only the last screen. So each screen appends its rows to
// `docs/ui/parity/run.json`, and `globalTeardown` renders `docs/ui/parity.md`
// from the whole file — including the screens that passed.

import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DEVIATIONS, MEASUREMENT, SCREENS, VIEWPORTS } from "./roles";
import { UI_INPUT, UI_ROOT } from "../ui-out";

export const OUT = join(UI_ROOT, "parity");
const DOCS = UI_ROOT;
export const RUN = join(OUT, "run.json");
// The regression baseline is a tracked *input*: parity compares today against
// the versioned baseline even when the run's own output is redirected to a
// git-ignored directory.
export const BASELINE = join(UI_INPUT, "parity", "baseline.json");

export type Cause = [string, number];

export type Ratio = {
  screen: string;
  vp: string;
  ratio: number;
  causes: Cause[];
  note?: string;
};

export type Geom = {
  screen: string;
  vp: string;
  block: string;
  pw: number;
  ph: number;
  sw: number;
  sh: number;
  spill: number;
  fits: boolean;
  aspect: boolean;
};

export type Run = {
  ratios: Ratio[];
  geometry: Geom[];
  overflow: Record<string, number>;
  fidelity: Record<string, number>;
};

const EMPTY: Run = { ratios: [], geometry: [], overflow: {}, fidelity: {} };

export function readRun(): Run {
  try {
    return { ...EMPTY, ...(JSON.parse(readFileSync(RUN, "utf8")) as Partial<Run>) };
  } catch {
    return { ...EMPTY };
  }
}

/** Merge one screen's measurements into the run file. */
export function appendRun(patch: Partial<Run>): void {
  mkdirSync(OUT, { recursive: true });
  const run = readRun();
  run.ratios.push(...(patch.ratios ?? []));
  run.geometry.push(...(patch.geometry ?? []));
  Object.assign(run.overflow, patch.overflow ?? {});
  Object.assign(run.fidelity, patch.fidelity ?? {});
  writeFileSync(RUN, `${JSON.stringify(run, null, 2)}\n`);
}

export function clearRun(): void {
  rmSync(RUN, { force: true });
}

const fmt = (n: number): string => (Math.round(n * 10) / 10).toString();
const delta = (proto: number, shell: number): string => {
  const d = Math.round((shell - proto) * 10) / 10;
  return d > 0 ? `+${d}` : `${d}`;
};
const pct = (n: number, digits = 2): string => `${(n * 100).toFixed(digits)}%`;

/** The regression baselines, as pinned by the last `OPENROOM_PARITY_BASELINE=write` run. */
function baselines(): Record<string, number> {
  try {
    return JSON.parse(readFileSync(BASELINE, "utf8")) as Record<string, number>;
  } catch {
    return {};
  }
}

/** Render `docs/ui/parity.md` from the run file. */
export function writeReport(): void {
  const run = readRun();
  const lines: string[] = [];
  const p = (s = "") => lines.push(s);

  p("# Design parity against the four prototypes");
  p();
  p(
    "`npm run parity` (`scripts/e2e.ps1 -Parity` owns the server). Real Chrome via Playwright, " +
      "three viewports — 390x844, 820x1180, 1440x900 — and every screen the prototypes cover. " +
      "This file is written by the run's teardown; the numbers below are from the last one.",
  );
  p();
  p("## What is compared, and with what");
  p();
  p(
    "Each row is a different claim, and they are deliberately not merged. **Fidelity** asks whether " +
      "the product looks like the design. **Regression** asks only whether the pixels moved since " +
      "the last run — it is a tripwire, not a proof, and a screen can pass it while looking nothing " +
      "like the prototype. Style and box checks ask whether a named property has the design's value.",
  );
  p();
  p("| check | what it asserts | what it cannot tell you |");
  p("|---|---|---|");
  p(
    "| design tokens | every mapped custom property resolves to the same value in both documents | " +
      "nothing about layout |",
  );
  p(
    "| computed style | per role (bar, hero, card, field, button, tile, dock…): colour, weight, " +
      "size, radius, padding, border | nothing about what sits where |",
  );
  p(
    "| geometry | width and height of the blocks the design fixes, ±4 px, per block and per " +
      "viewport | nothing about content inside the block |",
  );
  p(
    "| pixel fidelity | the share of viewport pixels that differ from the prototype, against a " +
      "threshold written per screen | *what* differs — the causes column answers that |",
  );
  p(
    "| pixel regression | the same share, against the recorded baseline plus 2 points | whether the " +
      "baseline itself was ever good |",
  );
  p();
  p(
    "Colour and font-weight are exact; lengths allow ±1 px; blocks allow ±4 px. Text is made " +
      "transparent and `img`/`video`/`canvas` are hidden before both captures, so what is left is " +
      "layout: backgrounds, borders, radii, and the boxes they draw.",
  );
  p();

  p("## Breakpoints");
  p();
  p(
    "Each prototype carries **one** media query, not none: 860 px for the welcome, 880 px for the " +
      "dashboard, 900 px for the pre-join and 860 px for the meeting. Every one of them collapses " +
      "the screen's two-column grid to one column and hides a badge. What they do not carry is a " +
      "second breakpoint, so the phone is the same single column as the tablet, just narrower.",
  );
  p();
  p(
    "That is enough to compare widths at 820 and 1440. The table below is the measured overflow — " +
      "the document's `scrollWidth` minus the viewport — and it says how much of the mockup runs " +
      "off the screen at each width.",
  );
  p();
  p("| screen | phone (390) | tablet (820) | desktop (1440) |");
  p("|---|---|---|---|");
  for (const screen of SCREENS) {
    const cells = VIEWPORTS.map((vp) => {
      const o = run.overflow[`${screen.id}.${vp.name}`];
      if (o === undefined) return "—";
      return o > 0 ? `**+${o} px** (heights only)` : "fits";
    });
    p(`| ${screen.id} | ${cells.join(" | ")} |`);
  }
  p();
  p(
    "At a viewport where the prototype's document overflows, that screen's widths are not " +
      "compared — only its heights — because there is no laid-out width to compare against. A " +
      "block whose height follows its width (the 16:9 pre-join well) is skipped on both edges " +
      "there. The geometry table marks each skipped edge.",
  );
  p();

  p("## Block geometry");
  p();
  p(
    "The blocks the design fixes, ±4 px. `—` marks an edge the design does not fix (a card's " +
      "height is its content's) or one the comparison skips because the prototype overflows at " +
      "that viewport.",
  );
  p();
  p("| screen / viewport | block | prototype W×H | shell W×H | compared (shell − prototype) |");
  p("|---|---|---|---|---|");
  for (const g of run.geometry) {
    const parts = MEASUREMENT[g.screen]?.blocks.find((b) => b.id === g.block)?.parts ?? [];
    const compared = parts
      .filter((x) => !(x === "width" && g.spill > 0))
      .filter((x) => !(x === "height" && g.spill > 0 && g.aspect))
      .map((x) => (x === "width" ? `W ${delta(g.pw, g.sw)}` : `H ${delta(g.ph, g.sh)}`))
      .join(", ");
    p(
      `| ${g.screen} / ${g.vp} | ${g.block} | ${fmt(g.pw)}×${fmt(g.ph)} | ${fmt(g.sw)}×${fmt(g.sh)} | ${compared || "—"} |`,
    );
  }
  p();

  p("## Fidelity thresholds");
  p();
  p(
    "Separate from the regression guard, and the number that answers \"does this look like the " +
      "design\". Each threshold is a written decision about that screen, not a fit to the current " +
      "run.",
  );
  p();
  p("| screen | phone | tablet | desktop | measured | why the threshold is where it is |");
  p("|---|---|---|---|---|---|");
  for (const screen of SCREENS) {
    const f = MEASUREMENT[screen.id].fidelity;
    const measured = VIEWPORTS.map((vp) => {
      const v = run.fidelity[`${screen.id}.${vp.name}`];
      return v === undefined ? "—" : `${v.toFixed(2)}%`;
    }).join(" / ");
    p(
      `| ${screen.id} | ${f.max.phone}% | ${f.max.tablet}% | ${f.max.desktop}% | ${measured} | ${f.reason} |`,
    );
  }
  p();

  p("## Measured drift");
  p();
  p(
    "Every screen at every viewport, with the baseline the regression guard pins. The causes are " +
      "the largest groups of differing 16 px cells, named as *prototype element ↔ shell element*: a " +
      "bare percentage is a number, and \"the 18 px between the mockup's card padding and ours\" is " +
      "a cause.",
  );
  p();
  p("| screen | viewport | differs | baseline (regression) | causes, largest first |");
  p("|---|---|---|---|---|");
  const base = baselines();
  for (const r of run.ratios) {
    const b = base[`${r.screen}.${r.vp}`];
    const causes = r.causes.length
      ? r.causes
          .slice(0, 3)
          .map(([k, n]) => `${k} (${n} px)`)
          .join("; ")
      : (r.note ?? "spread thin — no 16 px cell dominates");
    p(`| ${r.screen} | ${r.vp} | ${pct(r.ratio)} | ${b === undefined ? "—" : pct(b)} | ${causes} |`);
  }
  p();

  p("## Masked regions");
  p();
  p(
    "Masked means the element is hidden in *both* images before comparison, so its pixels count " +
      "neither for nor against the screen. Nothing is masked because it happens to differ: each " +
      "row is a region whose content is deliberately not the mockup's, and the rows that matter " +
      "are still compared as geometry or as named roles above.",
  );
  p();
  p(
    "Masking a claim changes little, because text is transparent in both captures: hiding the " +
      "meeting's `.status-pill` moved that screen by 0.04 points, so what the diff was charging " +
      "for was the pill's chrome, not its wording. The pill is masked because it is a claim the " +
      "product may not draw, not because it was expensive.",
  );
  p();
  p("| screen | region | why it is not compared here |");
  p("|---|---|---|");
  for (const screen of SCREENS) {
    for (const m of MEASUREMENT[screen.id].masks) {
      p(`| ${screen.id} | \`${m.proto ?? m.shell}\` | ${m.reason} |`);
    }
  }
  p();

  p("## Declared deviations");
  p();
  if (DEVIATIONS.length === 0) {
    p(
      "**None of the measured properties deviates.** Every difference that lands on a measured " +
        "property was closed in the port rather than declared.",
    );
  } else {
    p("| screen | viewport | role | property | prototype | shell | why |");
    p("|---|---|---|---|---|---|---|");
    for (const d of DEVIATIONS) {
      p(
        `| ${d.screen} | ${d.vp ?? "all"} | ${d.role} | \`${d.prop}\` | \`${d.proto}\` | \`${d.shell}\` | ${d.reason} |`,
      );
    }
  }
  p();

  p("## Not compared, and why");
  p();
  p(
    "Visible differences the gate does not measure because there is no shared role to measure. " +
      "Each is intended:",
  );
  p();
  p("| difference | why it is intended |");
  p("|---|---|");
  const notCompared: Array<[string, string]> = [
    [
      "copy and language",
      "the prototypes are Vietnamese; the product ships English and a Vietnamese catalogue, and parity runs in English",
    ],
    [
      "the two prototype-only checkboxes on the welcome cards (\"P2P/E2EE\", \"mute on entry\")",
      "the first is a security claim the server cannot back (there is no P2P path); the second is a control the room sets, not the portal",
    ],
    [
      "the prototype footer (links to the four mockups) and its \"P2P CORE\" / \"E2EE\" badges",
      "navigational chrome of the mockups themselves (the badge is masked in the bar); neither is a product claim",
    ],
    [
      "the welcome card icons and the per-card icon column",
      "the shell's cards are a form, not a poster; the icon column held no information the labels do not",
    ],
    [
      "the pre-join's VU meter and room badge",
      "the meter is a mockup animation and the badge repeats the room line the same card already prints; the shell spends that space on the real device lists",
    ],
    [
      "the meeting's non-speaking tiles use `--border`, not white",
      "four white frames read as four active speakers; only the speaker gets the white ring",
    ],
    [
      "the meeting tile's height below 640 px",
      "the cap and the square are the design's; the row height is the viewport's",
    ],
    [
      "the meeting clock's value",
      "elapsed time is real and comes from the server; the prototype prints a fixed sample. The clock's role (face, size, colour, tracking, box) is compared; the digits are not",
    ],
    [
      "the \"ends in\" beside the meeting clock",
      "the mockup's plan has no deadline; the product draws the plan's real end time there. The elapsed clock alone is the design's element",
    ],
    [
      "the QR canvas",
      "its payload is the invite link, which differs on every run; it is hidden in the pixel diff",
    ],
    [
      "the meeting bar's room-code chip",
      "the mockup wraps the code in a bordered chip with a QR button; the product prints it as bare mono (`docs/ui/design.md`) and puts the QR on the share screen. The code's own role row compares face, weight, colour and radius; the chip's border and icon have no counterpart, and their pixels are counted against the screen rather than waived",
    ],
    [
      "the meeting bar's right-hand buttons",
      "the mockup's three labelled buttons (QR, participants, more) are two icon buttons in the product's bar — layout and copy link — with invite, people and leave in the dock. The labels, the sizes and the count differ by that split, and the pixels are counted against the screen rather than waived",
    ],
  ];
  for (const [a, b] of notCompared) p(`| ${a} | ${b} |`);
  p();

  p("## What this does not prove");
  p();
  p(
    "- **Not pixel equality.** The prototypes are a different document with different copy. The " +
      "fidelity threshold is the claim; the percentages above are its measurement.",
  );
  p(
    "- **Not dark-theme parity for screens 1–3.** Those prototypes are drawn light only, so dark is " +
      "covered by the axe sweep and the screenshot set (`docs/ui/a11y.md`, `docs/ui/index.md`) " +
      "rather than compared against a document that has no dark state.",
  );
  p(
    "- **Not behaviour.** Every control's behaviour is proved by the functional suite " +
      "(`web/e2e/*.spec.ts`), not here.",
  );
  p();
  p(
    "Raw captures and diff images: `docs/ui/parity/` — `<screen>.<viewport>.prototype.png`, " +
      "`.shell.png` and `.diff.png` (the diff image is a mask: red where the pixels differ).",
  );
  p();

  writeFileSync(join(DOCS, "parity.md"), `${lines.join("\n")}\n`);
}

/** `globalTeardown`: pin the baseline if asked, then render the document. */
export default async function teardown(): Promise<void> {
  const run = readRun();
  // The regression baseline is the same measurement the fidelity table prints,
  // so it is written here rather than tracked in the spec.
  if (process.env.OPENROOM_PARITY_BASELINE === "write") {
    const out: Record<string, number> = {};
    for (const r of run.ratios) out[`${r.screen}.${r.vp}`] = Number(r.ratio.toFixed(6));
    writeFileSync(BASELINE, `${JSON.stringify(out, null, 2)}\n`);
  }
  writeReport();
}