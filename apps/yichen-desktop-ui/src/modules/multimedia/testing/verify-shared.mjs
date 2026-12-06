import { build } from "esbuild";
import { mkdir, writeFile } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const selected = process.argv.find(value => value.startsWith("--only="))?.slice(7).split(",");
const label = process.argv.find(value => value.startsWith("--label="))?.slice(8) ?? "a01";
if (!/^[a-z0-9-]+$/.test(label)) throw new Error("invalid label");
const output = resolve(root, `.validation/multimedia-shared-20261026/${label}`);
const names = selected ?? ["media-player", "media-system-controls", "multimedia-module", "multimedia-adapters", "multimedia-shared-media",
  "multimedia-catalog", "multimedia-resource-use", "multimedia-rollback", "multimedia-acceptance", "multimedia-details", "multimedia-imports",
  "multimedia-ui-contracts", "multimedia-integration", "resource-use-coordinator", "component-music-video-authority", "component-author-host-api", "enhancements"];
const tsx = new Set(["multimedia-ui-contracts", "multimedia-integration", "enhancements"]);
const sources = names.map(name => name === "enhancements"
  ? "apps/yichen-desktop-ui/src/modules/multimedia/testing/enhancements.test.tsx"
  : `apps/yichen-desktop-ui/tests/${name}.test.${tsx.has(name) ? "tsx" : "ts"}`);
await mkdir(output, { recursive: true });
await build({ absWorkingDir: root, entryPoints: sources.map(path => ({ in: path, out: path.split("/").at(-1).replace(/\.tsx?$/, "") })),
  outdir: output, bundle: true, packages: "external", platform: "node", format: "esm", jsx: "automatic", target: "es2022",
  outExtension: { ".js": ".mjs" }, loader: { ".css": "empty" }, logLevel: "warning" });
const result = spawnSync(process.execPath, ["--test", "--test-reporter=tap", ...names.map(name => resolve(output, `${name}.test.mjs`))],
  { cwd: root, encoding: "utf8", windowsHide: true, timeout: 120_000 });
await writeFile(resolve(output, "results.json"), JSON.stringify({ date: new Date().toISOString(), node: process.version,
  risk: "same-element readiness/rollback, exact resource-use acceptance and Unknown, five-instance OS ownership, resource projection and author revocation", sources,
  exitCode: result.status, stdout: result.stdout, stderr: result.stderr, error: result.error?.message ?? null }, null, 2) + "\n");
process.stdout.write(result.stdout ?? ""); process.stderr.write(result.stderr ?? ""); process.exitCode = result.status ?? 1;
