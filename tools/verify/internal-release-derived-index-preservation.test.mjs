import assert from "node:assert/strict";
import test from "node:test";
import { assertRelationshipAccountBindingsPreserved } from "./internal-release-owner-readback.mjs";

const key = "account_original", relationship = "PID_original";
function snapshot() {
  return { tables: {
    relationship_account_bindings: { complete_public_listing: true, detail_supported: false, records: {
      [key]: { listing: { record_id: key, account_key: key, account_value: "original-native-principal", person_id: relationship,
        relationship_record_id: relationship, created_at: "2026-11-03T01:10:02.523Z",
        modified_at: "2026-11-03T01:10:02.523Z", derived: true } },
    } },
    relationship_records: { complete_public_listing: true, detail_supported: true, records: {
      [relationship]: { listing: { record_id: relationship, person_id: relationship, modified_at: "2026-11-03T01:10:02.523Z" },
        content: { record_id: relationship, person_id: relationship, notes: { exact: ["original", 2] } } },
    } },
  } };
}
function refresh() {
  const before = snapshot(), after = structuredClone(before);
  after.tables.relationship_account_bindings.records[key].listing.modified_at = "2026-11-03T01:57:06.880Z";
  return { before, after };
}

test("same-map derived refresh is recorded without changing either raw snapshot", () => {
  const { before, after } = refresh(), saved = structuredClone({ before, after });
  assert.deepEqual(assertRelationshipAccountBindingsPreserved(before, after), [{ dataset: "relationship_account_bindings", record_id: key,
    relationship_record_id: relationship, field: "listing.modified_at", before: "2026-11-03T01:10:02.523Z", after: "2026-11-03T01:57:06.880Z",
    role: "same_mapping_derived_index_refresh_not_user_relationship_change", canonical_record_compared_exactly: true,
    all_other_fields_compared_exactly: true }]);
  assert.deepEqual({ before, after }, saved);
});

test("mapping creation unknown fields and wrapper changes are never timestamp refreshes", () => {
  for (const change of [
    (row) => { row.listing.record_id = "other"; }, (row) => { row.listing.account_key = "other"; },
    (row) => { row.listing.account_value = "other"; }, (row) => { row.listing.person_id = "other"; },
    (row) => { row.listing.relationship_record_id = "other"; },
    (row) => { row.listing.created_at = "2026-11-03T01:11:00.000Z"; },
    (row) => { row.listing.unknown_metadata = true; }, (row) => { row.wrapper_metadata = true; },
    (row) => { delete row.listing.account_value; },
  ]) {
    const { before, after } = refresh(); change(after.tables.relationship_account_bindings.records[key]);
    assert.throws(() => assertRelationshipAccountBindingsPreserved(before, after), /saved_table_original_record_changed/);
  }
  for (const change of [
    (rows) => { rows.new_mapping = structuredClone(rows[key]); },
    (rows) => { delete rows[key]; },
  ]) {
    const { before, after } = refresh(); change(after.tables.relationship_account_bindings.records);
    assert.throws(() => assertRelationshipAccountBindingsPreserved(before, after), /saved_table_original_record_changed/);
  }
});

test("unchanged raw or nonderived rows keep strict compatibility but cannot refresh", () => {
  for (const mode of ["raw", "false", "missing", "string"]) {
    const before = snapshot();
    const row = before.tables.relationship_account_bindings.records[key];
    if (mode === "raw") before.tables.relationship_account_bindings.records[key] = { record_id: key, modified_at: row.listing.modified_at };
    else if (mode === "false") row.listing.derived = false;
    else if (mode === "missing") delete row.listing.derived;
    else row.listing.derived = "true";
    const after = structuredClone(before);
    assert.deepEqual(assertRelationshipAccountBindingsPreserved(before, after), []);
    const changed = mode === "raw" ? after.tables.relationship_account_bindings.records[key] : after.tables.relationship_account_bindings.records[key].listing;
    changed.modified_at = "2026-11-03T01:57:06.880Z";
    assert.throws(() => assertRelationshipAccountBindingsPreserved(before, after), /saved_table_original_record_changed/);
  }
});

test("canonical relationship must exist with full identical content and complete projection", () => {
  for (const change of [
    (value) => { delete value.before.tables.relationship_records.records[relationship]; },
    (value) => { delete value.after.tables.relationship_records.records[relationship]; },
    (value) => { delete value.before.tables.relationship_records.records[relationship].content; },
    (value) => { value.after.tables.relationship_records.records[relationship].content.notes.exact[0] = "changed"; },
    (value) => { value.after.tables.relationship_records.records[relationship].listing.modified_at = "2026-11-03T01:57:06.880Z"; },
    (value) => { value.after.tables.relationship_records.detail_supported = false; },
    (value) => { value.before.tables.relationship_records.complete_public_listing = false; },
    (value) => { value.before.tables.relationship_records.records[relationship].listing.person_id = "different";
      value.after.tables.relationship_records.records[relationship].listing.person_id = "different"; },
  ]) {
    const value = refresh(); change(value);
    assert.throws(() => assertRelationshipAccountBindingsPreserved(value.before, value.after), /saved_table_original_record_changed/);
  }
});

test("refresh time must be valid and strictly forward including submillisecond precision", () => {
  for (const invalid of [undefined, null, 0, "invalid", "2026-02-30T00:00:00Z", "2026-11-03T01:57:06",
    "2026-11-03T01:09:59Z", "2026-11-03T09:10:02.523+08:00"]) {
    const { before, after } = refresh();
    if (invalid === undefined) delete after.tables.relationship_account_bindings.records[key].listing.modified_at;
    else after.tables.relationship_account_bindings.records[key].listing.modified_at = invalid;
    assert.throws(() => assertRelationshipAccountBindingsPreserved(before, after), /saved_table_original_record_changed/);
  }
  const { before, after } = refresh();
  before.tables.relationship_account_bindings.records[key].listing.modified_at = "2026-11-03T01:10:02.523001Z";
  after.tables.relationship_account_bindings.records[key].listing.modified_at = "2026-11-03T01:10:02.523002Z";
  assert.equal(assertRelationshipAccountBindingsPreserved(before, after).length, 1);
});
