import { build } from "esbuild";
import { mkdir, readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const tests = resolve(root, "apps/yichen-desktop-ui/tests");
const output = resolve(root, ".validation/notebook-mainline-20261026/unit");
const requested = process.argv.slice(2);
const defaults = [
  "document-capabilities.test.ts", "document-io.test.ts", "plain-text-buffer.test.ts",
  "document-reader-formats.test.ts", "document-reader-xlsx.test.ts",
  "notebook-runtime.test.ts",
];
const available = new Set(await readdir(tests));
const names = requested.length ? requested : defaults;
if (names.some((name) => !available.has(name) || !/\.test\.tsx?$/u.test(name))) throw new Error("Unknown notebook domain test");
await mkdir(output, { recursive: true });
const files = [];
for (const name of names) {
  const outfile = resolve(output, name.replace(/\.tsx?$/u, ".mjs"));
  await build({
    absWorkingDir: root, entryPoints: [resolve(tests, name)], outfile,
    bundle: true, platform: "node", format: "esm", packages: "external", logLevel: "warning",
  });
  files.push(outfile);
}
const result = spawnSync(process.execPath, ["--test", ...files], { cwd: root, stdio: "inherit" });
process.exitCode = result.status ?? 1;
