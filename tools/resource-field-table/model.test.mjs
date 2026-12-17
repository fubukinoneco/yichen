import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import "./model.js";

const model = globalThis.fieldTableModel;
const source = await readFile(new URL("../../crates/yichen-resource/content/字段表.json", import.meta.url), "utf8");

test("field table opens, and edits retain keys this editor does not know", () => {
  const parsed = model.decode(source);
  assert.deepEqual(model.validate(parsed), []);
  const index = parsed.terms.findIndex((row) => row.label === "Galgame");
  assert.ok(index >= 0);
  parsed.unknownRoot = { enabled: true };
  parsed.terms[index].editorialNotes = { active: false };
  parsed.terms[index].when = { field: "formTags", any: ["AVG"], future: [1, 2, 3] };
  const edited = model.updateRow(parsed, "terms", index,
    { meaning: "仅修改此份副本", aliases: [...parsed.terms[index].aliases, "别名测试"] },
    { any: ["Galgame"] });
  const reopened = model.decode(model.encode(edited));
  assert.deepEqual(reopened.unknownRoot, parsed.unknownRoot);
  assert.deepEqual(reopened.terms[index].editorialNotes, parsed.terms[index].editorialNotes);
  assert.deepEqual(reopened.terms[index].when, { field: "formTags", any: ["Galgame"], future: [1, 2, 3] });
  assert.deepEqual(reopened.terms[index].sites, parsed.terms[index].sites);
  assert.deepEqual(model.validate(reopened), []);
  assert.notEqual(parsed.terms[index].meaning, reopened.terms[index].meaning);
});

test("add and delete rows, and prevent dangling references before save", () => {
  const original = model.decode(source);
  const withSite = model.updateRow(original, "sites", null, { id: "scratch", label: "临时站" });
  const added = model.updateRow(withSite, "templates", null, { id: "scratch", label: "临时模板", sites: ["scratch"] });
  assert.deepEqual(model.validate(added), []);
  const orphan = model.removeRow(added, "sites", added.sites.length - 1);
  assert.match(model.validate(orphan).join("\n"), /scratch/);
  const removed = model.removeRow(orphan, "templates", orphan.templates.length - 1);
  assert.deepEqual(removed, original);
  const renamed = model.updateMap(original, "formats", "tags", "mytags", original.formats.tags);
  assert.equal(renamed.formats.mytags, original.formats.tags);
  assert.equal(Object.hasOwn(renamed.formats, "tags"), false);
  assert.throws(() => model.updateMap(original, "formats", null, "tags", "duplicate"), /已存在/);
});

test("original write only succeeds after commit, without overwriting outside edits", async () => {
  let current = "old";
  let staged;
  let denied = false;
  let fail = false;
  let aborted = false;
  let openCount = 0;
  const handle = {
    requestPermission: async () => denied ? "denied" : "granted",
    getFile: async () => ({ text: async () => current }),
    createWritable: async () => {
      openCount++;
      return {
        write: async (value) => { staged = value; },
        close: async () => {
          if (fail) throw new Error("cannot commit");
          current = staged;
        },
        abort: async () => { aborted = true; },
      };
    },
  };
  await assert.rejects(model.saveOriginal(handle, "external older", "new"), /外部改动/);
  denied = true;
  await assert.rejects(model.saveOriginal(handle, "old", "new"), /权限/);
  assert.equal(openCount, 0);
  denied = false;
  fail = true;
  await assert.rejects(model.saveOriginal(handle, "old", "new"), /cannot commit/);
  assert.equal(current, "old");
  assert.equal(aborted, true);
  fail = false;
  await model.saveOriginal(handle, "old", "new");
  assert.equal(current, "new");
});
