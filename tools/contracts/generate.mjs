import { spawn } from "node:child_process";
import { readdir, rm, writeFile } from "node:fs/promises";
import { resolve, sep } from "node:path";

const root = resolve(import.meta.dirname, "../..");
const generatedRoot = resolve(root, ".tmp/yichen-contracts");

function run(command, args, options = {}) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(command, args, {
      cwd: root,
      env: process.env,
      shell: false,
      stdio: "inherit",
      ...options,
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

if (!generatedRoot.startsWith(`${resolve(root, ".tmp")}${sep}`)) {
  throw new Error("Refusing to generate contracts outside .tmp");
}

await rm(generatedRoot, { recursive: true, force: true });
await run(
  "cargo",
  [
    "test",
    "-p",
    "yichen-contracts",
    "--features",
    "typescript",
    "export_bindings",
    "--locked",
    "--quiet",
  ],
  {
    env: {
      ...process.env,
      TS_RS_EXPORT_DIR: generatedRoot,
    },
  },
);

const bindings = (await readdir(generatedRoot))
  .filter((file) => file.endsWith(".ts") && file !== "index.ts")
  .map((file) => file.slice(0, -3))
  .sort((left, right) => left.localeCompare(right, "en"));

if (bindings.length === 0) {
  throw new Error("Rust contract export produced no TypeScript bindings");
}

const barrel = [
  "// Generated from crates/yichen-contracts. Do not edit.",
  ...bindings.map(
    (binding) => `export type { ${binding} } from "./${binding}.js";`,
  ),
  "",
].join("\n");
await writeFile(resolve(generatedRoot, "index.ts"), barrel, "utf8");

process.stdout.write(
  `Generated ${bindings.length} YiChen contract bindings in ${generatedRoot}\n`,
);
