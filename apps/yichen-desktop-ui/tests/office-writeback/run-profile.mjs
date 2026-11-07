import { build } from "esbuild";
import { mkdir, writeFile } from "node:fs/promises";
import { spawn } from "node:child_process";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const evidence = resolve(
  root,
  process.env.YICHEN_WRITEBACK_EVIDENCE ??
    ".validation/office-writeback-20261027-a01",
);
await mkdir(evidence, { recursive: true });
const testFile = resolve(evidence, "profile.test.mjs");
await build({
  absWorkingDir: root,
  entryPoints: [
    "apps/yichen-desktop-ui/tests/office-writeback/profile.test.ts",
  ],
  outfile: testFile,
  bundle: true,
  platform: "node",
  format: "esm",
  packages: "external",
  target: "node24",
  sourcemap: true,
  logLevel: "warning",
});
const child = spawn(
  process.execPath,
  [
    "--test",
    "--test-concurrency=1",
    ...(process.env.YICHEN_WRITEBACK_TEST_PATTERN
      ? ["--test-name-pattern", process.env.YICHEN_WRITEBACK_TEST_PATTERN]
      : []),
    testFile,
  ],
  { cwd: root, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] },
);
let output = "";
child.stdout.on("data", (chunk) => {
  output += chunk;
  process.stdout.write(chunk);
});
child.stderr.on("data", (chunk) => {
  output += chunk;
  process.stderr.write(chunk);
});
child.on("error", (error) => {
  throw error;
});
const code = await new Promise((resolve) => child.on("close", resolve));
await writeFile(resolve(evidence, "profile.log"), output);
process.exitCode = typeof code === "number" ? code : 1;
