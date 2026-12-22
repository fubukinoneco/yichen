import { build } from "esbuild";
import { mkdir, readdir } from "node:fs/promises";
import { basename, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { componentCssTextPlugin } from "../../../../tools/frontend/config.mjs";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const tests = resolve(root, "apps/yichen-desktop-ui/tests");
const output = resolve(process.env.YICHEN_ARTIFACT_OUTPUT ?? resolve(root, ".validation/notebook-mainline-20261026/unit"));
const requested = process.argv.slice(2);
const defaults = [
  "document-capabilities.test.ts", "document-io.test.ts", "plain-text-buffer.test.ts",
  "document-reader-formats.test.ts", "document-reader-xlsx.test.ts",
  "notebook-runtime.test.ts",
];
const available = new Set([...await readdir(tests), "notebook-office/production.test.ts"]);
const names = requested.length ? requested : defaults;
if (names.some((name) => !available.has(name) || !/\.test\.tsx?$/u.test(name))) throw new Error("Unknown notebook domain test");
await mkdir(output, { recursive: true });
const files = [];
for (const name of names) {
  const outfile = resolve(output, basename(name).replace(/\.tsx?$/u, ".mjs"));
  await build({
    absWorkingDir: root, entryPoints: [resolve(tests, name)], outdir: output, outExtension: { ".js": ".mjs" },
    bundle: true, splitting: true, platform: "node", format: "esm", packages: "external", logLevel: "warning",
    plugins: [componentCssTextPlugin(), {
      name: "notebook-canvas-esm",
      setup(build) {
        build.onResolve({filter: /^@hufe921\/canvas-editor$/}, () => ({
          path: "@hufe921/canvas-editor/dist/canvas-editor.js", external: true,
        }));
      },
    }], loader: { ".css": "empty" },
  });
  files.push(outfile);
}
const result = spawnSync(process.execPath, ["--test", ...files], { cwd: root, stdio: "inherit" });
process.exitCode = result.status ?? 1;
