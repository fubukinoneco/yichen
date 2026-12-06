import assert from "node:assert/strict";
import test from "node:test";

import {
  type AuthenticatedServerCommandInvoker,
  createAuthenticatedServerRuntimeBundle,
} from "../src/platform/authenticated-server-runtime-bundle.js";
import {
  createForumOwnerRuntime,
  type ForumOwnerCommandInvoker,
} from "../src/platform/forum-owner-runtime.js";
import {
  createInterconnectNetworkRuntime,
  type InterconnectNetworkCommandInvoker,
} from "../src/platform/interconnect-network-runtime.js";
import {
  createPersonalDeviceControlRuntime,
  type PersonalDeviceCommandInvoker,
} from "../src/platform/personal-device-control-runtime.js";
import {
  createServerInitializationRuntime,
  type ServerInitializationCommandInvoker,
} from "../src/platform/server-init-runtime.js";
import { createServerWorldRuntime } from "../src/platform/server-pixel-room-world-runtime.js";
import {
  createWorkspaceInterconnectRuntime,
  type WorkspaceInterconnectCommandInvoker,
} from "../src/platform/workspace-interconnect-runtime.js";

test("server control automatic reads coalesce only while a request is pending", async () => {
  await assertSingleflight(
    (invoke) => createServerInitializationRuntime(invoke).readiness,
  );
  await assertSingleflight(
    (invoke) => createInterconnectNetworkRuntime(invoke).status,
  );
  await assertSingleflight(
    (invoke) => createPersonalDeviceControlRuntime(invoke).snapshot,
  );
  await assertSingleflight(
    (invoke) => createForumOwnerRuntime(invoke).snapshot,
  );
  await assertSingleflight(
    (invoke) => createWorkspaceInterconnectRuntime(invoke).snapshot,
  );
});

test("server read singleflight is owned by one authenticated runtime bundle", async () => {
  const firstPending = deferred<unknown>();
  const secondPending = deferred<unknown>();
  let firstCalls = 0;
  let secondCalls = 0;
  const first = createAuthenticatedServerRuntimeBundle(
    "first-login",
    invokerFor(firstPending.promise, () => {
      firstCalls += 1;
    }),
    async () => () => undefined,
  );
  const second = createAuthenticatedServerRuntimeBundle(
    "second-login",
    invokerFor(secondPending.promise, () => {
      secondCalls += 1;
    }),
    async () => () => undefined,
  );

  const firstWorkspaceRead = first.workspaceInterconnect.snapshot();
  assert.strictEqual(
    first.personalDeviceControl.snapshot(),
    firstWorkspaceRead,
    "personal and workspace views in one login must share their pending read",
  );
  const secondWorkspaceRead = second.workspaceInterconnect.snapshot();
  assert.notStrictEqual(
    secondWorkspaceRead,
    firstWorkspaceRead,
    "a new login must never reuse the prior login's pending promise",
  );
  assert.equal(firstCalls, 1);
  assert.equal(secondCalls, 1);

  firstPending.resolve({});
  secondPending.resolve({});
  await Promise.all([firstWorkspaceRead, secondWorkspaceRead]);
});

test("server health fallback cache does not cross authenticated bundles", async () => {
  const workspaceId = "a".repeat(32);
  const cachedHealth = {
    status: "healthy",
    checked_at_unix_ms: 10,
  };
  const first = createAuthenticatedServerRuntimeBundle(
    "first-login",
    resolvedInvoker({
      initialized: true,
      workspace_id: workspaceId,
      health: cachedHealth,
    }),
    async () => () => undefined,
  );
  const second = createAuthenticatedServerRuntimeBundle(
    "second-login",
    resolvedInvoker({
      initialized: true,
      workspace_id: workspaceId,
      health: null,
    }),
    async () => () => undefined,
  );

  assert.deepEqual((await first.serverControl.snapshot()).health, cachedHealth);
  assert.equal((await second.serverControl.snapshot()).health, null);
});

test("capability and pixel room runtimes never cross authenticated bundle instances", async () => {
  const firstPending = deferred<unknown>();
  const secondPending = deferred<unknown>();
  let firstCalls = 0;
  let secondCalls = 0;
  const first = createAuthenticatedServerRuntimeBundle(
    "same-identity",
    invokerFor(firstPending.promise, () => {
      firstCalls += 1;
    }),
    async () => () => undefined,
  );
  const second = createAuthenticatedServerRuntimeBundle(
    "same-identity",
    invokerFor(secondPending.promise, () => {
      secondCalls += 1;
    }),
    async () => () => undefined,
  );

  const firstPage = first.localServerCapability.page();
  assert.strictEqual(first.localServerCapability.page(), firstPage);
  const secondPage = second.localServerCapability.page();
  assert.notStrictEqual(secondPage, firstPage);
  assert.equal(firstCalls, 1);
  assert.equal(secondCalls, 1);
  assert.notEqual(first.runtimeScope, second.runtimeScope);
  assert.equal(first.remotePixelRoom.capability, first.remoteCapability);
  assert.equal(
    first.localServerPixelRoom.capability,
    first.localServerCapability,
  );
  assert.notEqual(
    first.remotePixelRoom.runtimeKey,
    second.remotePixelRoom.runtimeKey,
  );
  assert.notEqual(
    first.localServerPixelRoom.runtimeKey,
    second.localServerPixelRoom.runtimeKey,
  );

  const firstPixel = createServerWorldRuntime(
    "a".repeat(32),
    first.remotePixelRoom,
  );
  const secondPixel = createServerWorldRuntime(
    "a".repeat(32),
    second.remotePixelRoom,
  );
  assert.notStrictEqual(firstPixel, secondPixel);
  firstPixel.dispose();
  secondPixel.dispose();

  firstPending.resolve(null);
  secondPending.resolve(null);
  await Promise.all([firstPage, secondPage]);
});

test("each authenticated capability runtime invokes only its own command port", async () => {
  const calls: string[] = [];
  const createInvoker =
    (owner: string): AuthenticatedServerCommandInvoker =>
    <TRequest, TResponse>(
      _tauriCommand: string,
      protocolCommand: string,
      _payload: TRequest,
    ): Promise<TResponse> => {
      calls.push(`${owner}:${protocolCommand}`);
      return Promise.resolve({ owner } as TResponse);
    };
  const first = createAuthenticatedServerRuntimeBundle(
    "same-identity",
    createInvoker("first"),
    async () => () => undefined,
  );
  const second = createAuthenticatedServerRuntimeBundle(
    "same-identity",
    createInvoker("second"),
    async () => () => undefined,
  );
  const request = {
    workspace_id: "a".repeat(32),
    content_id: "server.conversation",
    action: "conversation.directory",
    effect: "read_only" as const,
    arguments: {},
  };

  assert.deepEqual(await first.remoteCapability.invoke(request), {
    owner: "first",
  });
  assert.deepEqual(await second.remoteCapability.invoke(request), {
    owner: "second",
  });
  assert.deepEqual(calls, [
    "first:workspace.remote_capability.invoke",
    "second:workspace.remote_capability.invoke",
  ]);
});

async function assertSingleflight(
  createRead: (
    invoke: ServerInitializationCommandInvoker &
      InterconnectNetworkCommandInvoker &
      PersonalDeviceCommandInvoker &
      ForumOwnerCommandInvoker &
      WorkspaceInterconnectCommandInvoker,
  ) => () => Promise<unknown>,
): Promise<void> {
  const pending = deferred<unknown>();
  let calls = 0;
  const invoke = <TRequest, TResponse>(
    _tauriCommand: string,
    _protocolCommand: string,
    _payload: TRequest,
  ): Promise<TResponse> => {
    calls += 1;
    return pending.promise as Promise<TResponse>;
  };
  const read = createRead(invoke);
  const first = read();
  const second = read();
  assert.equal(first, second);
  assert.equal(calls, 1);

  pending.resolve({});
  await first;
  await read();
  assert.equal(calls, 2, "a settled read must not become a stale result cache");
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

function invokerFor(
  response: Promise<unknown>,
  onCall: () => void,
): AuthenticatedServerCommandInvoker {
  return <TRequest, TResponse>(
    _tauriCommand: string,
    _protocolCommand: string,
    _payload: TRequest,
  ): Promise<TResponse> => {
    onCall();
    return response as Promise<TResponse>;
  };
}

function resolvedInvoker(response: unknown): AuthenticatedServerCommandInvoker {
  return <TRequest, TResponse>(
    _tauriCommand: string,
    _protocolCommand: string,
    _payload: TRequest,
  ): Promise<TResponse> => Promise.resolve(response as TResponse);
}
