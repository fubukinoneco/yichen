import { useEffect, useState } from "react";
import type {
  WorkspacePageDeclaration,
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
  WorkspaceRemoteResourceResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { createCompletionDrivenPoller } from "./completion-driven-poller.js";
import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";
import {
  createServerConversationRuntime,
  type ServerConversationRuntimePort,
} from "./server-conversation-runtime.js";
import { createServerPixelRoomRuntimePorts } from "./server-pixel-room-ports.js";
import type { ServerPresenceCoordinatorPort } from "./server-presence-coordinator.js";
import type { WorkspaceResourceRuntimePort } from "./workspace-resource-runtime.js";

const CONTENT = "system.personal_projection";
const SOURCE = "personal_projection.source";
const CAPABILITY = "personal_projection.capability";
const RESOURCE = "personal_projection.resource";
const ID_32 = /^(?!0{32}$)[0-9a-f]{32}$/;
const ID_64 = /^(?!0{64}$)[0-9a-f]{64}$/;

export type PersonalDeviceProjectionSource = Readonly<{
  sourceOwnerId: string;
  personalWorkspaceId: string;
  serverWorkspaceId: string | null;
  page: WorkspacePageDeclaration | null;
}>;

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function envelope(
  result: WorkspaceRemoteCapabilityInvokeResult,
  action: string,
) {
  if (
    result.content_id !== CONTENT ||
    result.action !== action ||
    !record(result.data)
  )
    throw new Error("personal.projection_response_invalid");
  return result.data;
}

function sourcePage(
  value: unknown,
  workspaceId: string,
): WorkspacePageDeclaration {
  if (
    !record(value) ||
    value.schema_version !== 1 ||
    value.kind !== "server" ||
    value.workspace_id !== workspaceId ||
    typeof value.display_name !== "string" ||
    !Array.isArray(value.fixed_modules) ||
    value.fixed_modules.length > 2 ||
    !value.fixed_modules.every(
      (module) =>
        record(module) &&
        (module.module_id === "server.conversation" ||
          module.module_id === "server.pixel_room") &&
        (module.kind === "conversation" || module.kind === "pixel_room") &&
        typeof module.display_name === "string" &&
        ["available", "missing", "incompatible", "blocked"].includes(
          String(module.availability),
        ) &&
        (module.service_mode === undefined ||
          module.service_mode === null ||
          module.service_mode === "workspace_service" ||
          module.service_mode === "local_only"),
    ) ||
    !Array.isArray(value.components) ||
    value.components.length !== 0 ||
    !Array.isArray(value.missing_components) ||
    value.missing_components.length !== 0 ||
    !(
      value.channels === undefined ||
      (Array.isArray(value.channels) && value.channels.length === 0)
    )
  )
    throw new Error("personal.projection_response_invalid");
  return value as unknown as WorkspacePageDeclaration;
}

export async function readPersonalDeviceProjectionSource(
  remote: WorkspaceCapabilityRuntimePort,
  personalWorkspaceId: string,
  expectedOwnerId?: string,
): Promise<PersonalDeviceProjectionSource> {
  const data = envelope(
    await remote.invoke({
      workspace_id: personalWorkspaceId,
      content_id: CONTENT,
      action: SOURCE,
      effect: "read_only",
      arguments: {},
    }),
    SOURCE,
  );
  if (
    Object.keys(data).some(
      (key) =>
        ![
          "source_owner_id",
          "personal_workspace_id",
          "server_workspace_id",
          "page",
        ].includes(key),
    ) ||
    data.personal_workspace_id !== personalWorkspaceId ||
    typeof data.source_owner_id !== "string" ||
    !ID_64.test(data.source_owner_id) ||
    (expectedOwnerId !== undefined &&
      data.source_owner_id !== expectedOwnerId) ||
    !(
      data.server_workspace_id === null ||
      (typeof data.server_workspace_id === "string" &&
        ID_32.test(data.server_workspace_id))
    ) ||
    (data.server_workspace_id === null && data.page !== null)
  )
    throw new Error("personal.projection_source_mismatch");
  return {
    sourceOwnerId: data.source_owner_id,
    personalWorkspaceId,
    serverWorkspaceId: data.server_workspace_id,
    page:
      data.server_workspace_id === null
        ? null
        : sourcePage(data.page, data.server_workspace_id),
  };
}

export function usePersonalDeviceProjectionSource(
  remote: WorkspaceCapabilityRuntimePort,
  personalWorkspaceId: string,
  enabled: boolean,
  expectedOwnerId?: string,
): PersonalDeviceProjectionSource | null {
  const [source, setSource] = useState<PersonalDeviceProjectionSource | null>(
    null,
  );
  useEffect(() => {
    if (!enabled) {
      setSource(null);
      return;
    }
    let current = true;
    const poller = createCompletionDrivenPoller(async () => {
      try {
        const next = await readPersonalDeviceProjectionSource(
          remote,
          personalWorkspaceId,
          expectedOwnerId,
        );
        if (current)
          setSource((previous) =>
            JSON.stringify(previous) === JSON.stringify(next) ? previous : next,
          );
      } catch {
        if (current) setSource(null);
      }
    }, 15_000);
    poller.start();
    return () => {
      current = false;
      poller.stop();
    };
  }, [remote, personalWorkspaceId, enabled, expectedOwnerId]);
  return enabled &&
    source?.personalWorkspaceId === personalWorkspaceId &&
    (expectedOwnerId === undefined || source.sourceOwnerId === expectedOwnerId)
    ? source
    : null;
}

function capabilityAllowed(
  request: WorkspaceRemoteCapabilityInvokeRequest,
): boolean {
  const read =
    request.content_id === "server.conversation"
      ? [
          "conversation.directory",
          "conversation.thread_members",
          "conversation.threads_list",
          "conversation.session_list",
          "conversation.messages_list",
          "conversation.live_poll",
          "conversation.framework_profile",
          "conversation.guest_ai_directory",
        ].includes(request.action)
      : request.content_id === "server.pixel_room" &&
        ["pixel_room.world_read", "pixel_room.world_presence_list"].includes(
          request.action,
        );
  const write =
    request.content_id === "server.conversation" &&
    [
      "conversation.message_send", "conversation.read_update",
      "conversation.session_create", "conversation.session_rename", "conversation.session_close",
    ].includes(
      request.action,
    );
  return request.effect === "read_only" ? read : write;
}

export function createPersonalDeviceProjectionPorts(
  remote: WorkspaceCapabilityRuntimePort,
  personalWorkspaceId: string,
  serverWorkspaceId: string | null,
) {
  const assertSource = (workspaceId: string) => {
    if (serverWorkspaceId === null)
      throw new Error("personal.projection_source_unavailable");
    if (workspaceId !== serverWorkspaceId)
      throw new Error("personal.projection_source_mismatch");
  };
  const capability: WorkspaceCapabilityRuntimePort = {
    async invoke(request) {
      assertSource(request.workspace_id);
      if (!capabilityAllowed(request))
        throw new Error("personal.projection_operation_forbidden");
      const data = envelope(
        await remote.invoke({
          workspace_id: personalWorkspaceId,
          content_id: CONTENT,
          action: CAPABILITY,
          effect: request.effect,
          ...(request.idempotency_key === undefined
            ? {}
            : { idempotency_key: request.idempotency_key }),
          arguments: {
            expected_server_workspace_id: serverWorkspaceId,
            content_id: request.content_id,
            action: request.action,
            arguments: request.arguments,
          },
        }),
        CAPABILITY,
      );
      if (
        !record(data.result) ||
        data.result.content_id !== request.content_id ||
        data.result.action !== request.action ||
        !record(data.result.data)
      )
        throw new Error("personal.projection_response_invalid");
      return data.result as unknown as WorkspaceRemoteCapabilityInvokeResult;
    },
  };
  const resource: WorkspaceResourceRuntimePort = {
    async invoke(request) {
      assertSource(request.workspace_id);
      if (
        request.content_id !== "server.pixel_room" ||
        request.effect !== "read_only" ||
        request.idempotency_key != null ||
        ![
          "pixel_room.asset.describe",
          "pixel_room.asset.read_range",
          "pixel_room.appearance.describe",
          "pixel_room.appearance.manifest.read",
          "pixel_room.appearance.asset.read",
        ].includes(request.operation)
      )
        throw new Error("personal.projection_operation_forbidden");
      const data = envelope(
        await remote.invoke({
          workspace_id: personalWorkspaceId,
          content_id: CONTENT,
          action: RESOURCE,
          effect: "read_only",
          arguments: {
            expected_server_workspace_id: serverWorkspaceId,
            content_id: request.content_id,
            operation: request.operation,
            arguments: request.arguments,
          },
        }),
        RESOURCE,
      );
      if (
        !record(data.result) ||
        data.result.content_id !== request.content_id ||
        data.result.operation !== request.operation ||
        !record(data.result.data)
      )
        throw new Error("personal.projection_response_invalid");
      return data.result as unknown as WorkspaceRemoteResourceResult;
    },
  };
  const base = createServerConversationRuntime(capability);
  const conversation: ServerConversationRuntimePort = {
    supportsHostGroupManagement: false,
    directory: base.directory,
    threads: base.threads,
    messages: base.messages,
    sendMessage: base.sendMessage,
    markRead: base.markRead,
    ...(base.threadMembers === undefined
      ? {}
      : { threadMembers: base.threadMembers }),
    ...(base.guestActors === undefined
      ? {}
      : { guestActors: base.guestActors }),
    updatePresence: async () => {
      throw new Error("personal.projection_operation_forbidden");
    },
  };
  return Object.freeze({
    capability,
    resource,
    conversation,
    pixelRoom: createServerPixelRoomRuntimePorts(
      `personal:${personalWorkspaceId}:${serverWorkspaceId ?? "absent"}`,
      capability,
      resource,
    ),
  });
}

// A visual mirror must not acquire or clear the source owner's persistent activity/presence.
export const personalDeviceProjectionPresence: ServerPresenceCoordinatorPort =
  Object.freeze({
    acquireOnline: () => () => {},
    publishActivity: () => {},
    clearActivity: () => {},
    acquireActivity: () => ({
      publish: () => {},
      clear: () => {},
      release: () => {},
    }),
  });
