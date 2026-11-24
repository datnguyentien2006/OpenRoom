// Accessibility audit: axe-core on every screen and state, every viewport and
// theme. Writes docs/ui/a11y.md. This is a report, not a gate: it never fails
// the run, so a regression shows up as a longer list, not a red job.

import { test } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { THEMES, VIEWPORTS, walk } from "./walk";
import { UI_ROOT } from "../ui-out";

const DOCS = UI_ROOT;
const axeVersion = (
  JSON.parse(readFileSync(resolve(process.cwd(), "node_modules/axe-core/package.json"), "utf8")) as {
    version: string;
  }
).version;

const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

type Hit = {
  rule: string;
  impact: string | null;
  help: string;
  helpUrl: string;
  state: string;
  viewport: string;
  theme: string;
  targets: string[];
};

const hits: Hit[] = [];
const runs: Array<{ state: string; viewport: string; theme: string; violations: number }> = [];

test.afterAll(() => {
  mkdirSync(DOCS, { recursive: true });

  const byRule = new Map<string, { help: string; impact: string | null; helpUrl: string; hits: Hit[] }>();
  for (const hit of hits) {
    const entry = byRule.get(hit.rule) ?? { help: hit.help, impact: hit.impact, helpUrl: hit.helpUrl, hits: [] };
    entry.hits.push(hit);
    byRule.set(hit.rule, entry);
  }

  const lines: string[] = [];
  lines.push("# Accessibility audit (axe-core)");
  lines.push("");
  lines.push(
    `\`axe-core@${axeVersion}\` via \`@axe-core/playwright\`, tags ${TAGS.map((t) => `\`${t}\``).join(", ")}. ` +
      `Run by \`web/e2e/audit/a11y.spec.ts\` over the same state walk as the screenshots: ` +
      `${VIEWPORTS.length} viewports x ${THEMES.length} themes, every screen and state.`,
  );
  lines.push("");
  if (hits.length === 0) {
    lines.push(`**No violations.** ${runs.length} page-states analysed, all clean.`);
  } else {
    const bad = runs.filter((r) => r.violations > 0);
    lines.push(
      `**${byRule.size} rule(s) violated** in ${bad.length} of ${runs.length} page-states ` +
        `(${hits.length} element instances).`,
    );
    lines.push("");
    lines.push("| rule | impact | what it is | page-states | example targets |");
    lines.push("|---|---|---|---|---|");
    for (const [rule, entry] of [...byRule.entries()].sort((a, b) => b[1].hits.length - a[1].hits.length)) {
      const states = new Set(entry.hits.map((x) => x.state));
      const targets = [...new Set(entry.hits.flatMap((x) => x.targets))].slice(0, 4);
      lines.push(
        `| [\`${rule}\`](${entry.helpUrl}) | ${entry.impact ?? "—"} | ${entry.help} | ${states.size} (${[...states].sort().join(", ")}) | ${targets.map((t) => `\`${t}\``).join("<br>")} |`,
      );
    }
    lines.push("");
    lines.push("## Every hit");
    lines.push("");
    lines.push("Only page-states with a violation are listed; the rest are clean.");
    lines.push("");
    lines.push("| state | viewport | theme | rule | targets |");
    lines.push("|---|---|---|---|---|");
    for (const hit of hits) {
      lines.push(
        `| ${hit.state} | ${hit.viewport} | ${hit.theme} | \`${hit.rule}\` | ${hit.targets.map((t) => `\`${t}\``).join("<br>")} |`,
      );
    }
  }
  lines.push("");
  lines.push("## Method");
  lines.push("");
  lines.push(
    "- Each state is reached by the real UI (`walk.ts`); axe runs on the live DOM after the " +
      "state settles (two animation frames + 250 ms).",
  );
  lines.push("- Rules are limited to WCAG A/AA tags above; `best-practice` rules are not included.");
  lines.push("- The audit is advisory: it never fails the run.");
  writeFileSync(join(DOCS, "a11y.md"), `${lines.join("\n")}\n`);
});

for (const vp of VIEWPORTS) {
  for (const theme of THEMES) {
    test(`axe ${vp.name} ${theme}`, async ({ browser }) => {
      test.setTimeout(300_000);
      await walk(browser, vp, theme, async (state, page) => {
        const analysis = await new AxeBuilder({ page })
          .withTags(TAGS)
          .analyze();
        runs.push({ state, viewport: vp.name, theme, violations: analysis.violations.length });
        for (const v of analysis.violations) {
          hits.push({
            rule: v.id,
            impact: v.impact ?? null,
            help: v.help,
            helpUrl: v.helpUrl,
            state,
            viewport: vp.name,
            theme,
            targets: v.nodes.flatMap((n) => n.target.map((t) => String(t))),
          });
        }
      });
    });
  }
}
