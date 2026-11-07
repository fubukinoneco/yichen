import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { resolve } from "node:path";
import { BACKUP_UI_ACTIONS, invokeBackupUi, validBackupUiPayload, type BackupUiAction } from "../src/platform/xingshi-backup-runtime.js";
import { createXingshiFormalRuntime, decodeXingshiFormalBridgeRequest, dispatchXingshiFormalBridgeRequest,
  XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE, type XingshiFormalCommandInvoker } from "../src/platform/xingshi-formal-runtime.js";

const candidate = "b".repeat(64);
const request = (action: BackupUiAction, payload: unknown) => ({ source: XINGSHI_FORMAL_BRIDGE_REQUEST_SOURCE,
  version: 1, request_id: "backup-ui-fixture", action, payload });

test("backup UI uses five fixed native commands, not a generic Tauri relay or generation import", async () => {
  const calls: Array<{ tauri: string; protocol: string; payload: unknown }> = [];
  const invoke: XingshiFormalCommandInvoker = async <TRequest, TResponse>(tauri: string, protocol: string, payload: TRequest): Promise<TResponse> => {
    calls.push({ tauri, protocol, payload }); return { fixture: true } as TResponse;
  };
  for (const action of BACKUP_UI_ACTIONS) await invokeBackupUi(action, {}, invoke);
  assert.deepEqual(calls.map(value => value.tauri), ["xingshi_backup_reference_open", "xingshi_backup_reference",
    "xingshi_repair_owner", "xingshi_repair_proposals", "xingshi_repair_confirm"]);
  assert.deepEqual(calls.map(value => value.protocol), ["xingshi.backup.reference.open", "xingshi.backup.reference",
    "xingshi.repair.owner", "xingshi.repair.proposals", "xingshi.repair.confirm"]);
  assert.equal(calls.some(value => /migration_(import|confirm)/u.test(value.tauri)), false);
  const runtime = createXingshiFormalRuntime(invoke);
  const response = await dispatchXingshiFormalBridgeRequest(request("backup_reference_open", {}) as never, runtime);
  assert.equal(response.ok, true);
  assert.equal(calls.at(-1)?.tauri, "xingshi_backup_reference_open");
});

test("the actual shared producer fixture reaches only the matching strict reference and UI status consumers", () => {
  const fixture = JSON.parse(readFileSync(resolve("tests/fixtures/backup_repair_native_contract_v1.json"), "utf8")) as {
    requests: Array<{ operation: string; request: Record<string, unknown> }>;
  };
  let admitted = 0;
  for (const item of fixture.requests) {
    const action = item.operation === "xingshi.backup.reference" ? "backup_reference" : "repair_owner";
    const uiReadable = action === "backup_reference" || ["catalog", "probe", "proposal_status", "restore_status"].includes(String(item.request.action));
    assert.equal(validBackupUiPayload(action, item.request), uiReadable);
    assert.equal(decodeXingshiFormalBridgeRequest(request(action, item.request)).status, uiReadable ? "accepted" : "rejected");
    if (uiReadable) admitted += 1;
  }
  assert.ok(admitted >= 8);
});

test("UI confirmation binds the frozen candidate and rejects model approval, source paths, SQL and replacement preimages", () => {
  const payload = { proposal_id: "repair-fixture", candidate_sha256: candidate, actor_person_id: "native-actor", password: "single-use-secret" };
  assert.equal(validBackupUiPayload("repair_confirm", payload), true);
  assert.equal(decodeXingshiFormalBridgeRequest(request("repair_confirm", payload)).status, "accepted");
  for (const [key, value] of Object.entries({ approved: true, owner_person_id: "foreign", workspace_id: "foreign",
    incident_id: "foreign", generation: 42, expected_revision: 99, expected_current: { kind: "absent" }, sql: "SELECT 1", path: "C:/foreign" })) {
    assert.equal(validBackupUiPayload("repair_confirm", { ...payload, [key]: value }), false, key);
    assert.equal(decodeXingshiFormalBridgeRequest(request("repair_confirm", { ...payload, [key]: value })).status, "rejected", key);
  }
  assert.equal(validBackupUiPayload("backup_reference_open", { path: "C:/foreign.yxingshi" }), false);
  assert.equal(validBackupUiPayload("repair_owner", { action: "maintenance_propose", approved: true }), false);
  assert.equal(validBackupUiPayload("backup_reference", { action: "describe", reference_id: "reference", offset: 32, limit: 32 }), true);
  assert.equal(validBackupUiPayload("backup_reference", { action: "describe", reference_id: "reference", limit: 33 }), false);
});
