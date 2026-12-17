import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { createCompletionDrivenPoller } from "../src/platform/completion-driven-poller.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createRemoteCapabilityRuntime,
  RemoteWorkspaceConnectionState,
  remoteConnectionFailed,
} from "../src/platform/remote-capability-runtime.js";
import { createWorkspaceInterconnectRuntime } from "../src/platform/workspace-interconnect-runtime.js";
import { createWorkspaceRuntime } from "../src/platform/workspace-runtime.js";

const request = {
  workspace_id: "a".repeat(32),
  content_id: "server.conversation",
  action: "conversation.directory",
  effect: "read_only",
  arguments: {},
} as const;
const failure = new DesktopRuntimeError("remote.connection_timed_out", "trace");
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

test("connection failure classification excludes local and ordinary business errors", () => {
  for (const code of [
    "remote.connection_timed_out",
    "remote.request_send_failed",
    "remote.authentication_rejected",
    "remote.session_expired",
    "server.membership_required",
  ]) {
    assert.equal(
      remoteConnectionFailed(new DesktopRuntimeError(code, "trace")),
      true,
    );
  }
  for (const code of [
    "server.local_worker_unavailable",
    "server.conversation_request_invalid",
    "server.permission_denied",
    "remote.capability_request_invalid",
    "remote.capability_not_available",
    "server.policy_generation_changed",
  ]) {
    assert.equal(
      remoteConnectionFailed(new DesktopRuntimeError(code, "trace")),
      false,
    );
  }
  assert.equal(
    remoteConnectionFailed(new Error("remote.connection_timed_out")),
    false,
  );
});

test("failed workspace blocks later automatic IPC without stopping other workspaces", async () => {
  let calls = 0;
  const runtime = createRemoteCapabilityRuntime(async () => {
    calls += 1;
    throw failure;
  });
  await assert.rejects(runtime.invoke(request), (error) => error === failure);
  await assert.rejects(runtime.invoke(request), (error) => error === failure);
  assert.equal(calls, 1);
  await assert.rejects(
    runtime.invoke({ ...request, workspace_id: "b".repeat(32) }),
  );
  assert.equal(calls, 2);
});

test("ordinary remote business failures remain retryable without pausing", async () => {
  let calls = 0;
  const runtime = createRemoteCapabilityRuntime(async () => {
    calls += 1;
    throw new DesktopRuntimeError(
      "server.conversation_request_invalid",
      "trace",
    );
  });
  await assert.rejects(runtime.invoke(request));
  await assert.rejects(runtime.invoke(request));
  assert.equal(calls, 2);
  assert.equal(runtime.connectionState?.isPaused(request.workspace_id), false);
});

test("paused polling clears timers and resumes only after explicit connect", async () => {
  const state = new RemoteWorkspaceConnectionState();
  let calls = 0;
  const timers = new Set<() => void>();
  const poller = createCompletionDrivenPoller(
    async () => {
      calls += 1;
    },
    8_000,
    {
      setTimeout(callback) {
        timers.add(callback);
        return callback;
      },
      clearTimeout(timer) {
        timers.delete(timer as () => void);
      },
    },
    state.polling(request.workspace_id),
  );
  poller.start(false);
  assert.equal(timers.size, 1);
  await assert.rejects(
    state.run(request.workspace_id, async () => {
      throw failure;
    }),
  );
  assert.equal(timers.size, 0);
  await poller.refresh();
  assert.equal(calls, 0);
  state.resume(request.workspace_id);
  await settle();
  assert.equal(calls, 1);
  assert.equal(timers.size, 1);
  poller.stop();
  state.resume(request.workspace_id);
  assert.equal(timers.size, 0);
});

test("snapshot never resumes a failed connection and reconnect only resumes its target", async () => {
  const state = new RemoteWorkspaceConnectionState();
  for (const id of ["a", "b"])
    await assert.rejects(
      state.run(id, async () => {
        throw failure;
      }),
    );
  const commands: string[] = [];
  const runtime = createWorkspaceInterconnectRuntime(
    async <TRequest, TResponse>(
      command: string,
      _protocol: string,
      _payload: TRequest,
    ) => {
      commands.push(command);
      return {
        workspaces: {
          entries: [
            { workspace_id: "a", connection_state: "connected" },
            { workspace_id: "b", connection_state: "connected" },
          ],
        },
      } as TResponse;
    },
    state,
  );
  await runtime.snapshot();
  assert.equal(state.isPaused("a"), true);
  await runtime.reconnect("a");
  assert.equal(state.isPaused("a"), false);
  assert.equal(state.isPaused("b"), true);
  assert.deepEqual(commands, [
    "workspace_interconnect_snapshot",
    "workspace_interconnect_reconnect",
  ]);
});

test("successful explicit connect refreshes a mounted view even without a prior failure", async () => {
  const state = new RemoteWorkspaceConnectionState();
  let calls = 0;
  const poller = createCompletionDrivenPoller(
    async () => {
      calls += 1;
    },
    8_000,
    undefined,
    state.polling("a"),
  );
  poller.start(false);
  try {
    await state.connect("a", async () => undefined);
    await settle();
    assert.equal(calls, 1);
    await state.connect("b", async () => undefined);
    await settle();
    assert.equal(calls, 1);
  } finally {
    poller.stop();
  }
});

test("connection updates during a read coalesce into one fresh read without overlap", async () => {
  const state = new RemoteWorkspaceConnectionState();
  let calls = 0;
  let complete!: () => void;
  const poller = createCompletionDrivenPoller(
    async () => {
      calls += 1;
      await new Promise<void>((resolve) => {
        complete = resolve;
      });
    },
    8_000,
    undefined,
    state.polling("a"),
  );
  poller.start();
  await settle();
  state.resume("a");
  state.resume("a");
  assert.equal(calls, 1);
  complete();
  await settle();
  assert.equal(calls, 2);
  state.resume("a");
  poller.stop();
  complete();
  await settle();
  assert.equal(calls, 2);
});

test("a subsequent failure cancels the pending post-connect refresh", async () => {
  const state = new RemoteWorkspaceConnectionState();
  let calls = 0;
  let complete!: () => void;
  const poller = createCompletionDrivenPoller(
    async () => {
      calls += 1;
      await new Promise<void>((resolve) => {
        complete = resolve;
      });
    },
    8_000,
    undefined,
    state.polling("a"),
  );
  poller.start();
  await settle();
  state.resume("a");
  await assert.rejects(
    state.run("a", async () => {
      throw failure;
    }),
  );
  complete();
  await settle();
  assert.equal(calls, 1);
  assert.equal(state.isPaused("a"), true);
  poller.stop();
});

test("explicit activation authenticates a paused cached projection before restoring polling", async () => {
  const state = new RemoteWorkspaceConnectionState();
  await assert.rejects(
    state.run("a", async () => {
      throw failure;
    }),
  );
  const commands: string[] = [];
  const runtime = createWorkspaceRuntime(
    async <TRequest, TResponse>(
      command: string,
      _protocol: string,
      _payload: TRequest,
    ) => {
      commands.push(command);
      assert.equal(state.isPaused("a"), true);
      return {
        entries: [],
        active_workspace_id: "a",
        schema_version: 1,
      } as TResponse;
    },
  );
  await runtime.activate("a", state);
  assert.deepEqual(commands, [
    "workspace_interconnect_reconnect",
    "workspace_switch",
  ]);
  assert.equal(state.isPaused("a"), false);
});

test("only a native cache miss may prepare a projection; ambiguous switches are not replayed", async () => {
  for (const failureCode of ["workspace.remote_projection_unavailable", "remote.response_receive_failed"]) {
    const commands: string[] = [];
    const runtime = createWorkspaceRuntime(async <TRequest, TResponse>(command: string, _name: string, _payload: TRequest) => {
      commands.push(command);
      if (commands.length === 1) throw new DesktopRuntimeError(failureCode, "trace");
      return {} as TResponse;
    });
    if (failureCode === "workspace.remote_projection_unavailable") {
      await runtime.activate("a");
      assert.deepEqual(commands, ["workspace_switch", "workspace_interconnect_reconnect", "workspace_switch"]);
    } else {
      await assert.rejects(runtime.activate("a"));
      assert.deepEqual(commands, ["workspace_switch"]);
    }
  }
});

test("failed explicit reconnect and stale in-flight failures cannot falsely restore or repause", async () => {
  const state = new RemoteWorkspaceConnectionState();
  let rejectPending!: (error: unknown) => void;
  const pending = state.run(
    "a",
    () =>
      new Promise<void>((_resolve, reject) => {
        rejectPending = reject;
      }),
  );
  state.resume("a");
  rejectPending(failure);
  await assert.rejects(pending);
  assert.equal(state.isPaused("a"), false);
  await assert.rejects(
    state.run("a", async () => {
      throw failure;
    }),
  );
  const runtime = createWorkspaceRuntime(async () => {
    throw failure;
  });
  await assert.rejects(runtime.activate("a", state));
  assert.equal(state.isPaused("a"), true);
});

test("identity-scoped bundle keeps local server runtime and another identity independent", async () => {
  const calls: string[] = [];
  const invoke = async <TRequest, TResponse>(
    command: string,
    _protocol: string,
    _payload: TRequest,
  ): Promise<TResponse> => {
    calls.push(command);
    throw failure;
  };
  const first = createAuthenticatedServerRuntimeBundle("first", invoke);
  const second = createAuthenticatedServerRuntimeBundle("second", invoke);
  assert.equal(first.personalConversation.connectionState, first.remoteCapability.connectionState);
  assert.notEqual(first.personalConversation.connectionState, second.personalConversation.connectionState);
  await assert.rejects(first.remoteCapability.invoke(request));
  await assert.rejects(first.remoteCapability.invoke(request));
  await assert.rejects(first.localServerCapability.invoke(request));
  await assert.rejects(first.localServerCapability.invoke(request));
  await assert.rejects(second.remoteCapability.invoke(request));
  assert.deepEqual(calls, [
    "workspace_remote_capability_invoke",
    "server_local_capability_invoke",
    "server_local_capability_invoke",
    "workspace_remote_capability_invoke",
  ]);
});

test("all blocking workspace network command wrappers enter a background worker", () => {
  const source = readFileSync(
    "apps/yichen-desktop/src-tauri/src/main.rs",
    "utf8",
  );
  for (const name of [
    "workspace_interconnect_join",
    "workspace_interconnect_prepare_server_join",
    "workspace_interconnect_reconnect",
    "workspace_interconnect_forget",
    "workspace_page",
    "workspace_activate",
    "workspace_remote_capability_invoke",
    "workspace_remote_resource_invoke",
  ]) {
    const start = source.indexOf(`async fn ${name}(`);
    assert.ok(start >= 0, `${name} must be async`);
    const wrapper = source.slice(
      start,
      source.indexOf("#[tauri::command]", start),
    );
    assert.match(wrapper, /spawn_blocking\(move \|\|/);
    assert.match(wrapper, /\.await/);
    assert.match(wrapper, /workspace\.interconnect_worker_unavailable/);
  }
});
