import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdir, realpath } from "node:fs/promises";
import { basename, isAbsolute, parse, resolve } from "node:path";

import {
  assertTempParentOutsideProject,
  assertVerifiedTempRoot,
  removeVerifiedTempRoot,
  runWithCleanupPreservingFailure,
} from "./temp-root-cleanup.mjs";

const root = resolve(import.meta.dirname, "../..");
const npmCli = process.env.npm_execpath;

function run(command, args, options = {}) {
  process.stdout.write(`\n[verify] ${command} ${args.join(" ")}\n`);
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

function runNpm(args) {
  if (!npmCli) {
    throw new Error("npm_execpath is required; run verification through npm");
  }
  return run(process.execPath, [npmCli, ...args]);
}

async function verifyRust() {
  await run("cargo", ["fmt", "--all", "--", "--check"]);
  await run("cargo", ["test", "--workspace", "--locked"]);
  await run("cargo", [
    "clippy",
    "--workspace",
    "--all-targets",
    "--locked",
    "--",
    "-D",
    "warnings",
  ]);
  await run("cargo", [
    "clippy",
    "-p",
    "yichen-contracts",
    "--all-targets",
    "--features",
    "typescript",
    "--locked",
    "--",
    "-D",
    "warnings",
  ]);
}

async function verifyArchitecture() {
  await run("python", ["tools/architecture/check_boundaries.py"]);
  await run("python", ["tools/architecture/check_rust_dependencies.py"]);
  await run("python", ["tools/architecture/check_core_module_boundaries.py"]);
  await run("python", ["tools/architecture/check_desktop_ipc_callers.py"]);
  await run("python", ["tools/architecture/check_release_schema_matrix.py"]);
  await run("python", ["tools/architecture/check_paths.py"]);
  await run("python", ["tools/architecture/check_sensitive_logging.py"]);
}

async function hostFixtureRoot() {
  // Production host fixtures must not overlap the repository's resource tree.
  // Never silently spill a full run into the Windows user's system temp.
  const approvedTemp = process.env.YICHEN_HOST_FIXTURE_TEMP;
  if (!approvedTemp || !isAbsolute(approvedTemp)) {
    throw new Error("Set YICHEN_HOST_FIXTURE_TEMP to a reviewed, existing same-volume external fixture directory.");
  }
  const allowedRoot = await realpath(approvedTemp);
  if (parse(allowedRoot).root.toLowerCase() !== parse(root).root.toLowerCase()
      || allowedRoot === parse(allowedRoot).root
      || resolve(allowedRoot).toLowerCase() !== resolve(approvedTemp).toLowerCase()
      || basename(allowedRoot).toLowerCase() !== "yichen-verify-pytest") {
    throw new Error("Host fixture temp must be a dedicated, resolved yichen-verify-pytest directory on the project volume.");
  }
  assertTempParentOutsideProject(allowedRoot, await realpath(root));
  return allowedRoot;
}

async function verifyPython(allowedRoot) {
  await run(process.execPath, [
    "--test",
    "tools/verify/temp-root-cleanup.test.mjs",
  ]);
  await run("python", ["-m", "ruff", "check", "core", "tests", "tools"]);
  await run("python", ["-m", "compileall", "-q", "core", "tests", "tools"]);
  await verifyArchitecture();

  const tempRoot = resolve(allowedRoot, randomUUID());
  assertVerifiedTempRoot(tempRoot, allowedRoot);
  await mkdir(tempRoot, { recursive: true });
  await runWithCleanupPreservingFailure(
    () =>
      run(
        "python",
        [
          "-m",
          "pytest",
          "tests",
          "-q",
          "-p",
          "no:cacheprovider",
          `--basetemp=${tempRoot}`,
        ],
        {
          env: {
            ...process.env,
            TEMP: tempRoot,
            TMP: tempRoot,
          },
        },
      ),
    () => removeVerifiedTempRoot(tempRoot, allowedRoot),
    (cleanupError) => {
      const detail =
        cleanupError instanceof Error
          ? (cleanupError.stack ?? cleanupError.message)
          : String(cleanupError);
      process.stderr.write(
        `[verify] pytest temp cleanup also failed: ${detail}\n`,
      );
    },
  );
}

const task = process.argv[2] ?? "all";
const fixtureRoot = ["python", "all"].includes(task) ? await hostFixtureRoot() : null;
if (task === "rust") {
  await verifyRust();
} else if (task === "frontend") {
  await runNpm(["run", "frontend:check"]);
} else if (task === "architecture") {
  await verifyArchitecture();
} else if (task === "python") {
  await verifyPython(fixtureRoot);
} else if (task === "all") {
  await verifyRust();
  await runNpm(["run", "frontend:check"]);
  await verifyPython(fixtureRoot);
} else {
  throw new Error(`Unknown verification task: ${task}`);
}
