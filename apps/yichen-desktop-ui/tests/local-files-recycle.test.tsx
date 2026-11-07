import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { LocalFileEffectReceipt, LocalFileEntryView } from "../../../.tmp/yichen-contracts/index.js";
import { createNativeLocalFilesRecycleRuntime, checkedRecyclePage, checkedRecyclePurge,
  type LocalFileRecycleEntry, type LocalFileRecyclePurgeView, type LocalFilesRecyclePort } from "../src/platform/local-files-recycle-runtime.js";
import { LocalFilesRecycleController } from "../src/modules/local-files/local-files-recycle-controller.js";
import { LocalFilesPendingReferences } from "../src/modules/local-files/local-files-pending-reference.js";
import { LocalFilesRecycle, freshRecycleDestination, recyclePurgeConfirmation, recyclePurgeText } from "../src/modules/local-files/local-files-recycle.js";
import { LocalConfirmationLayer } from "../src/ui/confirmation-layer.js";

const op = "1".repeat(32);
const entry: LocalFileRecycleEntry = { recycle_id: "a".repeat(64), operation_id: "delete.original", root_id: "root",
  name: "资料 <file>.txt", revision: "b".repeat(64), kind: "file", original_location: "I:\\owned\\资料 <file>.txt", availability: "available" };
function effect(state: LocalFileEffectReceipt["state"] = "applied"): LocalFileEffectReceipt {
  return { operation_id: op, state, accepted_sequence: 7, failure: state === "rejected" ? "conflict" : null, entry: null, recycle_id: null };
}
function purge(state: "running" | "completed" | "partial" | "cancelled" | "reconcile_required" = "running"): LocalFileRecyclePurgeView {
  const progress = { manifested: 4, removed: state === "completed" ? 4 : 2, inventory_complete: true };
  const outcome = state === "running" ? null : state === "completed" ? { state, removed: 4, quarantined_metadata: 0 } as const
    : state === "reconcile_required" ? { state } as const : { state, removed: 2, manifested: 4, remaining_revision: "d".repeat(64),
      ...(state === "partial" ? { reason: "read_only" as const } : {}) };
  return { revision: "c".repeat(64), receipt: { effect: effect(state === "running" ? "effect_started" : state === "reconcile_required" ? "reconcile_required" : "applied"),
    progress, outcome: outcome as LocalFileRecyclePurgeView["receipt"]["outcome"], cancellation_requested: false } };
}
function fixture(overrides: Partial<LocalFilesRecyclePort> = {}) {
  const calls: Array<{ command: string; request?: unknown }> = [];
  const runtime: LocalFilesRecyclePort = { source: "native_owner",
    list: async (after, limit) => { calls.push({ command: "list", request: { after, limit } }); return { entries: [entry], next_cursor: null }; },
    restoreOriginal: async request => { calls.push({ command: "restore-original", request }); return effect(); },
    restore: async request => { calls.push({ command: "restore-selected", request }); return effect(); },
    purge: async request => { calls.push({ command: "purge", request }); return purge("completed"); },
    lookupEffect: async operationId => { calls.push({ command: "lookup-effect", request: operationId }); return null; },
    lookupPurge: async operationId => { calls.push({ command: "lookup-purge", request: operationId }); return null; },
    cancelPurge: async (operationId, revision) => { calls.push({ command: "cancel", request: { operationId, revision } }); return purge(); }, ...overrides };
  return { runtime, calls };
}
function references() {
  let raw: string | null = null;
  const storage = { read: () => raw, write: (value: string) => { raw = value; } };
  return { storage, refs: new LocalFilesPendingReferences(storage) };
}

test("restore destination refreshes the same light directory before its first effect and rejects changed or missing authority", async () => {
  const display: LocalFileEntryView = { entry_ref: "display", display_name: "Folder", kind: "directory",
    revision: "r1", byte_length: null, allowed_actions: [], display_selector: "signed-display" };
  const fresh: LocalFileEntryView = { ...display, entry_ref: "e".repeat(64), allowed_actions: ["move_rename"] };
  let count = 0;
  assert.equal(await freshRecycleDestination(display, async () => { count += 1; return fresh; }), fresh);
  assert.equal(count, 1);
  assert.equal(await freshRecycleDestination(display, async () => null), null);
  assert.equal(await freshRecycleDestination(display, async () => ({ ...fresh, revision: "r2" })), null);
  assert.equal(await freshRecycleDestination(display, async () => ({ ...fresh, display_selector: "other-directory" })), null);
  assert.equal(await freshRecycleDestination(display, async () => ({ ...fresh, allowed_actions: [] })), null);
  assert.equal(await freshRecycleDestination(display, undefined), null);
  await assert.rejects(freshRecycleDestination(display, async () => { throw new Error("worker unavailable"); }));
});

test("native recycle commands use owner-resolved routes and exact original operations, never paths or a remote actor", async () => {
  const calls: Array<{ command: string; args: Record<string, unknown> }> = [];
  const runtime = createNativeLocalFilesRecycleRuntime(async <T,>(command: string, args: Record<string, unknown>): Promise<T> => {
    calls.push({ command, args });
    return (command === "local_files_recycle_list" ? { entries: [entry], next_cursor: null }
      : command.includes("purge") ? purge("partial") : effect()) as T;
  });
  const request = { operation_id: op, recycle_id: entry.recycle_id, expected_revision: entry.revision };
  await runtime.list(null, 32); await runtime.restoreOriginal(request);
  await runtime.restore({ ...request, parent_ref: "e".repeat(64), name: "returned.txt" });
  await runtime.purge(request); await runtime.lookupPurge(op); await runtime.cancelPurge(op, "c".repeat(64)); await runtime.lookupEffect(op);
  assert.deepEqual(calls.map(call => call.command), ["local_files_recycle_list", "local_files_recycle_restore_original", "local_files_recycle_restore",
    "local_files_recycle_purge", "local_files_recycle_purge_lookup", "local_files_recycle_purge_cancel", "local_files_lookup_effect"]);
  assert.deepEqual(calls[1]!.args, { request }); assert.deepEqual(calls[4]!.args, { operationId: op });
  assert.deepEqual(calls[5]!.args, { operationId: op, expectedRevision: "c".repeat(64) });
  assert.equal(JSON.stringify(calls).includes(entry.original_location), false);
  for (const call of calls) assert.equal(Object.keys(call.args).some(key => ["owner", "actor", "workspaceId", "path"].includes(key)), false);
});

test("recycle responses bind bounded catalog rows, finite partial progress and same-operation outcomes", () => {
  assert.equal(checkedRecyclePage({ entries: [entry], next_cursor: null }, 32).entries.length, 1);
  assert.throws(() => checkedRecyclePage({ entries: [entry, entry], next_cursor: null }, 32));
  assert.throws(() => checkedRecyclePage({ entries: [entry], next_cursor: "f".repeat(64) }, 32));
  assert.throws(() => checkedRecyclePage({ entries: Array(33).fill(entry), next_cursor: null }, 32));
  for (const state of ["completed", "partial", "cancelled", "reconcile_required"] as const) assert.equal(checkedRecyclePurge(purge(state), op).receipt.outcome?.state, state);
  const partial = purge("partial");
  assert.throws(() => checkedRecyclePurge({ ...partial, receipt: { ...partial.receipt, progress: { ...partial.receipt.progress, removed: 3 } } }, op));
  assert.throws(() => checkedRecyclePurge({ ...partial, receipt: { ...partial.receipt, effect: { ...partial.receipt.effect, operation_id: "other" } } }, op));
  assert.throws(() => checkedRecyclePurge({ ...partial, receipt: { ...partial.receipt, outcome: null } }, op));
});

test("restore defaults original location, explicit destinations are current controlled references, unsupported evidence cannot dispatch", async () => {
  const { runtime, calls } = fixture(); const controller = new LocalFilesRecycleController(runtime, () => op);
  await controller.load(); assert.equal(await controller.submit(entry, "restore"), true);
  assert.deepEqual(calls.find(call => call.command === "restore-original")?.request,
    { operation_id: op, recycle_id: entry.recycle_id, expected_revision: entry.revision });
  assert.equal(await controller.submit(entry, "restore", { parent_ref: "path-not-cap", name: "x" }), false);
  assert.equal(await controller.submit(entry, "restore", { parent_ref: "e".repeat(64), name: "../x" }), false);
  assert.equal(await controller.submit(entry, "restore", { parent_ref: "e".repeat(64), name: "returned.txt" }), true);
  assert.equal(calls.filter(call => call.command === "restore-selected").length, 1);
  const unavailable = fixture({ list: async () => ({ entries: [{ ...entry, availability: "unsupported_evidence" }], next_cursor: null }) });
  const old = new LocalFilesRecycleController(unavailable.runtime, () => op); await old.load();
  assert.equal(await old.submit({ ...entry, availability: "unsupported_evidence" }, "restore"), false);
  assert.equal(await old.submit({ ...entry, availability: "unsupported_evidence" }, "purge"), false); assert.equal(unavailable.calls.length, 0);
  assert.throws(() => new LocalFilesRecycleController({ ...runtime, source: "remote" } as unknown as LocalFilesRecyclePort));
});

test("closed observers do not cancel accepted purge; durable reference clears only after the real original receipt", async () => {
  let settle!: (value: LocalFileRecyclePurgeView) => void;
  const { runtime, calls } = fixture({ purge: request => { calls.push({ command: "purge", request }); return new Promise(resolve => { settle = resolve; }); } });
  const persisted = references(); const controller = new LocalFilesRecycleController(runtime, () => op, persisted.refs, "native:recycle");
  await controller.load(); const detach = controller.subscribe(() => {}); const accepted = controller.submit(entry, "purge");
  detach(); assert.equal(controller.canRelease(), false); assert.equal(persisted.refs.get("native:recycle")?.operationId, op);
  assert.equal(calls.some(call => call.command === "cancel"), false);
  settle(purge("completed")); assert.equal(await accepted, true);
  assert.equal(controller.snapshot().pending, null); assert.equal(persisted.refs.get("native:recycle"), null);
  assert.equal(calls.filter(call => call.command === "purge").length, 1);
});

test("lost and unknown purge results query only the original operation and never resend or reinterpret absence", async () => {
  const { runtime, calls } = fixture({ purge: async request => { calls.push({ command: "purge", request }); throw new Error("lost reply"); },
    lookupPurge: async operationId => { calls.push({ command: "lookup-purge", request: operationId }); return null; } });
  const persisted = references(); const first = new LocalFilesRecycleController(runtime, () => op, persisted.refs, "native:recycle");
  await first.load(); assert.equal(await first.submit(entry, "purge"), false);
  const reopened = new LocalFilesRecycleController(runtime, () => assert.fail("must not allocate another operation"),
    new LocalFilesPendingReferences(persisted.storage), "native:recycle");
  assert.equal(reopened.snapshot().pending?.operationId, op); assert.equal(await reopened.query(), false);
  assert.equal(await reopened.submit(entry, "purge"), false);
  const unknown = fixture({ lookupPurge: async operationId => { calls.push({ command: "lookup-purge", request: operationId }); return purge("reconcile_required"); } });
  const result = new LocalFilesRecycleController(unknown.runtime, () => assert.fail("no resend"), new LocalFilesPendingReferences(persisted.storage), "native:recycle");
  assert.equal(await result.query(), false); await result.cancel();
  assert.equal(result.snapshot().pending?.operationId, op); assert.equal(result.snapshot().purge?.receipt.outcome?.state, "reconcile_required");
  assert.equal(calls.filter(call => call.command === "purge").length, 1); assert.equal(unknown.calls.some(call => call.command === "cancel"), false);
  assert.ok(calls.filter(call => call.command === "lookup-purge").every(call => call.request === op));
});

test("cancellation uses the queried receipt revision while submission is running and preserves irreversible partial counts", async () => {
  let settle!: (value: LocalFileRecyclePurgeView) => void;
  const { runtime, calls } = fixture({ purge: request => { calls.push({ command: "purge", request }); return new Promise(resolve => { settle = resolve; }); },
    lookupPurge: async operationId => { calls.push({ command: "lookup-purge", request: operationId }); return purge(); },
    cancelPurge: async (operationId, revision) => { calls.push({ command: "cancel", request: { operationId, revision } });
      const current = purge(); return { ...current, receipt: { ...current.receipt, cancellation_requested: true } }; } });
  const controller = new LocalFilesRecycleController(runtime, () => op); await controller.load(); const accepted = controller.submit(entry, "purge");
  await controller.cancel(); assert.equal(controller.snapshot().submitting, true); assert.equal(controller.snapshot().purge?.receipt.cancellation_requested, true);
  assert.deepEqual(calls.find(call => call.command === "cancel")?.request, { operationId: op, revision: "c".repeat(64) });
  settle(purge("cancelled")); assert.equal(await accepted, true); assert.equal(controller.snapshot().purge?.receipt.progress.removed, 2);
  assert.match(recyclePurgeText(controller.snapshot().purge!), /已清理部分无法恢复/);
  assert.match(recyclePurgeText(purge("partial")), /部分完成.*2 \/ 4.*只读/); assert.doesNotMatch(recyclePurgeText(purge("partial")), /清理完成/);
});

test("owner recycle dialog uses metadata-only pages, unavailable evidence labels and explicit irreversible confirmation", async () => {
  const { runtime } = fixture({ list: async () => ({ entries: [entry, { ...entry, recycle_id: "f".repeat(64), availability: "unsupported_evidence" }], next_cursor: null }) });
  const controller = new LocalFilesRecycleController(runtime, () => op); await controller.load();
  const html = renderToStaticMarkup(<LocalFilesRecycle controller={controller} destination={null} location="此电脑" onClose={() => {}} onRestored={() => {}} />);
  assert.match(html, /aria-label="应用回收区"/); assert.match(html, /名称与原位置/); assert.match(html, /缺少恢复凭据/);
  assert.match(html, /资料 &lt;file&gt;\.txt/); assert.match(html, /aria-label="恢复到原位置" disabled=""/);
  const confirmation = renderToStaticMarkup(<LocalConfirmationLayer model={recyclePurgeConfirmation(entry)} busy={false} error={null}
    onCancel={() => {}} onConfirm={() => {}} />);
  assert.match(confirmation, /data-risk="destructive"/); assert.match(confirmation, /永久删除后无法恢复/);
  assert.equal(confirmation.includes("data-target-id="), false);
});
