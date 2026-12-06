import { useMemo, useState } from "react";
import type { ServerRegistrationPolicySetRequest } from "../../../../.tmp/yichen-contracts/index.js";
import { ServerControlView } from "../../src/components/server/server-control-view.js";
import {
  createPersonalDeviceControlRuntime,
  type PersonalDeviceControlSnapshot,
} from "../../src/platform/personal-device-control-runtime.js";
import {
  createServerControlRuntime,
  type ServerControlSnapshot,
} from "../../src/platform/server-control-runtime.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";
import "../../src/components/server/server-control-view.css";

function serverSnapshot(workspaceId: string): ServerControlSnapshot {
  return {
    schema_version: 1,
    initialized: true,
    server_supported: true,
    server_id: `server-${workspaceId}`,
    workspace_id: workspaceId,
    display_name: workspaceId,
    registration_policy: {
      schema_version: 1,
      workspace_id: workspaceId,
      revision: 3,
      password_required: true,
      fields: [{
        field_id: "user_nickname", title: `Nickname ${workspaceId}`,
        description: "Public name", required: true,
        input_kind: "short_text", sort_order: 10,
      }],
    },
    join_password_configured: true,
    policy_generation: 1,
    roles: [],
    listener: {
      desired_enabled: false, enabled: false, state: "stopped",
      recovery_state: "not_requested", listen_addresses: [],
      tls_fingerprint: null, error_code: null,
      connection_capacity: 32, active_connections: 0,
      rejected_connections: 0, worker_spawn_failures: 0,
    },
    pending_applications: [], members: [], content: [],
    stale: false, refreshed_at_unix_ms: 0,
  };
}

const personalSnapshot: PersonalDeviceControlSnapshot = {
  schema_version: 1,
  hosting_mode: "both",
  workspaces: { schema_version: 1, active_workspace_id: "local", entries: [] },
  personal_hosting: {
    supported: true, enabled: false, beichen_enabled: false,
    join_password_configured: false, listener_state: "stopped",
    invitation_code: null, listen_addresses: [], tls_fingerprint: null, error_code: null,
  },
};
const personalRuntime = createPersonalDeviceControlRuntime(
  async <TRequest, TResponse>(_command: string, protocol: string, _payload: TRequest) => {
    if (protocol !== "workspace.interconnect.snapshot") throw new Error(`Unexpected personal command: ${protocol}`);
    return structuredClone(personalSnapshot) as TResponse;
  },
);

type RegistrationFixtureControl = {
  snapshot: ServerControlSnapshot;
  requests: Array<{ protocol: string; payload: unknown }>;
  nextResponse: "hold" | "stale" | null;
  releaseResponse: () => void;
  publish: () => Promise<void>;
  recoverySubscriberCount: () => number;
  recoveryNotifications: number;
  switchSource: (workspaceId: string) => void;
  bumpPolicy: () => void;
};
declare global {
  interface Window {
    registrationDraftTest: RegistrationFixtureControl;
  }
}
const control: RegistrationFixtureControl = {
  snapshot: serverSnapshot("workspace-a"),
  requests: [],
  nextResponse: null,
  releaseResponse: () => { throw new Error("No held registration response"); },
  publish: async () => undefined,
  recoverySubscriberCount: () => 0,
  recoveryNotifications: 0,
  switchSource: () => undefined,
  bumpPolicy() {
    const policy = control.snapshot.registration_policy;
    if (policy == null) throw new Error("Missing fixture registration policy");
    control.snapshot = {
      ...control.snapshot,
      registration_policy: {
        ...policy,
        revision: policy.revision + 1,
        fields: policy.fields.map((field) => ({ ...field, title: "Externally changed nickname" })),
      },
    };
  },
};
window.registrationDraftTest = control;

export function ServerRegistrationDraftFixture() {
  const [source, setSource] = useState({ workspaceId: "workspace-a", epoch: 1 });
  control.switchSource = (workspaceId) => {
    control.snapshot = serverSnapshot(workspaceId);
    control.requests = [];
    control.nextResponse = null;
    control.recoveryNotifications = 0;
    setSource((current) => ({ workspaceId, epoch: current.epoch + 1 }));
  };
  const bundle = useMemo(() => {
    const recoverySubscribers = new Set<() => void>();
    const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(_command: string, protocol: string, payload: TRequest) => {
      if (control.snapshot.workspace_id !== source.workspaceId) throw new Error("Fixture source changed");
      control.requests.push({ protocol, payload: structuredClone(payload) });
      if (protocol === "server.control.snapshot") return structuredClone(control.snapshot) as TResponse;
      const previous = structuredClone(control.snapshot);
      const policy = control.snapshot.registration_policy;
      if (policy == null) throw new Error("Missing fixture registration policy");
      if (protocol === "server.control.join_password_set") {
        control.snapshot = { ...control.snapshot, join_password_configured: true };
      } else if (protocol === "server.control.join_password_disable") {
        control.snapshot = {
          ...control.snapshot,
          join_password_configured: false,
          registration_policy: policy.password_required
            ? { ...policy, password_required: false, revision: policy.revision + 1 }
            : policy,
        };
      } else if (protocol === "server.control.registration_policy_set") {
        const request = payload as ServerRegistrationPolicySetRequest;
        if (request.expected_revision !== policy.revision) throw { code: "server.registration_policy_changed" };
        if (request.password_required && !control.snapshot.join_password_configured) throw { code: "server.join_password_required" };
        control.snapshot = {
          ...control.snapshot,
          registration_policy: {
            ...policy, revision: policy.revision + 1,
            password_required: request.password_required, fields: structuredClone(request.fields),
          },
        };
      } else {
        throw new Error(`Unexpected server command: ${protocol}`);
      }
      const mode = control.nextResponse;
      control.nextResponse = null;
      const response = mode === "stale"
        ? { ...previous, stale: true, stale_reason_code: "server.snapshot_refresh_failed" }
        : structuredClone(control.snapshot);
      if (mode === "hold") await new Promise<void>((resolve) => { control.releaseResponse = resolve; });
      return response as TResponse;
    },
      async (listener) => {
        recoverySubscribers.add(listener);
        return () => { recoverySubscribers.delete(listener); };
      },
    );
    return {
      runtime,
      recoverySubscriberCount: () => recoverySubscribers.size,
      async publish() {
        if (recoverySubscribers.size !== 1) throw new Error("Missing active fixture recovery observer");
        control.recoveryNotifications += 1;
        for (const listener of recoverySubscribers) listener();
        await runtime.snapshot();
      },
    };
  }, [source]);
  const runtime = bundle.runtime;
  control.publish = bundle.publish;
  control.recoverySubscriberCount = bundle.recoverySubscriberCount;
  return (
    <ServerControlView
      presentation="full"
      initialPage="server"
      initialTab="authentication"
      serverRuntime={runtime}
      personalRuntime={personalRuntime}
      initialWorkspaceSnapshot={personalSnapshot}
      initialServerPort={28451}
    />
  );
}
