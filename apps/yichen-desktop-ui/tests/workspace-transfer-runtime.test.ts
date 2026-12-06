import assert from "node:assert/strict";
import test from "node:test";
import type { TransferTaskStatus, WorkspaceTransferQueuePage, WorkspaceTransferTaskView } from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { createWorkspaceTransferRuntime } from "../src/platform/workspace-transfer-runtime.js";
import { cancelDownloadAndReadOriginal, replaceTask, transferIsActive, transferStateLabels } from "../src/components/transfers/transfer-center-model.js";

function task(patch: Partial<TransferTaskStatus> = {}): TransferTaskStatus {
  return {
    identity: { protocol_version: 1, source_id: "source", transfer_id: "task", idempotency_key: "original-op" },
    category: "file", direction: "download", state: "transferring", total_bytes: 8, verified_bytes: 4, sent_bytes: 8,
    accepted_sequence: 5, revision: 3, display_name: null, owner: null, can_cancel: true, error: null,
    ...patch,
  };
}

function invoker(answer: unknown, calls: Array<Readonly<{ tauri: string; protocol: string; payload: unknown }>>) {
  return async <TRequest, TResponse>(tauri: string, protocol: string, payload: TRequest): Promise<TResponse> => {
    calls.push({ tauri, protocol, payload });
    return answer as TResponse;
  };
}

test("task reads use finite native commands and preserve an empty authorized page cursor", async () => {
  const calls: Array<Readonly<{ tauri: string; protocol: string; payload: unknown }>> = [];
  const page: WorkspaceTransferQueuePage = { workspace_id: "source", tasks: [], next_sequence: 51 };
  const runtime = createWorkspaceTransferRuntime(invoker(page, calls));
  const request = { workspace_id: "source", after_sequence: 0, limit: 50 };
  assert.deepEqual(await runtime.queue(request), page);
  assert.deepEqual(calls, [{ tauri: "workspace_transfer_queue", protocol: "workspace.transfer.queue", payload: request }]);
  for (const bad of [
    { ...page, workspace_id: "other" }, { ...page, next_sequence: 0 },
    { ...page, tasks: [task({ identity: { ...task().identity, source_id: "other" } })] },
    { ...page, tasks: [task(), task()] },
  ]) {
    await assert.rejects(createWorkspaceTransferRuntime(invoker(bad, [])).queue(request),
      (error: unknown) => error instanceof DesktopRuntimeError && error.code === "remote.response_binding_invalid");
  }
});

test("task receipt reads bind the complete original identity and never turn verified bytes into completion", async () => {
  const row = task({ verified_bytes: 8, state: "verifying" });
  const view: WorkspaceTransferTaskView = { workspace_id: "source", task: row, receipt: null };
  const request = { workspace_id: "source", identity: row.identity };
  assert.deepEqual(await createWorkspaceTransferRuntime(invoker(view, [])).query(request), view);
  assert.equal(transferStateLabels[row.state], "校验中");
  assert.equal(transferIsActive(row), true);
  assert.equal(transferIsActive(task({ state: "disconnected" })), true,
    "the view still reads the original task while native recovery runs");
  assert.equal(transferIsActive(task({ state: "effect_uncertain" })), true);
  assert.equal(transferIsActive(task({ state: "paused" })), false);
  assert.equal(transferIsActive(task({ state: "failed" })), false,
    "expired terminal work stops active polling but keeps its historical row");
  assert.equal(row.owner, null);
  for (const bad of [
    { ...view, task: task({ state: "completed", verified_bytes: 8 }) },
    { ...view, task: task({ identity: { ...row.identity, idempotency_key: "different-op" } }) },
    { ...view, receipt: { size_bytes: 7, sha256: "a".repeat(64) } },
  ]) {
    await assert.rejects(createWorkspaceTransferRuntime(invoker(bad, [])).query(request));
  }
  assert.deepEqual(replaceTask([row], task({ revision: 2, state: "admitted" })), [row]);
});

test("unknown download cancellation reads the same task once without replaying a mutation", async () => {
  const calls: string[] = [];
  const row = task();
  const request = { workspace_id: "source", identity: row.identity, expected_revision: row.revision };
  const unknown = new DesktopRuntimeError("remote.mutation_effect_uncertain", "test");
  const runtime = {
    queue: async () => ({ workspace_id: "source", tasks: [], next_sequence: null }),
    cancelDownload: async (actual: typeof request): Promise<WorkspaceTransferTaskView> => {
      assert.deepEqual(actual, request); calls.push("cancel"); throw unknown;
    },
    query: async (actual: { workspace_id: string; identity: typeof row.identity }): Promise<WorkspaceTransferTaskView> => {
      assert.deepEqual(actual, { workspace_id: "source", identity: row.identity }); calls.push("query");
      return { workspace_id: "source", task: task({ revision: 4, state: "cancelled", can_cancel: false }), receipt: null };
    },
  };
  const result = await cancelDownloadAndReadOriginal(runtime, request);
  assert.equal(result.view.task.state, "cancelled");
  assert.equal(result.error, null);
  assert.deepEqual(calls, ["cancel", "query"]);
  calls.length = 0;
  runtime.query = async () => { calls.push("query"); return { workspace_id: "source", task: row, receipt: null }; };
  const stillUnknown = await cancelDownloadAndReadOriginal(runtime, request);
  assert.equal(stillUnknown.error, unknown);
  assert.equal(stillUnknown.view.task.state, "transferring");
  assert.deepEqual(calls, ["cancel", "query"]);
});

test("native private upload and download cancellation keep the original command and exact cancelled revision", async () => {
  for (const direction of ["upload", "download"] as const) {
    const row = task({ direction });
    const calls: Array<Readonly<{ tauri: string; protocol: string; payload: unknown }>> = [];
    const cancelled: WorkspaceTransferTaskView = { workspace_id: "source",
      task: { ...row, state: "cancelled", revision: row.revision + 1, can_cancel: false }, receipt: null };
    const request = { workspace_id: "source", identity: row.identity, expected_revision: row.revision };
    assert.deepEqual(await createWorkspaceTransferRuntime(invoker(cancelled, calls)).cancelDownload(request), cancelled);
    assert.deepEqual(calls, [{ tauri: "workspace_transfer_cancel_download", protocol: "workspace.transfer.cancel_download", payload: request }]);
    const live = { ...cancelled, task: row };
    assert.deepEqual(await createWorkspaceTransferRuntime(invoker(live, [])).query(request), live);
    for (const changed of [live, { ...cancelled, task: { ...cancelled.task, revision: row.revision } },
      { ...cancelled, task: { ...cancelled.task, direction: "local_copy" as const } },
      { ...cancelled, task: { ...cancelled.task, can_cancel: true } }]) {
      await assert.rejects(createWorkspaceTransferRuntime(invoker(changed, [])).cancelDownload(request));
    }
    await assert.rejects(createWorkspaceTransferRuntime(invoker({ ...cancelled, receipt: { size_bytes: row.total_bytes, sha256: "a".repeat(64) } }, [])).query(request));
    for (const state of ["committing", "effect_uncertain"] as const) {
      await assert.rejects(createWorkspaceTransferRuntime(invoker({ ...live, task: { ...row, state } }, [])).query(request));
    }
  }
});
