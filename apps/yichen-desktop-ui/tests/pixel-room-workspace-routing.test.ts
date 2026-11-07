import assert from "node:assert/strict";
import test from "node:test";

import type { WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import { pixelRoomWorkspaceMode } from "../src/modules/pixel-room/pixel-room-workspace-surface.js";
import { SERVER_PIXEL_ROOM_CONTENT_ID } from "../src/platform/server-pixel-room-ports.js";
import {
  createWorkspaceResourceRuntime,
  type WorkspaceResourceInvokeRequest,
} from "../src/platform/workspace-resource-runtime.js";

test("personal room ownership is independent of an open server service", () => {
  const personal = {
    ...serverPage(true),
    kind: "local_personal" as const,
    workspace_id: "personal-workspace",
  };
  assert.equal(pixelRoomWorkspaceMode(personal), "personal");
  assert.equal(personal.workspace_id, "personal-workspace");
  assert.equal(
    pixelRoomWorkspaceMode({ ...personal, fixed_modules: [] }),
    "personal",
  );
});

test("only explicit server pages select a server room, including unpublished pages", () => {
  assert.equal(pixelRoomWorkspaceMode(serverPage(true)), "server");
  assert.equal(pixelRoomWorkspaceMode(serverPage(false)), "server");
});

test("trusted personal devices retain the peer workspace route", () => {
  assert.equal(
    pixelRoomWorkspaceMode({ ...serverPage(true), kind: "trusted_device" }),
    "trusted_device",
  );
});

test("local server resource runtime never selects the remote desktop command", async () => {
  const commands: Array<Readonly<{ tauri: string; protocol: string }>> = [];
  const runtime = createWorkspaceResourceRuntime(
    "server_local_resource_invoke",
    "server.local_resource.invoke",
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      request: TRequest,
    ): Promise<TResponse> => {
      commands.push({ tauri, protocol });
      const resourceRequest = request as WorkspaceResourceInvokeRequest;
      return {
        content_id: resourceRequest.content_id,
        operation: resourceRequest.operation,
        data: {},
      } as TResponse;
    },
  );
  await runtime.invoke({
    workspace_id: "hosted-workspace",
    content_id: SERVER_PIXEL_ROOM_CONTENT_ID,
    operation: "pixel_room.asset.describe",
    effect: "read_only",
    arguments: { asset_id: "a".repeat(32) },
  });
  assert.deepEqual(commands, [
    {
      tauri: "server_local_resource_invoke",
      protocol: "server.local_resource.invoke",
    },
  ]);
  assert.doesNotMatch(JSON.stringify(commands), /workspace_remote/u);
});

function serverPage(pixelRoomAvailable: boolean): WorkspacePageDeclaration {
  return {
    schema_version: 1,
    workspace_id: "hosted-workspace",
    display_name: "Hosted workspace",
    kind: "server",
    fixed_modules: pixelRoomAvailable
      ? [
          {
            module_id: "server.pixel_room",
            display_name: "Pixel room",
            kind: "pixel_room",
            availability: "available",
            service_mode: "workspace_service",
          },
        ]
      : [],
    components: [],
    missing_components: [],
  };
}
