import { build } from "esbuild";
import { mkdir, readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const directory = resolve(root, "apps/yichen-desktop-ui/tests/research-reader");
const output = resolve(root, ".validation/education-mainline-20261026/unit");
const available = (await readdir(directory)).filter(name => name.endsWith(".test.ts") || name === "author-boundary.test.mjs");
const names = process.argv.length > 2 ? process.argv.slice(2) : available;
if (names.some(name => !available.includes(name))) throw new Error("Unknown education test");
await mkdir(output, { recursive: true });
const files = [];
for (const name of names) {
  if (name === "author-boundary.test.mjs") { files.push(resolve(directory, name)); continue; }
  const outfile = resolve(output, name.replace(/\.ts$/u, ".mjs"));
  await build({ absWorkingDir: root, entryPoints: [resolve(directory, name)], outfile, bundle: true, platform: "node", format: "esm", packages: "external", logLevel: "warning" });
  files.push(outfile);
}
const result = spawnSync(process.execPath, ["--test", ...files], { cwd: root, stdio: "inherit" });
process.exitCode = result.status ?? 1;
