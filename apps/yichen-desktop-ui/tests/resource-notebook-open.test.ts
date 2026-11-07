import assert from "node:assert/strict";
import test from "node:test";
import { readonlyResourceNotebookInput } from "../src/components/resources/resource-notebook-open.js";

test("artifact and field reading never acquire original-file authority", async () => {
  for (const kind of ["artifact", "field"] as const) {
    const source = {
      kind,
      sourceKey: "index-entry-1:body",
      title: "Reading snapshot",
      value: "exact\r\nsource text\n",
      read_reference_id: "must-not-cross",
      write_reference_id: "must-not-cross",
      path: "must-not-cross",
    };
    const input = await readonlyResourceNotebookInput(source);
    assert.deepEqual(Object.keys(input).sort(), ["display_name", "kind", "mime_type", "presentation", "source_key", "text"]);
    assert.equal(input.kind, kind);
    assert.equal(input.text, source.value);
    assert.equal(input.presentation, "read");
    assert.match(input.source_key, new RegExp(`^${kind}:index-entry-1:body:[0-9a-f]{64}$`));
    assert.equal((await readonlyResourceNotebookInput(source)).source_key, input.source_key);
    assert.notEqual((await readonlyResourceNotebookInput({ ...source, value: "new revision" })).source_key, input.source_key);
  }
});
