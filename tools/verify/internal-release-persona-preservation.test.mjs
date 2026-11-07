import assert from "node:assert/strict";
import test from "node:test";
import { assertPersonaSettingsPreserved, assertSavedOwnerConfiguration } from "./internal-release-owner-readback.mjs";

function persona() {
  return { persona: { personality: "original personality", work_modes: [{ mode_id: 1, title: "original", prompt: "retain" }],
    active_work_modes: { native: 1 }, unknown_user_field: { retained: true } }, appearance: { ai_name: "original", avatar_data_url: null },
    time: { timezone: "Asia/Shanghai", locked_timezone: null, default_timezone: "Asia/Shanghai",
      now: "2026-11-03T09:11:59.697022+08:00" }, basic_persona_revision: "a".repeat(64) };
}

test("only the validated runtime clock may change and both raw persona observations remain intact", () => {
  const before = persona(), after = structuredClone(before);
  after.time.now = "2026-11-03T11:15:41.683025+08:00";
  const original = structuredClone({ before, after });
  const observation = assertPersonaSettingsPreserved(before, after);
  assert.deepEqual({ before, after }, original);
  assert.deepEqual(observation, { field: "persona.time.now", before: before.time.now, after: after.time.now,
    role: "validated_runtime_clock_observation_not_persisted_content", compared_as_persisted_content: false,
    all_other_fields_compared_exactly: true });
});

test("personality appearance every mode revision timezone and unknown fields remain strict", () => {
  const before = persona();
  for (const change of [
    (v) => { v.persona.personality = "changed"; },
    (v) => { v.appearance.ai_name = "changed"; },
    (v) => { v.persona.work_modes[0].prompt = "changed"; },
    (v) => { v.persona.active_work_modes.native = 2; },
    (v) => { v.basic_persona_revision = "b".repeat(64); },
    (v) => { v.time.timezone = "UTC"; },
    (v) => { v.time.default_timezone = "UTC"; },
    (v) => { v.time.locked_timezone = "Asia/Shanghai"; },
    (v) => { v.persona.unknown_user_field.retained = false; },
    (v) => { v.time.new_runtime_field = true; },
    (v) => { v.unknown_top_level = true; },
  ]) {
    const after = structuredClone(before); change(after);
    assert.throws(() => assertPersonaSettingsPreserved(before, after), /saved_persona_changed/);
  }
});

test("missing wrong-type impossible or timezone-less clock values are not silently excluded", () => {
  for (const invalid of [undefined, null, 0, {}, "", "2026-11-03", "2026-11-03T11:15:41",
    "2026-02-30T11:15:41+08:00", "2026-13-03T11:15:41+08:00", "2026-11-03T24:00:00+08:00",
    "2026-11-03T11:15:41+25:00", "0000-01-01T00:00:00Z"]) {
    for (const side of ["before", "after"]) {
      const before = persona(), after = persona(), value = side === "before" ? before : after;
      if (invalid === undefined) delete value.time.now; else value.time.now = invalid;
      assert.throws(() => assertPersonaSettingsPreserved(before, after), /saved_persona_runtime_time_invalid/);
    }
  }
});

test("valid timezone-aware timestamps keep calendar validation without imposing clock monotonicity", () => {
  const before = persona(), after = persona();
  for (const now of ["2000-02-29T00:00:00Z", "2026-11-03T03:15:41.123456+00:00", "2026-11-03T11:15:41+08:00"]) {
    after.time.now = now;
    assert.doesNotThrow(() => assertPersonaSettingsPreserved(before, after));
  }
});

test("complete saved-owner comparison carries the clock observation but still rejects another owner change", () => {
  const tables = Object.fromEntries(["formal_memory", "event_records", "cognition_records", "temporary_knowledge", "relationship_records",
    "social_organizations", "weekly_journals", "monthly_journals", "yearly_journals", "relationship_person_edges",
    "relationship_account_bindings", "social_organization_memberships", "restore_row_errors"]
    .map((name) => [name, { complete_public_listing: true, records: {} }]));
  const custom = { id: "custom", name: "owner-custom", enabled: true };
  const before = { owner: { person_id: "owner" }, beichen: { channels: {}, roles: {} }, persona: persona(), module01: { revision: 4 },
    workbench: { schema_version: "2.0", catalog_revision: 1, channels: {} }, sequence: {
      registered_protocols: {}, registered_groups: {}, nongenerated_interface_cards: {} }, tables, meme_fixture: custom,
    meme_library: { items: [], revision: 1, categories: { custom, default: { id: "default", name: "\u9ed8\u8ba4", enabled: true } },
      tags: {}, command_profile: {} } };
  const after = structuredClone(before); after.persona.time.now = "2026-11-03T11:15:41.683025+08:00";
  assert.equal(assertSavedOwnerConfiguration(before, after).persona_runtime_observation.after, after.persona.time.now);
  after.module01.revision++;
  assert.throws(() => assertSavedOwnerConfiguration(before, after), /saved_personality_runtime_settings_changed/);
});
