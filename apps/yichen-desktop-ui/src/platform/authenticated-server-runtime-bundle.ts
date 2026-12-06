import {
  createForumOwnerRuntime,
  type ForumOwnerRuntimePort,
} from "./forum-owner-runtime.js";
import {
  createInterconnectNetworkRuntime,
  type InterconnectNetworkRuntimePort,
} from "./interconnect-network-runtime.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import {
  createPersonalConversationRuntime,
  type PersonalConversationRuntimePort,
} from "./personal-conversation-runtime.js";
import {
  createWorkspaceRosterRuntime,
  type WorkspaceRosterRuntime,
} from "./workspace-roster-runtime.js";
import {
  createLocalServerCapabilityRuntime,
  type LocalServerCapabilityRuntimePort,
} from "./local-server-capability-runtime.js";
import {
  createPersonalDeviceControlRuntime,
  type PersonalDeviceControlRuntimePort,
} from "./personal-device-control-runtime.js";
import {
  createRemoteCapabilityRuntime,
  RemoteWorkspaceConnectionState,
  type WorkspaceCapabilityRuntimePort,
} from "./remote-capability-runtime.js";
import {
  createLocalServerAuthorizationRuntime,
  createRemoteServerAuthorizationRuntime,
  type ServerAuthorizationNativeInvoker,
  type ServerAuthorizationRuntimePort,
} from "./server-authorization-runtime.js";
import {
  createServerControlRuntime,
  type ServerControlRuntimePort,
  type ServerListenerRecoveryChangedSubscriber,
} from "./server-control-runtime.js";
import {
  createServerConversationRuntime,
  type ServerConversationRuntimePort,
} from "./server-conversation-runtime.js";
import {
  createServerInitializationRuntime,
  type ServerInitializationRuntimePort,
} from "./server-init-runtime.js";
import {
  createServerPixelRoomRuntimePorts,
  type ServerPixelRoomRuntimePorts,
} from "./server-pixel-room-ports.js";
import { createServerPixelRoomBoundMapRuntime } from "./server-pixel-room-bound-map-runtime.js";
import {
  createServerPresenceCoordinator,
  type ServerPresenceCoordinatorPort,
} from "./server-presence-coordinator.js";
import {
  createWorkspaceInterconnectRuntime,
  type WorkspaceInterconnectRuntimePort,
} from "./workspace-interconnect-runtime.js";
import {
  createWorkspaceResourceRuntime,
  LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND,
  LOCAL_SERVER_RESOURCE_TAURI_COMMAND,
  REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND,
  REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND,
} from "./workspace-resource-runtime.js";

export type AuthenticatedServerRuntimeBundle = Readonly<{
  identityScope: string;
  runtimeScope: string;
  personalConversation: PersonalConversationRuntimePort;
  roster: WorkspaceRosterRuntime;
  serverControl: ServerControlRuntimePort;
  localAuthorization: ServerAuthorizationRuntimePort;
  remoteAuthorization(workspaceId: string): ServerAuthorizationRuntimePort;
  serverInitialization: ServerInitializationRuntimePort;
  interconnectNetwork: InterconnectNetworkRuntimePort;
  workspaceInterconnect: WorkspaceInterconnectRuntimePort;
  personalDeviceControl: PersonalDeviceControlRuntimePort;
  forumOwner: ForumOwnerRuntimePort;
  remoteCapability: WorkspaceCapabilityRuntimePort;
  localServerCapability: LocalServerCapabilityRuntimePort;
  remoteConversation: ServerConversationRuntimePort;
  localServerConversation: ServerConversationRuntimePort;
  remotePresence: ServerPresenceCoordinatorPort;
  localServerPresence: ServerPresenceCoordinatorPort;
  remotePixelRoom: ServerPixelRoomRuntimePorts;
  localServerPixelRoom: ServerPixelRoomRuntimePorts;
}>;

export type AuthenticatedServerCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

let authenticatedRuntimeBundleSequence = 0;

export function createAuthenticatedServerRuntimeBundle(
  identityScope = "standalone",
  invokeCommand: AuthenticatedServerCommandInvoker = invokeDesktopCommand,
  subscribeRecoveryChanged?: ServerListenerRecoveryChangedSubscriber,
  invokeAuthorizationNative?: ServerAuthorizationNativeInvoker,
): AuthenticatedServerRuntimeBundle {
  authenticatedRuntimeBundleSequence += 1;
  const runtimeInstanceScope = `${identityScope}:${authenticatedRuntimeBundleSequence}`;
  const connectionState = new RemoteWorkspaceConnectionState();
  const authorizationRuntimes = new Map<
    string,
    ServerAuthorizationRuntimePort
  >();
  const workspaceInterconnect = createWorkspaceInterconnectRuntime(
    invokeCommand,
    connectionState,
  );
  const remoteCapability = createRemoteCapabilityRuntime(
    invokeCommand,
    connectionState,
  );
  const localServerCapability =
    createLocalServerCapabilityRuntime(invokeCommand);
  const remoteConversation = createServerConversationRuntime(remoteCapability);
  const localServerConversation = createServerConversationRuntime(
    localServerCapability,
    true,
  );
  const personalConversation = createPersonalConversationRuntime(
    invokeCommand,
    connectionState,
  );
  const roster = createWorkspaceRosterRuntime({
    personal: (workspaceId) => personalConversation.roster!(workspaceId),
    server: (workspaceId, localHost, after) =>
      (localHost ? localServerConversation : remoteConversation).roster!(
        workspaceId,
        after,
      ),
  });
  const remoteResource = createWorkspaceResourceRuntime(
    REMOTE_WORKSPACE_RESOURCE_TAURI_COMMAND,
    REMOTE_WORKSPACE_RESOURCE_PROTOCOL_COMMAND,
    invokeCommand,
    connectionState,
  );
  const localServerResource = createWorkspaceResourceRuntime(
    LOCAL_SERVER_RESOURCE_TAURI_COMMAND,
    LOCAL_SERVER_RESOURCE_PROTOCOL_COMMAND,
    invokeCommand,
  );
  return {
    identityScope,
    runtimeScope: runtimeInstanceScope,
    personalConversation,
    roster,
    localAuthorization: createLocalServerAuthorizationRuntime(
      runtimeInstanceScope,
      invokeAuthorizationNative,
    ),
    remoteAuthorization(workspaceId) {
      let runtime = authorizationRuntimes.get(workspaceId);
      if (runtime === undefined) {
        runtime = createRemoteServerAuthorizationRuntime(
          workspaceId,
          runtimeInstanceScope,
          connectionState,
          invokeCommand,
        );
        authorizationRuntimes.set(workspaceId, runtime);
      }
      return runtime;
    },
    serverControl:
      subscribeRecoveryChanged === undefined
        ? createServerControlRuntime(invokeCommand)
        : createServerControlRuntime(invokeCommand, subscribeRecoveryChanged),
    serverInitialization: createServerInitializationRuntime(invokeCommand),
    interconnectNetwork: createInterconnectNetworkRuntime(invokeCommand),
    workspaceInterconnect,
    personalDeviceControl: createPersonalDeviceControlRuntime(
      invokeCommand,
      workspaceInterconnect.snapshot,
    ),
    forumOwner: createForumOwnerRuntime(invokeCommand),
    remoteCapability,
    localServerCapability,
    remoteConversation,
    localServerConversation,
    remotePresence: createServerPresenceCoordinator(remoteConversation),
    localServerPresence: createServerPresenceCoordinator(
      localServerConversation,
    ),
    remotePixelRoom: createServerPixelRoomRuntimePorts(
      `remote:${runtimeInstanceScope}`,
      remoteCapability,
      remoteResource,
      createServerPixelRoomBoundMapRuntime(invokeCommand),
    ),
    localServerPixelRoom: createServerPixelRoomRuntimePorts(
      `local_server:${runtimeInstanceScope}`,
      localServerCapability,
      localServerResource,
    ),
  };
}
