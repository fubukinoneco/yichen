import assert from "node:assert/strict";
import test from "node:test";
import type { CommandEnvelope, ModPendingInstallRecord } from "../../../.tmp/yichen-contracts/index.js";
import { exportModDistribution, importModDistribution } from "../src/platform/mod-store-distribution.js";

test("portable UI passes only the native source identity, never bytes, paths or claimed approvals", async () => {
  const before = Object.getOwnPropertyDescriptor(globalThis, "window");
  const hash = "a".repeat(64);
  const pending_id = `archive.${hash}`;
  const record: ModPendingInstallRecord = {
    pending_id, package: { schema_version: 1, package_id: "user.notes", package_kind: "conversation_plugin",
      display_name: "Notes", version_label: "1", description: "Notes", zip_sha256: hash, zip_size_bytes: 128,
      install_handbook_ref: "handbooks/conversation_plugin_install.md" },
    zip_reference_id: `archive.zip.${hash}`, status: "needs_llm_review", imported_at_unix_ms: 1, llm_install_notes: null,
  };
  const calls: Array<[string, unknown]> = [];
  let data: unknown;
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (command: string, { request }: { request: CommandEnvelope<unknown> }) => {
      calls.push([command, request.payload]);
      return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
        outcome: { status: "succeeded", data } };
    },
  } } });
  try {
    data = { status: "candidate", pending_id, name: "Notes", original_sha256: hash };
    assert.deepEqual(await importModDistribution(), data);
    data = { status: "saved", name: "notes.zip", original_sha256: hash };
    assert.deepEqual(await exportModDistribution(record), data);
    assert.deepEqual(calls, [
      ["mod_store_distribution_import", { contract_version: 1 }],
      ["mod_store_distribution_export", { contract_version: 1, pending_id, expected_zip_sha256: hash }],
    ]);
    data = { status: "saved", name: "other.zip", original_sha256: "b".repeat(64) };
    await assert.rejects(exportModDistribution(record));
    data = { status: "installed", pending_id, name: "Notes", original_sha256: hash };
    await assert.rejects(importModDistribution());
    data = { status: "cancelled" };
    assert.deepEqual(await importModDistribution(), data);
  } finally {
    if (before) Object.defineProperty(globalThis, "window", before);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
