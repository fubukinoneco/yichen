import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import test from "node:test";
import { discoverCompiledTests } from "./run-compiled-tests.mjs";

test("desktop discovery includes nested and colocated suites but not helpers or staged copies", async () => {
  const parent = resolve(tmpdir());
  const root = await mkdtemp(join(parent, "yichen-test-discovery-"));
  try {
    for (const file of ["tests/a.test.js", "tests/nested/b.test.js", "src/modules/c.test.js", "src/helper.js", "staged/d.test.js"]) {
      const path = join(root, file);
      await mkdir(resolve(path, ".."), { recursive: true });
      await writeFile(path, "", "utf8");
    }
    assert.deepEqual(await discoverCompiledTests(root), ["src/modules/c.test.js", "tests/a.test.js", "tests/nested/b.test.js"].map(file => join(root, file)).sort());
    await assert.rejects(discoverCompiledTests(join(root, "absent")), { code: "ENOENT" });
  } finally {
    if (!resolve(root).startsWith(`${parent}${sep}yichen-test-discovery-`)) throw new Error("Unexpected fixture root");
    await rm(root, { recursive: true, force: true });
  }
});
