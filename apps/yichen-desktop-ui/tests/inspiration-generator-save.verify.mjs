import { build } from "esbuild";
import { spawnSync } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const output = resolve(root, process.env.YICHEN_ARTIFACT_OUTPUT ?? ".validation/inspiration-studio");
const evidence = resolve(process.env.YICHEN_ARTIFACT_EVIDENCE ?? output);
const tests = ["controller", "domain", "instance-state-store", "instance-state-handoff", "renderer", "export", "save-view", "draft-admission"];
const sources = tests.map(name => `apps/yichen-desktop-ui/tests/inspiration-generator-${name}.test.${["save-view", "draft-admission"].includes(name) ? "tsx" : "ts"}`);
await mkdir(output, { recursive: true });
const config = resolve(output, "tsconfig.json");
await writeFile(config, JSON.stringify({ extends: resolve(root, "apps/yichen-desktop-ui/tsconfig.json"),
  compilerOptions: { types: ["node", "react", "react-dom"] },
  include: [resolve(root, "components/system/yichen.inspiration_generator/frontend/**/*.ts"),
    resolve(root, "components/system/yichen.inspiration_generator/frontend/**/*.tsx"),
    resolve(root, "apps/yichen-desktop-ui/src/env.d.ts"), ...sources.map(path => resolve(root, path))],
}, null, 2) + "\n");
const types = spawnSync(process.execPath, [resolve(root, "node_modules/typescript/bin/tsc"), "--project", config, "--noEmit"],
  { cwd: root, encoding: "utf8", windowsHide: true, timeout: 120_000 });
await build({ absWorkingDir: root, entryPoints: sources, outdir: resolve(output, "tests"), outbase: "apps/yichen-desktop-ui/tests",
  bundle: true, packages: "external", platform: "node", format: "esm", jsx: "automatic", target: "es2022",
  outExtension: { ".js": ".mjs" }, loader: { ".css": "empty", ".png": "file" }, logLevel: "warning" });
const result = spawnSync(process.execPath, ["--test", "--test-reporter=tap", ...sources.map(path => resolve(output, "tests", path.split("/").at(-1).replace(/\.tsx?$/, ".mjs")))],
  { cwd: root, encoding: "utf8", windowsHide: true, timeout: 120_000 });
await writeFile(resolve(evidence, "component-results.json"), JSON.stringify({ date: new Date().toISOString(), node: process.version, sources,
  types: { exitCode: types.status, stdout: types.stdout, stderr: types.stderr, error: types.error?.message ?? null },
  tests: { exitCode: result.status, stdout: result.stdout, stderr: result.stderr, error: result.error?.message ?? null },
  evidence: "Isolated component contracts and the existing XLSX writer; no App, Workbench task or native save is invoked.",
}, null, 2) + "\n");
process.stdout.write(types.stdout ?? ""); process.stderr.write(types.stderr ?? "");
process.stdout.write(result.stdout ?? ""); process.stderr.write(result.stderr ?? "");
process.exitCode = types.status === 0 && result.status === 0 ? 0 : 1;
