import type {
  PersonalDeviceApplicationDecisionRequest,
  PersonalDeviceTrustSnapshot,
  PersonalDeviceTrustSnapshotRequest,
  PersonalHostingSetRequest,
  PersonalTrustedDeviceRevokeRequest,
  PersonalWorkspaceNameSetRequest,
  WorkspaceInterconnectSnapshot as WorkspaceInterconnectSnapshotContract,
  WorkspaceInterconnectSnapshotRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";
import { workspaceInterconnectRuntime } from "./workspace-interconnect-runtime.js";

const SNAPSHOT_COMMAND = "workspace.interconnect.snapshot";
const SET_HOSTING_COMMAND = "workspace.interconnect.personal_hosting_set";
const TRUST_SNAPSHOT_COMMAND = "personal.device_trust.snapshot";
const APPROVE_APPLICATION_COMMAND = "personal.device_application.approve";
const REJECT_APPLICATION_COMMAND = "personal.device_application.reject";
const REVOKE_TRUSTED_DEVICE_COMMAND = "personal.trusted_device.revoke";

export type PersonalDeviceControlSnapshot =
  Readonly<WorkspaceInterconnectSnapshotContract>;

export interface PersonalDeviceControlRuntimePort {
  snapshot(): Promise<PersonalDeviceControlSnapshot>;
  subscribeSnapshot?(
    listener: (snapshot: PersonalDeviceControlSnapshot) => void,
  ): () => void;
  setHosting(enabled: boolean): Promise<PersonalDeviceControlSnapshot>;
  setWorkspaceName(displayName: string): Promise<PersonalDeviceControlSnapshot>;
  setBeichen?(enabled: boolean): Promise<PersonalDeviceControlSnapshot>;
  trustSnapshot(): Promise<Readonly<PersonalDeviceTrustSnapshot>>;
  approveApplication(
    applicationId: string,
  ): Promise<Readonly<PersonalDeviceTrustSnapshot>>;
  rejectApplication(
    applicationId: string,
  ): Promise<Readonly<PersonalDeviceTrustSnapshot>>;
  revokeTrustedDevice(
    deviceId: string,
  ): Promise<Readonly<PersonalDeviceTrustSnapshot>>;
}

export type PersonalDeviceCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createPersonalDeviceControlRuntime(
  invokeCommand: PersonalDeviceCommandInvoker = invokeDesktopCommand,
  sharedSnapshot?: () => Promise<PersonalDeviceControlSnapshot>,
): PersonalDeviceControlRuntimePort {
  let snapshotInFlight: Promise<PersonalDeviceControlSnapshot> | null = null;
  let snapshotEpoch = 0;
  let requestSequence = 0;
  let acceptedSequence = 0;
  let requireDirectRead = false;
  const listeners = new Set<
    Readonly<{ notify: (snapshot: PersonalDeviceControlSnapshot) => void }>
  >();
  const publish = (
    snapshot: PersonalDeviceControlSnapshot,
    audience: ReadonlyArray<
      Readonly<{ notify: (snapshot: PersonalDeviceControlSnapshot) => void }>
    >,
  ): void => {
    for (const subscriber of audience) {
      if (!listeners.has(subscriber)) continue;
      try {
        subscriber.notify(snapshot);
      } catch {
        // UI observers do not own the success or failure of a host operation.
      }
    }
  };
  const invokePersonalCommand = <TRequest>(
    tauriCommand: string,
    protocolCommand: string,
    payload: TRequest,
  ): Promise<PersonalDeviceControlSnapshot> => {
    const sequence = ++requestSequence;
    const audience = [...listeners];
    return invokeCommand<TRequest, PersonalDeviceControlSnapshot>(
      tauriCommand,
      protocolCommand,
      payload,
    ).then((snapshot) => {
      const hadPendingRead = snapshotInFlight !== null;
      snapshotEpoch += 1;
      snapshotInFlight = null;
      // A shared workspace read may still predate this completed host change.
      requireDirectRead ||= hadPendingRead;
      if (sequence >= acceptedSequence) {
        acceptedSequence = sequence;
        publish(snapshot, audience);
      }
      return snapshot;
    });
  };
  const readSnapshot = (): Promise<PersonalDeviceControlSnapshot> => {
    if (snapshotInFlight !== null) return snapshotInFlight;
    if (
      sharedSnapshot !== undefined &&
      listeners.size === 0 &&
      !requireDirectRead
    ) {
      const shared = sharedSnapshot();
      snapshotInFlight = shared;
      void shared.then(
        () => {
          if (snapshotInFlight === shared) snapshotInFlight = null;
        },
        () => {
          if (snapshotInFlight === shared) snapshotInFlight = null;
        },
      );
      return shared;
    }
    const epoch = snapshotEpoch;
    const audience = [...listeners];
    const direct = requireDirectRead || sharedSnapshot === undefined;
    const request =
      direct || sharedSnapshot === undefined
        ? invokeCommand<
            WorkspaceInterconnectSnapshotRequest,
            PersonalDeviceControlSnapshot
          >("workspace_interconnect_snapshot", SNAPSHOT_COMMAND, {})
        : sharedSnapshot();
    const retrySupersededRead = (): Promise<PersonalDeviceControlSnapshot> => {
      if (snapshotInFlight === tracked) snapshotInFlight = null;
      return readSnapshot();
    };
    const tracked = request
      .then(
        (snapshot) => {
          if (epoch !== snapshotEpoch) return retrySupersededRead();
          if (direct) requireDirectRead = false;
          publish(snapshot, audience);
          return snapshot;
        },
        (cause: unknown) => {
          if (epoch !== snapshotEpoch) return retrySupersededRead();
          throw cause;
        },
      )
      .finally(() => {
        if (snapshotInFlight === tracked) snapshotInFlight = null;
      });
    snapshotInFlight = tracked;
    return tracked;
  };
  return {
    snapshot: readSnapshot,

    subscribeSnapshot(notify) {
      const subscriber = { notify };
      listeners.add(subscriber);
      if (snapshotInFlight !== null) {
        snapshotEpoch += 1;
        snapshotInFlight = null;
        requireDirectRead = true;
      }
      return () => {
        listeners.delete(subscriber);
      };
    },

    setWorkspaceName(displayName) {
      return invokePersonalCommand<PersonalWorkspaceNameSetRequest>(
        "workspace_interconnect_set_personal_name",
        "workspace.interconnect.personal_name_set",
        { display_name: displayName },
      );
    },

    setHosting(enabled) {
      return invokePersonalCommand<PersonalHostingSetRequest>(
        "workspace_interconnect_set_personal_hosting",
        SET_HOSTING_COMMAND,
        {
          enabled,
        },
      );
    },

    setBeichen(enabled) {
      return invokePersonalCommand<PersonalHostingSetRequest>(
        "workspace_interconnect_set_personal_beichen",
        "workspace.interconnect.personal_beichen_set",
        { enabled },
      );
    },

    trustSnapshot() {
      return invokeCommand<
        PersonalDeviceTrustSnapshotRequest,
        Readonly<PersonalDeviceTrustSnapshot>
      >("personal_device_trust_snapshot", TRUST_SNAPSHOT_COMMAND, {});
    },

    approveApplication(applicationId) {
      return invokeCommand<
        PersonalDeviceApplicationDecisionRequest,
        Readonly<PersonalDeviceTrustSnapshot>
      >("personal_device_application_approve", APPROVE_APPLICATION_COMMAND, {
        application_id: applicationId,
      });
    },

    rejectApplication(applicationId) {
      return invokeCommand<
        PersonalDeviceApplicationDecisionRequest,
        Readonly<PersonalDeviceTrustSnapshot>
      >("personal_device_application_reject", REJECT_APPLICATION_COMMAND, {
        application_id: applicationId,
      });
    },

    revokeTrustedDevice(deviceId) {
      return invokeCommand<
        PersonalTrustedDeviceRevokeRequest,
        Readonly<PersonalDeviceTrustSnapshot>
      >("personal_trusted_device_revoke", REVOKE_TRUSTED_DEVICE_COMMAND, {
        device_id: deviceId,
      });
    },
  };
}

export const personalDeviceControlRuntime = createPersonalDeviceControlRuntime(
  invokeDesktopCommand,
  workspaceInterconnectRuntime.snapshot,
);
