import { spawn } from "node:child_process";
import { resolve } from "node:path";

const root = resolve(import.meta.dirname, "../..");

function run(command, args) {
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

await run(process.execPath, [resolve(import.meta.dirname, "generate.mjs")]);
await run(process.execPath, [
  resolve(root, "node_modules/typescript/bin/tsc"),
  "-p",
  "tools/contracts/tsconfig.json",
]);
