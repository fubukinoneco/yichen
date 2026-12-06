import assert from "node:assert/strict";
import test from "node:test";

import {
  createPersonalDeviceControlRuntime,
  type PersonalDeviceCommandInvoker,
  type PersonalDeviceControlSnapshot,
} from "../src/platform/personal-device-control-runtime.js";
import {
  createServerControlRuntime,
  SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL,
  type ServerControlCommandInvoker,
  type ServerControlListener,
  type ServerControlSnapshot,
} from "../src/platform/server-control-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

type RuntimeCall = Readonly<{
  tauri: string;
  protocol: string;
  payload: unknown;
}>;

test("workspace naming commands carry public profile only without opening services", async () => {
  const calls: Array<RuntimeCall> = [];
  await createPersonalDeviceControlRuntime(
    recordingInvoker(calls),
  ).setWorkspaceName("Research desk");
  await createServerControlRuntime(recordingInvoker(calls)).setProfile(
    "Research circle",
    "Shared research",
  );
  assert.deepEqual(calls, [
    {
      tauri: "workspace_interconnect_set_personal_name",
      protocol: "workspace.interconnect.personal_name_set",
      payload: { display_name: "Research desk" },
    },
    {
      tauri: "server_control_set_profile",
      protocol: "server.control.profile_set",
      payload: {
        display_name: "Research circle",
        public_description: "Shared research",
      },
    },
  ]);
});

function recordingInvoker(
  calls: Array<RuntimeCall>,
): ServerControlCommandInvoker {
  return async <TRequest, TResponse>(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ): Promise<TResponse> => {
    calls.push({ tauri, protocol, payload });
    return {} as TResponse;
  };
}

test("legacy status and device calls preserve native authorization rejection and inactive payloads", async () => {
  const calls: Array<RuntimeCall> = [];
  const denial = new DesktopRuntimeError(
    "server.authorization_management_required",
    "0123456789abcdef0123456789abcdef",
  );
  let active = true;
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ): Promise<TResponse> => {
      calls.push({ tauri, protocol, payload });
      if (active) throw denial;
      return {} as TResponse;
    },
  );
  await assert.rejects(
    runtime.setMemberStatus("member-01", "suspended"),
    (cause) => cause === denial,
  );
  await assert.rejects(
    runtime.revokeMemberDevice("member-01", "device-01"),
    (cause) => cause === denial,
  );
  active = false;
  await runtime.setMemberStatus("member-01", "suspended");
  await runtime.revokeMemberDevice("member-01", "device-01");
  const expected = [
    {
      tauri: "server_control_set_member_status",
      protocol: "server.control.member_status_set",
      payload: { member_id: "member-01", status: "suspended" },
    },
    {
      tauri: "server_control_revoke_member_device",
      protocol: "server.control.member_device_revoke",
      payload: { member_id: "member-01", device_id: "device-01" },
    },
  ];
  assert.deepEqual(calls, [...expected, ...expected]);
});

test("server capacity updates return listener metrics without a database snapshot command", async () => {
  const calls: Array<RuntimeCall> = [];
  const listener: ServerControlListener = {
    desired_enabled: true,
    enabled: true,
    state: "listening",
    recovery_state: "succeeded",
    listen_addresses: ["https://127.0.0.1:28451"],
    connection_capacity: 2,
    active_connections: 6,
    rejected_connections: 3,
    worker_spawn_failures: 0,
  };
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ): Promise<TResponse> => {
      calls.push({ tauri, protocol, payload });
      return listener as TResponse;
    },
  );
  assert.strictEqual(await runtime.setListenerCapacity(2), listener);
  assert.deepEqual(calls, [
    {
      tauri: "server_control_set_listener_capacity",
      protocol: "server.control.listener_capacity.set",
      payload: { capacity: 2 },
    },
  ]);
});

test("server PDI exposure writes bind the current workspace and return without a snapshot IPC", async () => {
  const calls: RuntimeCall[] = [];
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ) => {
      calls.push({ tauri, protocol, payload });
      return payload as unknown as TResponse;
    },
  );
  for (const exposed of [true, false]) {
    assert.deepEqual(await runtime.setPdiExposure("a".repeat(32), exposed), {
      workspace_id: "a".repeat(32),
      exposed,
    });
  }
  assert.deepEqual(
    calls,
    [true, false].map((exposed) => ({
      tauri: "server_control_set_pdi_exposure",
      protocol: "server.control.pdi_exposure_set",
      payload: { workspace_id: "a".repeat(32), exposed },
    })),
  );
});

test("server PDI exposure invalidates an older snapshot after either commit or uncertain failure", async () => {
  for (const fails of [false, true]) {
    const pending = deferred<ServerControlSnapshot>();
    const latest = { ...serverStatus(true), pdi_server_exposed: true };
    const protocols: string[] = [];
    let reads = 0;
    const runtime = createServerControlRuntime(
      async <_TRequest, TResponse>(_tauri: string, protocol: string) => {
        protocols.push(protocol);
        if (protocol === "server.control.snapshot") {
          reads += 1;
          return (
            reads === 1 ? pending.promise : Promise.resolve(latest)
          ) as Promise<TResponse>;
        }
        if (fails) throw new Error("response lost after commit");
        return { workspace_id: "workspace", exposed: true } as TResponse;
      },
    );
    const read = runtime.snapshot();
    const write = runtime.setPdiExposure("workspace", true);
    if (fails) await assert.rejects(write, /response lost/);
    else await write;
    assert.equal(
      reads,
      1,
      "a write does not issue an unconditional snapshot read",
    );
    pending.resolve({ ...serverStatus(true), pdi_server_exposed: false });
    assert.strictEqual(await read, latest);
    assert.deepEqual(protocols, [
      "server.control.snapshot",
      "server.control.pdi_exposure_set",
      "server.control.snapshot",
    ]);
  }
});

test("member profile edit uses the owner management command and generic form answers", async () => {
  const calls: Array<RuntimeCall> = [];
  const runtime = createServerControlRuntime(recordingInvoker(calls));
  const request = {
    member_id: "member-01",
    display_name: "Renamed member",
    admin_note: "Private administration note",
    answers: [{ field_id: "custom_department", value: "Research" }],
  };
  await runtime.setMemberProfile(request);
  assert.deepEqual(calls, [
    {
      tauri: "server_control_set_member_profile",
      protocol: "server.control.member_profile_set",
      payload: request,
    },
  ]);
});

test("server control sends registration and publication but retires legacy role writes", async () => {
  const calls: Array<RuntimeCall> = [];
  const runtime = createServerControlRuntime(recordingInvoker(calls));

  await runtime.setRegistrationPolicy(4, true, [
    {
      field_id: "user_nickname",
      title: "用户昵称：",
      description: "服务器显示名称",
      required: true,
      input_kind: "short_text",
      sort_order: 10,
    },
  ]);
  await assert.rejects(
    runtime.setRoles(8, [
      {
        role_id: "member",
        display_name: "普通用户",
        kind: "member",
        rank: 100,
        system_role: true,
      },
      {
        role_id: "administrator",
        display_name: "管理员",
        kind: "administrator",
        rank: 200,
        system_role: true,
      },
    ]),
    /server.authorization_legacy_roles_retired/,
  );
  await assert.rejects(
    runtime.setMemberRole("member-01", "member"),
    /server.authorization_legacy_roles_retired/,
  );
  await runtime.setContentAvailability("server.forum", true, 9, [
    "member",
    "administrator",
  ]);
  await runtime.reviewApplication("application-01", true, "member");

  assert.deepEqual(calls, [
    {
      tauri: "server_control_set_registration_policy",
      protocol: "server.control.registration_policy_set",
      payload: {
        expected_revision: 4,
        password_required: true,
        fields: [
          {
            field_id: "user_nickname",
            title: "用户昵称：",
            description: "服务器显示名称",
            required: true,
            input_kind: "short_text",
            sort_order: 10,
          },
        ],
      },
    },
    {
      tauri: "server_control_set_content_availability",
      protocol: "server.control.content_availability_set",
      payload: {
        content_id: "server.forum",
        enabled: true,
        expected_policy_generation: 9,
        allowed_role_ids: ["administrator", "member"],
      },
    },
    {
      tauri: "server_control_review_application",
      protocol: "server.control.application_review",
      payload: {
        application_id: "application-01",
        approve: true,
        primary_role_id: "member",
      },
    },
  ]);
  assert.equal("setPersonalHosting" in runtime, false);
});

test("server control runtime retains health across a successful write snapshot", async () => {
  const health = {
    schema_version: 1,
    state: "healthy",
    database_state: "healthy",
    listener_state: "healthy",
    warning_counts: {
      pending_applications: 0,
      members: 0,
      member_devices: 0,
      orphan_member_devices: 0,
    },
    migration_target_version: 9,
    recovery_attempts: 0,
    checked_at_unix_ms: 100,
  } as const;
  const responses = [
    {
      initialized: true,
      workspace_id: "workspace-a",
      health,
    },
    {
      initialized: true,
      workspace_id: "workspace-a",
    },
  ];
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      _tauri: string,
      _protocol: string,
      _payload: TRequest,
    ): Promise<TResponse> => responses.shift() as TResponse,
  );

  await runtime.snapshot();
  const afterWrite = await runtime.setListenerEnabled(true);

  assert.deepEqual(
    afterWrite.health,
    health as ServerControlSnapshot["health"],
  );
});

test("server control runtime coalesces concurrent read-only snapshots", async () => {
  let resolveSnapshot: (value: ServerControlSnapshot) => void = () => {
    throw new Error("snapshot resolver was not installed");
  };
  let invocationCount = 0;
  const runtime = createServerControlRuntime(
    <TRequest, TResponse>(
      _tauri: string,
      _protocol: string,
      _payload: TRequest,
    ): Promise<TResponse> => {
      invocationCount += 1;
      return new Promise<ServerControlSnapshot>((resolve) => {
        resolveSnapshot = resolve;
      }) as Promise<TResponse>;
    },
  );

  const first = runtime.snapshot();
  const second = runtime.snapshot();
  assert.strictEqual(first, second);
  assert.equal(invocationCount, 1);
  resolveSnapshot({
    initialized: false,
    workspace_id: null,
    health: null,
  } as ServerControlSnapshot);
  await first;

  const third = runtime.snapshot();
  assert.equal(invocationCount, 2);
  assert.notStrictEqual(third, first);
});

test("server control runtime exposes the listener recovery notification contract", async () => {
  let subscribedListener: (() => void) | null = null;
  let stopped = false;
  let notifications = 0;
  const runtime = createServerControlRuntime(
    recordingInvoker([]),
    async (listener) => {
      subscribedListener = listener;
      return () => {
        stopped = true;
      };
    },
  );

  const stop = await runtime.subscribeListenerRecoveryChanged(() => {
    notifications += 1;
  });
  assert.equal(
    SERVER_LISTENER_RECOVERY_CHANGED_CHANNEL,
    "yichen://server-listener-recovery-changed",
  );
  assert.ok(subscribedListener !== null);
  callRequiredListener(subscribedListener);
  assert.equal(notifications, 1);
  stop();
  assert.equal(stopped, true);
});

function callRequiredListener(listener: (() => void) | null): void {
  assert.ok(listener !== null);
  listener();
}

test("server health inspection and repair use separate explicit commands", async () => {
  const calls: Array<RuntimeCall> = [];
  const runtime = createServerControlRuntime(recordingInvoker(calls));

  await runtime.refreshHealth();
  await runtime.repair();

  assert.deepEqual(calls, [
    {
      tauri: "server_control_health_refresh",
      protocol: "server.control.health_refresh",
      payload: {},
    },
    {
      tauri: "server_control_repair",
      protocol: "server.control.repair",
      payload: {},
    },
  ]);
});

test("personal device runtime owns only same-identity hosting commands", async () => {
  const calls: Array<RuntimeCall> = [];
  const invokeCommand: PersonalDeviceCommandInvoker = recordingInvoker(calls);
  const runtime = createPersonalDeviceControlRuntime(invokeCommand);

  await runtime.snapshot();
  await runtime.setHosting(true);

  assert.deepEqual(calls, [
    {
      tauri: "workspace_interconnect_snapshot",
      protocol: "workspace.interconnect.snapshot",
      payload: {},
    },
    {
      tauri: "workspace_interconnect_set_personal_hosting",
      protocol: "workspace.interconnect.personal_hosting_set",
      payload: { enabled: true },
    },
  ]);
  assert.equal("setContentAvailability" in runtime, false);
  assert.equal("setRoles" in runtime, false);
  assert.equal("setJoinPassword" in runtime, false);
  assert.equal("disableJoinPassword" in runtime, false);
});

test("server sidebar broadcasts existing successful replies and isolates failed or removed observers", async () => {
  const pending = deferred<ServerControlSnapshot>();
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      _tauri: string,
      protocol: string,
      _payload: TRequest,
    ) =>
      (protocol === "server.control.snapshot"
        ? pending.promise
        : Promise.resolve(serverStatus(true))) as Promise<TResponse>,
  );
  const observed: ServerControlSnapshot[] = [];
  assert.ok(runtime.subscribeSnapshot);
  const stopBroken = runtime.subscribeSnapshot(() => {
    throw new Error("view failed");
  });
  const stop = runtime.subscribeSnapshot((value) => observed.push(value));
  const written = await runtime.setListenerEnabled(true);
  assert.equal(written.listener.state, "listening");
  assert.deepEqual(observed, [written]);
  const read = runtime.snapshot();
  stop();
  pending.resolve(serverStatus(false));
  await read;
  assert.deepEqual(observed, [written]);
  stopBroken();
});

test("a server read started before a successful mutation cannot publish or return the old snapshot", async () => {
  const pending = deferred<ServerControlSnapshot>();
  let reads = 0;
  const latest = serverStatus(true);
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      _tauri: string,
      protocol: string,
      _payload: TRequest,
    ) => {
      if (protocol !== "server.control.snapshot") return latest as TResponse;
      reads += 1;
      return (
        reads === 1 ? pending.promise : Promise.resolve(latest)
      ) as Promise<TResponse>;
    },
  );
  const observed: ServerControlSnapshot[] = [];
  assert.ok(runtime.subscribeSnapshot);
  runtime.subscribeSnapshot((value) => observed.push(value));
  const read = runtime.snapshot();
  await runtime.setListenerEnabled(true);
  pending.resolve(serverStatus(false));
  assert.strictEqual(await read, latest);
  assert.equal(reads, 2, "only the superseded read needs one fresh follow-up");
  assert.deepEqual(observed, [latest, latest]);
});

test("a superseded failed server read does not mask a successful host change", async () => {
  const pending = deferred<ServerControlSnapshot>();
  let reads = 0;
  const latest = serverStatus(true);
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      _tauri: string,
      protocol: string,
      _payload: TRequest,
    ) => {
      if (protocol !== "server.control.snapshot") return latest as TResponse;
      reads += 1;
      return (
        reads === 1 ? pending.promise : Promise.resolve(latest)
      ) as Promise<TResponse>;
    },
  );
  const read = runtime.snapshot();
  await runtime.setListenerEnabled(true);
  pending.reject(new Error("old read failed"));
  assert.strictEqual(await read, latest);
  assert.equal(reads, 2);
});

test("server subscriptions do not receive operations started before their scope mounted", async () => {
  const pending = deferred<ServerControlSnapshot>();
  const runtime = createServerControlRuntime(
    async <_TRequest, TResponse>() => pending.promise as Promise<TResponse>,
  );
  const previous = runtime.setListenerEnabled(true);
  const observed: ServerControlSnapshot[] = [];
  assert.ok(runtime.subscribeSnapshot);
  runtime.subscribeSnapshot((value) => observed.push(value));
  const next = serverStatus(true);
  pending.resolve(next);
  assert.strictEqual(await previous, next);
  assert.deepEqual(observed, []);
  await runtime.snapshot();
  assert.deepEqual(observed, [next]);
});

test("capacity notifications reuse the listener-only response without a database read", async () => {
  const calls: RuntimeCall[] = [];
  const status = serverStatus(true).listener;
  const runtime = createServerControlRuntime(
    async <TRequest, TResponse>(
      tauri: string,
      protocol: string,
      payload: TRequest,
    ) => {
      calls.push({ tauri, protocol, payload });
      return status as TResponse;
    },
  );
  const observed: ServerControlListener[] = [];
  assert.ok(runtime.subscribeListenerStatus);
  runtime.subscribeListenerStatus(() => {
    throw new Error("broken view");
  });
  const stop = runtime.subscribeListenerStatus((value) => observed.push(value));
  assert.strictEqual(await runtime.setListenerCapacity(32), status);
  assert.deepEqual(observed, [status]);
  assert.deepEqual(
    calls.map((call) => call.protocol),
    ["server.control.listener_capacity.set"],
  );
  stop();
  await runtime.setListenerCapacity(32);
  assert.deepEqual(observed, [status]);
});

test("personal sidebar retries a shared pre-mutation read directly once and preserves ordinary shared reads", async () => {
  const pending = deferred<PersonalDeviceControlSnapshot>();
  const latest = personalStatus(true);
  let sharedReads = 0;
  let directReads = 0;
  const runtime = createPersonalDeviceControlRuntime(
    async <TRequest, TResponse>(
      _tauri: string,
      protocol: string,
      _payload: TRequest,
    ) => {
      if (protocol === "workspace.interconnect.snapshot") directReads += 1;
      return latest as TResponse;
    },
    () => {
      sharedReads += 1;
      return sharedReads === 1 ? pending.promise : Promise.resolve(latest);
    },
  );
  const observed: PersonalDeviceControlSnapshot[] = [];
  assert.ok(runtime.subscribeSnapshot);
  runtime.subscribeSnapshot((value) => observed.push(value));
  const read = runtime.snapshot();
  await runtime.setHosting(true);
  pending.resolve(personalStatus(false));
  assert.strictEqual(await read, latest);
  assert.equal(directReads, 1);
  assert.deepEqual(observed, [latest, latest]);
  await runtime.setHosting(false);
  await runtime.snapshot();
  assert.equal(
    directReads,
    1,
    "an ordinary mutation without a pending read does not force another direct read",
  );
  assert.equal(sharedReads, 2);
});

test("personal notifications fence late and removed subscribers and observer exceptions", async () => {
  const pending = deferred<PersonalDeviceControlSnapshot>();
  const runtime = createPersonalDeviceControlRuntime(
    async <_TRequest, TResponse>() => pending.promise as Promise<TResponse>,
  );
  const observed: PersonalDeviceControlSnapshot[] = [];
  assert.ok(runtime.subscribeSnapshot);
  const stop = runtime.subscribeSnapshot((value) => observed.push(value));
  runtime.subscribeSnapshot(() => {
    throw new Error("broken view");
  });
  const old = runtime.setHosting(true);
  stop();
  const nextObserved: PersonalDeviceControlSnapshot[] = [];
  runtime.subscribeSnapshot((value) => nextObserved.push(value));
  const latest = personalStatus(true);
  pending.resolve(latest);
  assert.strictEqual(await old, latest);
  assert.deepEqual(observed, []);
  assert.deepEqual(nextObserved, []);
  assert.strictEqual(await runtime.setHosting(true), latest);
  assert.deepEqual(nextObserved, [latest]);
});

function serverStatus(enabled: boolean): ServerControlSnapshot {
  return {
    schema_version: 1,
    initialized: true,
    server_id: "server",
    workspace_id: "workspace",
    server_supported: true,
    display_name: "Server",
    join_password_configured: false,
    policy_generation: 1,
    roles: [],
    pending_applications: [],
    members: [],
    content: [],
    listener: {
      desired_enabled: enabled,
      enabled,
      state: enabled ? "listening" : "stopped",
      recovery_state: enabled ? "succeeded" : "not_requested",
      listen_addresses: [],
      connection_capacity: 32,
      active_connections: 0,
      rejected_connections: 0,
      worker_spawn_failures: 0,
    },
    stale: false,
    refreshed_at_unix_ms: 100,
  };
}

function personalStatus(enabled: boolean): PersonalDeviceControlSnapshot {
  return {
    schema_version: 1,
    workspaces: {
      schema_version: 1,
      active_workspace_id: "workspace",
      entries: [],
    },
    hosting_mode: enabled ? "personal_device" : "none",
    personal_hosting: {
      supported: true,
      enabled,
      beichen_enabled: false,
      join_password_configured: false,
      listener_state: enabled ? "listening" : "stopped",
      listen_addresses: [],
    },
  };
}

function deferred<T>(): Readonly<{
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (cause: unknown) => void;
}> {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}
