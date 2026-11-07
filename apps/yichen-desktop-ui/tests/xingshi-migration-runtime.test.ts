import assert from "node:assert/strict";
import test from "node:test";
import { invokeMigrationUi } from "../src/platform/xingshi-migration-runtime.js";
import { decodeXingshiFormalBridgeRequest, XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE } from "../src/platform/xingshi-formal-runtime.js";

const operation = "1".repeat(64);
const candidate = "2".repeat(64);
const request = (action: string, payload: unknown) => ({ source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, version: 1, request_id: "migration-ui-1", action, payload });

test("migration native UI sends only click intent or exact displayed candidate, never target authority", async () => {
  const calls: Array<{ command: string; args: Record<string, unknown> }> = [];
  const invoke = async (command: string, args: Record<string, unknown>) => { calls.push({ command, args }); return { completed: false }; };
  await invokeMigrationUi("migration_import", { click_key: "migration-123" }, invoke);
  await invokeMigrationUi("migration_confirm", { operation_id: operation, candidate_sha256: candidate, password: "synthetic-password" }, invoke);
  await invokeMigrationUi("migration_confirm", { operation_id: operation, candidate_sha256: candidate, password: "" }, invoke);
  assert.deepEqual(calls, [
    { command: "xingshi_migration_import", args: { clickKey: "migration-123" } },
    { command: "xingshi_migration_confirm", args: { operationId: operation, expectedCandidateSha256: candidate, password: "synthetic-password" } },
    { command: "xingshi_migration_confirm", args: { operationId: operation, expectedCandidateSha256: candidate, password: "" } },
  ]);
});

test("migration UI decoder rejects paths, forged owner selectors and missing candidate binding", () => {
  const payload = { operation_id: operation, candidate_sha256: candidate, password: "synthetic-password" };
  assert.equal(decodeXingshiFormalBridgeRequest(request("migration_confirm", payload)).status, "accepted");
  assert.equal(decodeXingshiFormalBridgeRequest(request("migration_confirm", { ...payload, password: "" })).status, "accepted");
  for (const extra of [{ workspace_id: "forged-target" }, { expected_target_generation: 20 }, { actor_person_id: "forged-core" }, { path: "I:\\private" }])
    assert.equal(decodeXingshiFormalBridgeRequest(request("migration_confirm", { ...payload, ...extra })).status, "rejected");
  assert.equal(decodeXingshiFormalBridgeRequest(request("migration_confirm", { operation_id: operation, password: "synthetic-password" })).status, "rejected");
  assert.equal(decodeXingshiFormalBridgeRequest(request("migration_import", { click_key: "migration-123" })).status, "accepted");
  assert.equal(decodeXingshiFormalBridgeRequest(request("migration_import", { click_key: "migration-123", path: "I:\\private" })).status, "rejected");
});
