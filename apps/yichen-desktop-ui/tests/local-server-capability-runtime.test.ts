import assert from "node:assert/strict";
import test from "node:test";

import type {
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  createLocalServerCapabilityRuntime,
  type LocalServerCapabilityCommandInvoker,
} from "../src/platform/local-server-capability-runtime.js";

test("local server runtime coalesces page reads without creating a workspace projection", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const pending: {
    resolvePage?: (page: WorkspacePageDeclaration | null) => void;
  } = {};
  const invoke: LocalServerCapabilityCommandInvoker = <TRequest, TResponse>(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return new Promise<WorkspacePageDeclaration | null>((resolve) => {
      pending.resolvePage = resolve;
    }) as Promise<TResponse>;
  };
  const runtime = createLocalServerCapabilityRuntime(invoke);

  const first = runtime.page();
  const second = runtime.page();
  assert.strictEqual(first, second);
  assert.deepEqual(calls, [
    {
      tauri: "server_local_workspace_page",
      protocol: "server.local_workspace_page",
      payload: {},
    },
  ]);
  assert.ok(pending.resolvePage);
  pending.resolvePage(null);
  assert.equal(await first, null);

  const third = runtime.page();
  assert.notStrictEqual(third, first);
  assert.equal(calls.length, 2);
});

test("local server runtime invokes the server authority with the original capability request", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const expected = {
    content_id: "server.forum",
    action: "forum.boards.list",
    effect: "read_only",
    data: { boards: [] },
  } as WorkspaceRemoteCapabilityInvokeResult;
  const runtime = createLocalServerCapabilityRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ) => {
      calls.push({ tauri, protocol, payload });
      return expected as TResponse;
    },
  );
  const request = {
    workspace_id: "a".repeat(32),
    content_id: "server.forum",
    action: "forum.boards.list",
    effect: "read_only",
    arguments: {},
  } as const;

  assert.strictEqual(await runtime.invoke(request), expected);
  assert.deepEqual(calls, [
    {
      tauri: "server_local_capability_invoke",
      protocol: "server.local_capability.invoke",
      payload: request,
    },
  ]);
});
