import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import test from "node:test";
import { discoverCompiledTests } from "./run-compiled-tests.mjs";

test("desktop discovery maps current nested and colocated suites, not stale output", async () => {
  const parent = resolve(tmpdir());
  const root = await mkdtemp(join(parent, "yichen-test-discovery-"));
  const sourceRoot = join(root, "source");
  const outputRoot = join(root, "output");
  async function createFile(directory, file) {
    const path = join(directory, file);
    await mkdir(resolve(path, ".."), { recursive: true });
    await writeFile(path, "", "utf8");
  }
  try {
    for (const source of [
      "tests/a.test.ts",
      "tests/nested/b.test.tsx",
      "src/modules/c.test.ts",
      "src/helper.ts",
      "staged/d.test.ts",
    ])
      await createFile(sourceRoot, source);
    const expected = [
      "src/modules/c.test.js",
      "tests/a.test.js",
      "tests/nested/b.test.js",
    ];
    for (const output of [
      ...expected,
      "src/helper.js",
      "staged/d.test.js",
      "tests/retired.test.js",
    ])
      await createFile(outputRoot, output);
    assert.deepEqual(
      await discoverCompiledTests(sourceRoot, outputRoot),
      expected.map((file) => join(outputRoot, file)).sort(),
    );
    await assert.rejects(
      discoverCompiledTests(join(root, "absent"), outputRoot),
      { code: "ENOENT" },
    );
    await createFile(sourceRoot, "tests/uncompiled.test.ts");
    await assert.rejects(
      discoverCompiledTests(sourceRoot, outputRoot),
      { code: "ENOENT", path: join(outputRoot, "tests", "uncompiled.test.js") },
    );
  } finally {
    if (!resolve(root).startsWith(`${parent}${sep}yichen-test-discovery-`))
      throw new Error("Unexpected fixture root");
    await rm(root, { recursive: true, force: true });
  }
});
