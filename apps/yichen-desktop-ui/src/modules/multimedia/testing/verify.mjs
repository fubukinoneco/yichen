import { build } from "esbuild";
import { mkdir, writeFile } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const output = resolve(root, ".validation/multimedia-mainline-20261026");
const coreOnly = process.argv.includes("--core");
const enhancementsOnly = process.argv.includes("--enhancements-only");
const tests = ["module", "adapters", "shared-media", "catalog", "imports", "ui-contracts", ...(coreOnly ? [] : ["integration", "lyrics"])];
await mkdir(resolve(output, "tests"), { recursive: true });
const sources = enhancementsOnly ? ["apps/yichen-desktop-ui/src/modules/multimedia/testing/enhancements.test.tsx"] : [
  ...tests.map(name => `apps/yichen-desktop-ui/tests/multimedia-${name}.test.${["integration", "ui-contracts", "lyrics"].includes(name) ? "tsx" : "ts"}`),
  ...["media-player", "music-video-domain-tools", "timed-text"].map(name => `apps/yichen-desktop-ui/tests/${name}.test.ts`),
  ...(coreOnly ? [] : ["apps/yichen-desktop-ui/src/modules/multimedia/testing/enhancements.test.tsx"]),
];
await build({ absWorkingDir: root, entryPoints: sources.map(path => ({ in: path, out: path.split("/").at(-1).replace(/\.tsx?$/, "") })), outdir: resolve(output, "tests"),
  bundle: true, packages: "external", platform: "node", format: "esm", jsx: "automatic", target: "es2022",
  outExtension: { ".js": ".mjs" }, loader: { ".css": "empty" }, logLevel: "warning" });
const library = enhancementsOnly ? null : await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/src/modules/multimedia/index.ts"],
  outfile: resolve(output, "multimedia.js"), bundle: true, packages: "external", platform: "browser", format: "esm",
  jsx: "automatic", target: "es2022", metafile: true, logLevel: "warning" });
const productionInputs = Object.keys(library?.metafile.inputs ?? {});
const forbidden = productionInputs.filter(path => /多媒体模块|preview-(?:resources|playlists)|author-facade/u.test(path));
if (forbidden.length) throw new Error(`Production module imported preview-only inputs: ${forbidden.join(", ")}`);
const result = spawnSync(process.execPath, ["--test", "--test-reporter=tap", ...sources.map(path => resolve(output, "tests", path.split("/").at(-1).replace(/\.tsx?$/, ".mjs")))],
  { cwd: root, encoding: "utf8", windowsHide: true, timeout: 120_000 });
await writeFile(resolve(output, enhancementsOnly ? "enhancements-results.json" : coreOnly ? "core-results.json" : "test-results.json"), JSON.stringify({
  date: new Date().toISOString(), node: process.version, scope: enhancementsOnly ? "module-enhancements" : coreOnly ? "core-without-jsdom" : "full-domain",
  sources, productionInputs, forbidden, exitCode: result.status,
  stdout: result.stdout, stderr: result.stderr, error: result.error?.message ?? null,
}, null, 2) + "\n");
process.stdout.write(result.stdout ?? "");
process.stderr.write(result.stderr ?? "");
process.exitCode = result.status ?? 1;
