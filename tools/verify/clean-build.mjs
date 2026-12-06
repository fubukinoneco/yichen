import { spawn } from "node:child_process";
import { rm } from "node:fs/promises";
import { resolve, sep } from "node:path";

const root = resolve(import.meta.dirname, "../..");
const npmCli = process.env.npm_execpath;

function run(command, args) {
  process.stdout.write(`\n[clean-build] ${command} ${args.join(" ")}\n`);
  return new Promise((resolvePromise, reject) => {
    const child = spawn(command, args, {
      cwd: root,
      env: process.env,
      shell: false,
      stdio: "inherit",
    });
    child.once("error", reject);
    child.once("exit", (code) => {
      if (code === 0) {
        resolvePromise();
      } else {
        reject(new Error(`${command} exited with code ${code ?? "unknown"}`));
      }
    });
  });
}

function runNpm(args) {
  if (!npmCli) {
    throw new Error("npm_execpath is required; run clean build through npm");
  }
  return run(process.execPath, [npmCli, ...args]);
}

const generatedPaths = [
  ".tmp/yichen-contracts",
  ".tmp/yichen-desktop-ui-tests",
  "build/yichen-desktop-ui",
];
const allowedRoots = [resolve(root, ".tmp"), resolve(root, "build")];

for (const relativePath of generatedPaths) {
  const target = resolve(root, relativePath);
  const isInsideAllowedRoot = allowedRoots.some((allowedRoot) =>
    target.startsWith(`${allowedRoot}${sep}`),
  );
  if (!isInsideAllowedRoot) {
    throw new Error(`Refusing to remove unapproved path: ${target}`);
  }
  await rm(target, { recursive: true, force: true });
}

await run("cargo", ["clean"]);
await runNpm(["ci", "--no-audit", "--no-fund"]);
await runNpm(["run", "verify"]);
