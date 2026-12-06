import assert from "node:assert/strict";
import test from "node:test";

import {
  createWorkspaceResourceRuntime,
  LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND,
  LOCAL_SERVER_RESOURCE_TAURI_COMMAND,
  REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND,
  REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND,
} from "../src/platform/workspace-resource-runtime.js";

test("workspace resources keep hosted and remote transports distinct", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const invoke = async <TRequest, TResponse>(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ): Promise<TResponse> => {
    calls.push({ tauri, protocol, payload });
    return { data: {} } as TResponse;
  };
  const request = {
    workspace_id: "a".repeat(32),
    content_id: "server.pixel_room",
    operation: "pixel_room.asset.describe",
    effect: "read_only",
    arguments: { asset_id: "b".repeat(32) },
  } as const;

  await createWorkspaceResourceRuntime(
    REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND,
    REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND,
    invoke,
  ).invoke(request);
  await createWorkspaceResourceRuntime(
    LOCAL_SERVER_RESOURCE_TAURI_COMMAND,
    LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND,
    invoke,
  ).invoke(request);

  assert.deepEqual(calls, [
    {
      tauri: "workspace_remote_resource_invoke",
      protocol: "workspace.remote_resource.invoke",
      payload: request,
    },
    {
      tauri: "server_local_resource_invoke",
      protocol: "server.local_resource.invoke",
      payload: request,
    },
  ]);
});
