// Read the product's names from the repository's single identity file.
//
// IDENTITY.toml is the one place the product's names are defined (it says so
// itself). The shell used to hardcode the display name in three files; this
// module is what makes the claim true: the build reads the file and writes the
// one generated module the bundle imports.
//
// It is a deliberately tiny reader for the two string keys we need, not a TOML
// parser: key = "value" inside [product], comments ignored.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

export const webDir = join(dirname(fileURLToPath(import.meta.url)), "..");
export const repoRoot = join(webDir, "..");

export function readIdentity(root = repoRoot) {
  const text = readFileSync(join(root, "IDENTITY.toml"), "utf8");
  let section = "";
  const product = {};
  for (const line of text.split(/\r?\n/)) {
    const sec = line.match(/^\s*\[([^\]]+)\]\s*$/);
    if (sec) {
      section = sec[1];
      continue;
    }
    const kv = line.match(/^\s*([A-Za-z0-9_.-]+)\s*=\s*"([^"]*)"/);
    if (kv && section === "product") product[kv[1]] = kv[2];
  }
  const displayName = product.display_name;
  const codename = product.codename;
  if (!displayName || !codename) {
    throw new Error("IDENTITY.toml: [product] display_name and codename are required");
  }
  return { displayName, codename };
}
