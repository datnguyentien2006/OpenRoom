// What the shell actually ships: raw and gzip bytes per dist file, plus the
// total. The Phase-1 budget is 150 KB gzip for the whole shell; the ADR-0013
// comparison is stated in these units.

import { readFileSync, readdirSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { join, relative, sep } from "node:path";
import { webDir } from "./identity.mjs";

const dist = join(webDir, "dist");

function walk(dir) {
  const files = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) files.push(...walk(full));
    else if (entry.isFile()) files.push(full);
  }
  return files;
}

const files = walk(dist)
  .map((full) => ({ full, name: relative(dist, full).split(sep).join("/") }))
  .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
const width = Math.max(12, ...files.map((file) => file.name.length));
let raw = 0;
let gz = 0;
for (const { full, name } of files) {
  const bytes = readFileSync(full);
  const gzipped = gzipSync(bytes, { level: 9 });
  raw += bytes.length;
  gz += gzipped.length;
  console.log(
    `${name.padEnd(width)} ${String(bytes.length).padStart(8)} raw ${String(gzipped.length).padStart(7)} gzip`,
  );
}
console.log(`${"TOTAL".padEnd(width)} ${String(raw).padStart(8)} raw ${String(gz).padStart(7)} gzip`);
