// What the shell actually ships: raw and gzip bytes per dist file, plus the
// total. The Phase-1 budget is 150 KB gzip for the whole shell; the ADR-0013
// comparison is stated in these units.

import { readFileSync, readdirSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { join } from "node:path";
import { webDir } from "./identity.mjs";

const dist = join(webDir, "dist");
const files = readdirSync(dist).sort();
let raw = 0;
let gz = 0;
for (const name of files) {
  const bytes = readFileSync(join(dist, name));
  const gzipped = gzipSync(bytes, { level: 9 });
  raw += bytes.length;
  gz += gzipped.length;
  console.log(
    `${name.padEnd(12)} ${String(bytes.length).padStart(8)} raw ${String(gzipped.length).padStart(7)} gzip`,
  );
}
console.log(`${"TOTAL".padEnd(12)} ${String(raw).padStart(8)} raw ${String(gz).padStart(7)} gzip`);
