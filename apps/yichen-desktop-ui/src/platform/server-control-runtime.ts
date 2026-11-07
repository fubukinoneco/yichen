import { isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  ServerApplicationReviewRequest,
  ServerContentAvailabilitySetRequest,
  ServerControlSnapshot as ServerControlSnapshotContract,
  ServerControlSnapshotRequest,
  ServerJoinPasswordDisableRequest,
  ServerJoinPasswordSetRequest,
  ServerListenerCapacitySetRequest,
  ServerListenerEnabledSetRequest,
  ServerListenerStatus,
  ServerMemberDeviceRevokeRequest,
  ServerMemberProfileSetRequest,
  ServerMemberStatusSetRequest,
  ServerMemberSummary,
  ServerPdiExposureSetRequest,
  ServerPdiExposureStatus,
  ServerProfileSetRequest,
  ServerRegistrationFieldDefinition,
  ServerRegistrationPolicySetRequest,
  ServerRoleDefinition,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const SNAPSHOT_COMMAND = "server.control.snapshot";
const HEALTH_REFRESH_COMMAND = "server.control.health_refresh";
const REPAIR_COMMAND = "server.control.repair";
const REVIEW_APPLICATION_COMMAND = "server.control.application_review";
const SET_MEMBER_STATUS_COMMAND = "server.control.member_status_set";
const REVOKE_MEMBER_DEVICE_COMMAND = "server.control.member_device_revoke";
const SET_CONTENT_AVAILABILITY_COMMAND =
  "server.control.content_availability_set";
const SET_LISTENER_ENABLED_COMMAND = "server.control.listener_enabled_set";
const SET_PDI_EXPOSURE_COMMAND = "server.control.pdi_exposure_set";
const SET_LISTENER_CAPACITY_COMMAND = "server.control.listener_capacity.set";
const SET_JOIN_PASSWORD_COMMAND = "server.control.join_password_set";
const DISABLE_JOIN_PASSWORD_COMMAND = "server.control.join_password_disable";
const SET_REGISTRATION_POLICY_COMMAND =
  "server.control.registration_policy_set";

export const SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL =
  "yichen://server-listener-recovery-changed";

export type ServerControlSnapshot = Readonly<ServerControlSnapshotContract>;
export type ServerControlMember = Readonly<ServerMemberSummary>;
export type ServerControlListener = Readonly<ServerListenerStatus>;

export interface ServerControlRuntimePort {
  snapshot(): Promise<ServerControlSnapshot>;
  subscribeSnapshot?(
    listener: (snapshot: ServerControlSnapshot) => void,
  ): () => void;
  subscribeListenerStatus?(
    listener: (status: ServerControlListener) => void,
  ): () => void;
  subscribeListenerRecoveryChanged(listener: () => void): Promise<UnlistenFn>;
  refreshHealth(): Promise<ServerControlSnapshot>;
  repair(): Promise<ServerControlSnapshot>;
  reviewApplication(
    applicationId: string,
    approve: boolean,
    primaryRoleId: string,
  ): Promise<ServerControlSnapshot>;
  setMemberRole(
    memberId: string,
    primaryRoleId: string,
  ): Promise<ServerControlSnapshot>;
  setMemberProfile(
    request: ServerMemberProfileSetRequest,
  ): Promise<ServerControlSnapshot>;
  setProfile(
    displayName: string,
    publicDescription: string | null,
  ): Promise<ServerControlSnapshot>;
  setMemberStatus(
    memberId: string,
    status: "active" | "suspended",
  ): Promise<ServerControlSnapshot>;
  revokeMemberDevice(
    memberId: string,
    deviceId: string,
  ): Promise<ServerControlSnapshot>;
  setContentAvailability(
    contentId: string,
    enabled: boolean,
    expectedPolicyGeneration: number,
    allowedRoleIds: ReadonlyArray<string>,
  ): Promise<ServerControlSnapshot>;
  setRegistrationPolicy(
    expectedRevision: number,
    passwordRequired: boolean,
    fields: ReadonlyArray<ServerRegistrationFieldDefinition>,
  ): Promise<ServerControlSnapshot>;
  setRoles(
    expectedPolicyGeneration: number,
    roles: ReadonlyArray<ServerRoleDefinition>,
  ): Promise<ServerControlSnapshot>;
  setListenerEnabled(enabled: boolean): Promise<ServerControlSnapshot>;
  setPdiExposure(
    workspaceId: string,
    exposed: boolean,
  ): Promise<Readonly<ServerPdiExposureStatus>>;
  setListenerCapacity(capacity: number): Promise<ServerControlListener>;
  setJoinPassword(joinPassword: string): Promise<ServerControlSnapshot>;
  resetAccountPassword?(
    memberId: string,
    newPassword: string,
  ): Promise<ServerControlSnapshot>;
  disableJoinPassword(): Promise<ServerControlSnapshot>;
}

export type ServerControlCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export type ServerListenerRecoveryChangedSubscriber = (
  listener: () => void,
) => Promise<UnlistenFn>;

async function subscribeServerListenerRecoveryChanged(
  listener: () => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => undefined;
  return listen<void>(SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL, () => {
    listener();
  });
}

export function createServerControlRuntime(
  invokeCommand: ServerControlCommandInvoker = invokeDesktopCommand,
  subscribeRecoveryChanged: ServerListenerRecoveryChangedSubscriber = subscribeServerListenerRecoveryChanged,
): ServerControlRuntimePort {
  let lastWorkspaceId: string | null = null;
  let lastHealth: ServerControlSnapshotContract["health"] = null;
  let snapshotInFlight: Promise<ServerControlSnapshot> | null = null;
  let snapshotEpoch = 0;
  let requestSequence = 0;
  let acceptedSequence = 0;
  const snapshotListeners = new Set<
    Readonly<{ notify: (snapshot: ServerControlSnapshot) => void }>
  >();
  const listenerStatusListeners = new Set<
    Readonly<{ notify: (status: ServerControlListener) => void }>
  >();
  const publish = <T>(
    value: T,
    audience: ReadonlyArray<Readonly<{ notify: (value: T) => void }>>,
    subscribers: ReadonlySet<Readonly<{ notify: (value: T) => void }>>,
  ): void => {
    for (const subscriber of audience) {
      if (!subscribers.has(subscriber)) continue;
      try {
        subscriber.notify(value);
      } catch {
        // A view observer cannot turn a completed host command into a failure.
      }
    }
  };
  const mergeHealth = (
    snapshot: ServerControlSnapshot,
  ): ServerControlSnapshot => {
    const workspaceId = snapshot.workspace_id ?? null;
    if (!snapshot.initialized || workspaceId === null) {
      lastWorkspaceId = null;
      lastHealth = null;
      return snapshot;
    }
    if (lastWorkspaceId !== workspaceId) {
      lastWorkspaceId = workspaceId;
      lastHealth = null;
    }
    if (snapshot.health != null) {
      lastHealth = snapshot.health;
      return snapshot;
    }
    return lastHealth == null ? snapshot : { ...snapshot, health: lastHealth };
  };
  const invokeServerCommand = <TRequest>(
    tauriCommand: string,
    protocolCommand: string,
    payload: TRequest,
  ): Promise<ServerControlSnapshot> => {
    const sequence = ++requestSequence;
    const audience = [...snapshotListeners];
    return invokeCommand<TRequest, ServerControlSnapshot>(
      tauriCommand,
      protocolCommand,
      payload,
    ).then((snapshot) => {
      snapshotEpoch += 1;
      snapshotInFlight = null;
      if (sequence < acceptedSequence) return snapshot;
      acceptedSequence = sequence;
      const value = mergeHealth(snapshot);
      publish(value, audience, snapshotListeners);
      return value;
    });
  };

  const readSnapshot = (): Promise<ServerControlSnapshot> => {
    if (snapshotInFlight !== null) return snapshotInFlight;
    const epoch = snapshotEpoch;
    const audience = [...snapshotListeners];
    const retrySupersededRead = (): Promise<ServerControlSnapshot> => {
      if (snapshotInFlight === tracked) snapshotInFlight = null;
      return readSnapshot();
    };
    const request = invokeCommand<
      ServerControlSnapshotRequest,
      ServerControlSnapshot
    >("server_control_snapshot", SNAPSHOT_COMMAND, {}).then(
      (snapshot) => {
        if (epoch !== snapshotEpoch) return retrySupersededRead();
        const value = mergeHealth(snapshot);
        publish(value, audience, snapshotListeners);
        return value;
      },
      (cause: unknown) => {
        if (epoch !== snapshotEpoch) return retrySupersededRead();
        throw cause;
      },
    );
    const tracked = request.finally(() => {
      if (snapshotInFlight === tracked) snapshotInFlight = null;
    });
    snapshotInFlight = tracked;
    return tracked;
  };

  return {
    resetAccountPassword(memberId, newPassword) {
      return invokeServerCommand<
        import("../../../../.tmp/yichen-contracts/index.js").ServerAccountPasswordResetRequest
      >(
        "server_control_account_password_reset",
        "server.control.account_password_reset",
        { member_id: memberId, new_password: newPassword },
      );
    },
    snapshot: readSnapshot,

    subscribeSnapshot(notify) {
      const subscriber = { notify };
      snapshotListeners.add(subscriber);
      if (snapshotInFlight !== null) {
        snapshotEpoch += 1;
        snapshotInFlight = null;
      }
      return () => {
        snapshotListeners.delete(subscriber);
      };
    },

    subscribeListenerStatus(notify) {
      const subscriber = { notify };
      listenerStatusListeners.add(subscriber);
      return () => {
        listenerStatusListeners.delete(subscriber);
      };
    },

    setProfile(displayName, publicDescription) {
      return invokeServerCommand<ServerProfileSetRequest>(
        "server_control_set_profile",
        "server.control.profile_set",
        { display_name: displayName, public_description: publicDescription },
      );
    },

    subscribeListenerRecoveryChanged(listener) {
      return subscribeRecoveryChanged(listener);
    },

    refreshHealth() {
      return invokeServerCommand<ServerControlSnapshotRequest>(
        "server_control_health_refresh",
        HEALTH_REFRESH_COMMAND,
        {},
      );
    },

    repair() {
      return invokeServerCommand<ServerControlSnapshotRequest>(
        "server_control_repair",
        REPAIR_COMMAND,
        {},
      );
    },

    reviewApplication(applicationId, approve, primaryRoleId) {
      return invokeServerCommand<ServerApplicationReviewRequest>(
        "server_control_review_application",
        REVIEW_APPLICATION_COMMAND,
        {
          application_id: applicationId,
          approve,
          primary_role_id: primaryRoleId,
        },
      );
    },

    setMemberRole(_memberId, _primaryRoleId) {
      return Promise.reject(
        new Error("server.authorization_legacy_roles_retired"),
      );
    },

    setMemberStatus(memberId, status) {
      // The native boundary preserves inactive compatibility and redirects active A1 management.
      return invokeServerCommand<ServerMemberStatusSetRequest>(
        "server_control_set_member_status",
        SET_MEMBER_STATUS_COMMAND,
        {
          member_id: memberId,
          status,
        },
      );
    },

    setMemberProfile(request) {
      return invokeServerCommand<ServerMemberProfileSetRequest>(
        "server_control_set_member_profile",
        "server.control.member_profile_set",
        request,
      );
    },

    revokeMemberDevice(memberId, deviceId) {
      return invokeServerCommand<ServerMemberDeviceRevokeRequest>(
        "server_control_revoke_member_device",
        REVOKE_MEMBER_DEVICE_COMMAND,
        {
          member_id: memberId,
          device_id: deviceId,
        },
      );
    },

    setContentAvailability(
      contentId,
      enabled,
      expectedPolicyGeneration,
      allowedRoleIds,
    ) {
      return invokeServerCommand<ServerContentAvailabilitySetRequest>(
        "server_control_set_content_availability",
        SET_CONTENT_AVAILABILITY_COMMAND,
        {
          content_id: contentId,
          enabled,
          expected_policy_generation: expectedPolicyGeneration,
          allowed_role_ids: [...allowedRoleIds].sort(),
        },
      );
    },

    setRegistrationPolicy(expectedRevision, passwordRequired, fields) {
      return invokeServerCommand<ServerRegistrationPolicySetRequest>(
        "server_control_set_registration_policy",
        SET_REGISTRATION_POLICY_COMMAND,
        {
          expected_revision: expectedRevision,
          password_required: passwordRequired,
          fields: [...fields],
        },
      );
    },

    setRoles(_expectedPolicyGeneration, _roles) {
      return Promise.reject(
        new Error("server.authorization_legacy_roles_retired"),
      );
    },

    setListenerEnabled(enabled) {
      return invokeServerCommand<ServerListenerEnabledSetRequest>(
        "server_control_set_listener_enabled",
        SET_LISTENER_ENABLED_COMMAND,
        { enabled },
      );
    },

    setPdiExposure(workspaceId, exposed) {
      return invokeCommand<
        ServerPdiExposureSetRequest,
        Readonly<ServerPdiExposureStatus>
      >("server_control_set_pdi_exposure", SET_PDI_EXPOSURE_COMMAND, {
        workspace_id: workspaceId,
        exposed,
      }).finally(() => {
        // A failed transport can still follow a committed write.
        snapshotEpoch += 1;
        snapshotInFlight = null;
      });
    },

    setListenerCapacity(capacity) {
      const audience = [...listenerStatusListeners];
      return invokeCommand<
        ServerListenerCapacitySetRequest,
        ServerControlListener
      >("server_control_set_listener_capacity", SET_LISTENER_CAPACITY_COMMAND, {
        capacity,
      }).then((status) => {
        snapshotEpoch += 1;
        snapshotInFlight = null;
        publish(status, audience, listenerStatusListeners);
        return status;
      });
    },

    setJoinPassword(joinPassword) {
      return invokeServerCommand<ServerJoinPasswordSetRequest>(
        "server_control_join_password_set",
        SET_JOIN_PASSWORD_COMMAND,
        {
          join_password: joinPassword,
        },
      );
    },

    disableJoinPassword() {
      return invokeServerCommand<ServerJoinPasswordDisableRequest>(
        "server_control_disable_join_password",
        DISABLE_JOIN_PASSWORD_COMMAND,
        {},
      );
    },
  };
}

export const serverControlRuntime = createServerControlRuntime();
