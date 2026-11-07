import assert from "node:assert/strict";
import test from "node:test";
import { readFile, readdir } from "node:fs/promises";
import { resolve } from "node:path";
import ts from "typescript";
import { validateForbiddenFrontendRuntimeAccess } from "../../../../tools/frontend/generate-component-renderers.mjs";

const frontend = resolve(process.cwd(), "components/system/yichen.research_reader/frontend");

async function sources(directory) {
  const result = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const path = resolve(directory, entry.name);
    if (entry.isDirectory()) result.push(...await sources(path));
    else if (/\.tsx?$/u.test(entry.name)) result.push(path);
  }
  return result;
}

test("all education author sources pass the original runtime isolation rules", async () => {
  const files = await sources(frontend); assert.ok(files.length > 0);
  for (const path of files) {
    const source = ts.createSourceFile(path, await readFile(path, "utf8"), ts.ScriptTarget.Latest, true, path.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    assert.doesNotThrow(() => validateForbiddenFrontendRuntimeAccess(source, path), path);
  }
});

test("the same rules still reject forbidden members, dynamic access and JSX inline style", () => {
  for (const body of [
    "const issue = {path:'record'}; issue.path;",
    "const outcome = {files:[]}; outcome.files;",
    "const settings = {}; const field = 'mode'; settings[field];",
    "const element = <div style={{color:'red'}} />;",
  ]) {
    const path = resolve(frontend, "synthetic-forbidden.tsx");
    const source = ts.createSourceFile(path, body, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    assert.throws(() => validateForbiddenFrontendRuntimeAccess(source, path), /forbidden browser\/runtime capability/u);
  }
});
