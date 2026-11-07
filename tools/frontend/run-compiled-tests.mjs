import { readdir } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { run } from "node:test";
import { spec } from "node:test/reporters";

export async function discoverCompiledTests(outputRoot) {
  const tests = [];
  async function visit(directory) {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const path = resolve(directory, entry.name);
      if (entry.isDirectory()) await visit(path);
      else if (entry.isFile() && entry.name.endsWith(".test.js")) tests.push(path);
    }
  }
  // Restrict discovery to this app; sibling author packages and staged copies are not suites.
  for (const directory of ["tests", "src"]) await visit(resolve(outputRoot, directory));
  if (tests.length === 0) throw new Error("No compiled desktop tests were found");
  return tests.sort();
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const root = resolve(import.meta.dirname, "../..");
  const tests = await discoverCompiledTests(resolve(root, ".tmp/yichen-desktop-ui-tests/apps/yichen-desktop-ui"));
  // Pass files through the Node API rather than exceeding the Windows command-line limit.
  const results = run({ files: tests, concurrency: true,
    execArgv: ["--import", resolve(root, "tools/frontend/css-inline-test-register.mjs")],
  });
  results.on("test:fail", () => { process.exitCode = 1; });
  results.on("error", error => { console.error(error); process.exitCode = 1; });
  results.compose(spec).pipe(process.stdout);
}
