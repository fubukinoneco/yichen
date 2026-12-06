import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type {
  ServerAuthorizationManagementResponse,
  ServerAuthorizationManagementSnapshot,
  ServerAuthorizationSnapshot,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  AUTHORIZATION_MODIFY,
  authorizationDifference,
  authorizationFailure,
  canSelectAuthorizationGroup,
  copyAuthorization,
  permissionIsConfigurable,
  setAuthorizationPermission,
} from "../src/components/server/server-authorization-model.js";
import { ServerAuthorizationPanel } from "../src/components/server/server-authorization-panel.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { RemoteWorkspaceConnectionState } from "../src/platform/remote-capability-runtime.js";
import {
  createLocalServerAuthorizationRuntime,
  createRemoteServerAuthorizationRuntime,
} from "../src/platform/server-authorization-runtime.js";

const empty = (): ServerAuthorizationSnapshot => ({
  schema_version: 1,
  grants: [],
  file_rules: [],
});
const management = (
  workspace_id: string,
  local_owner = false,
): ServerAuthorizationManagementSnapshot => ({
  schema_version: 1,
  workspace_id,
  initialized: true,
  active: true,
  local_owner,
  groups: [
    {
      group_id: "core_administrator",
      display_name: "改名后的核心组",
      revision: 1,
      template_revision: 1,
      template: empty(),
    },
    {
      group_id: "member",
      display_name: "普通用户",
      revision: 1,
      template_revision: 1,
      template: empty(),
    },
  ],
  members: [],
  permissions: [
    {
      permission_id: AUTHORIZATION_MODIFY,
      display_name: null,
      definition_version: 1,
      security_epoch: 1,
      available: true,
    },
    {
      permission_id: "component:unknown:use",
      display_name: "待接入组件",
      definition_version: 3,
      security_epoch: 5,
      available: false,
    },
  ],
});

test("group transfer keeps personal permission semantics separate from first join", () => {
  const protectedTemplate = empty();
  protectedTemplate.grants.push({ permission_id: AUTHORIZATION_MODIFY, definition_version: 1, security_epoch: 1 });
  assert.equal(canSelectAuthorizationGroup(empty(), protectedTemplate, false), true);
  assert.equal(canSelectAuthorizationGroup(null, protectedTemplate, false), false);
  assert.equal(canSelectAuthorizationGroup(protectedTemplate, empty(), false), false);
  assert.equal(canSelectAuthorizationGroup(protectedTemplate, empty(), true), true);
});

test("member group selector describes retained snapshot and does not imply template copy", () => {
  const state = management("target");
  const template = empty();
  template.grants.push({ permission_id: AUTHORIZATION_MODIFY, definition_version: 1, security_epoch: 1 });
  state.groups.push({ group_id: "administrator", display_name: "管理员", revision: 1, template_revision: 1, template });
  state.members.push({ member_id: "3".repeat(32), display_name: "成员甲", status: "active", devices: [], authorization: {
    member_id: "3".repeat(32), group_id: "member", revision: 2, snapshot: empty(),
    copy_origin: { kind: "personal_edit", group_id: "member", template_revision: 1, operation_id: "old-edit" },
  } });
  const runtime = createRemoteServerAuthorizationRuntime("target", "identity:1", new RemoteWorkspaceConnectionState());
  const html = renderToStaticMarkup(<ServerAuthorizationPanel runtime={runtime} initialSnapshot={state} initialTab="members" />);
  assert.match(html, /title="转组保留个人权限；覆盖需另行确认"/);
  assert.match(html, /<option value="administrator">管理员<\/option>/);
});

test("local authorization uses its real direct request/response contract, never legacy envelope", async () => {
  const calls: unknown[] = [];
  const runtime = createLocalServerAuthorizationRuntime(
    "identity:1",
    async <T,>(command: string, args: Record<string, unknown>) => {
      calls.push({ command, args });
      return { kind: "snapshot", snapshot: management("host", true) } as T;
    },
  );
  assert.equal((await runtime.manage({ kind: "snapshot" })).kind, "snapshot");
  assert.deepEqual(calls, [
    {
      command: "server_authorization_manage",
      args: { request: { kind: "snapshot" } },
    },
  ]);
});

test("remote authorization is a fixed typed network bridge and rejects every local-only path", async () => {
  const calls: unknown[] = [];
  const runtime = createRemoteServerAuthorizationRuntime(
    "target-a",
    "identity:1",
    new RemoteWorkspaceConnectionState(),
    async <TRequest, TResponse>(
      command: string,
      protocol: string,
      payload: TRequest,
    ) => {
      calls.push({ command, protocol, payload });
      return {
        kind: "snapshot",
        snapshot: management("target-a"),
      } as TResponse;
    },
  );
  await runtime.manage({ kind: "snapshot" });
  await assert.rejects(
    runtime.manage({
      kind: "initialize",
      operation_id: "op",
      trace_id: "trace",
    }),
    { code: "server.owner_required" },
  );
  await assert.rejects(
    runtime.manage({ kind: "migration_dry_run", mappings: [] }),
    { code: "server.owner_required" },
  );
  await assert.rejects(
    runtime.manage({
      kind: "activate_migration",
      operation_id: "op",
      trace_id: "trace",
      plan: {
        groups: [],
        members: [],
        legacy_member_ids: [],
        forum_exposure: [],
      },
    }),
    { code: "server.owner_required" },
  );
  assert.deepEqual(calls, [
    {
      command: "workspace_server_authorization_manage",
      protocol: "workspace.server_authorization.manage",
      payload: { workspace_id: "target-a", request: { kind: "snapshot" } },
    },
  ]);
});

test("one failed source cannot pause another target; a resumed target rejects its late response", async () => {
  const state = new RemoteWorkspaceConnectionState();
  const a = createRemoteServerAuthorizationRuntime(
    "a",
    "identity:1",
    state,
    async () => {
      throw new DesktopRuntimeError(
        "remote.connection_refused",
        "authorization",
      );
    },
  );
  const b = createRemoteServerAuthorizationRuntime(
    "b",
    "identity:1",
    state,
    async <_TRequest, TResponse>() =>
      ({ kind: "snapshot", snapshot: management("b") }) as TResponse,
  );
  await assert.rejects(a.manage({ kind: "snapshot" }), {
    code: "remote.connection_refused",
  });
  assert.equal(state.isPaused("a"), true);
  assert.equal(state.isPaused("b"), false);
  assert.equal((await b.manage({ kind: "snapshot" })).kind, "snapshot");
  let release: (value: ServerAuthorizationManagementResponse) => void = () => {
    throw new Error("unstarted");
  };
  const late = createRemoteServerAuthorizationRuntime(
    "late",
    "identity:1",
    state,
    <_TRequest, TResponse>() =>
      new Promise<TResponse>((resolve) => {
        release = (response) => resolve(response as TResponse);
      }),
  );
  const pending = late.manage({ kind: "snapshot" });
  state.resume("late");
  release({ kind: "snapshot", snapshot: management("late") });
  await assert.rejects(pending, { code: "remote.request_context_changed" });
});

test("remote snapshot cannot claim native owner or substitute another workspace", async () => {
  for (const snapshot of [
    management("wrong-source"),
    management("target", true),
  ]) {
    const runtime = createRemoteServerAuthorizationRuntime(
      "target",
      "identity:1",
      new RemoteWorkspaceConnectionState(),
      async <_TRequest, TResponse>() =>
        ({ kind: "snapshot", snapshot }) as TResponse,
    );
    await assert.rejects(runtime.manage({ kind: "snapshot" }), {
      code: "remote.response_binding_invalid",
    });
  }
});

test("authenticated authorization bundle shares connection fences without native-owner fallback or cross-identity pause", async () => {
  let nativeCalls = 0;
  const invokeCommand = async <TRequest, TResponse>(
    _command: string,
    protocol: string,
    payload: TRequest,
  ) => {
    if (protocol === "workspace.remote_capability.invoke")
      throw new DesktopRuntimeError("remote.connection_refused", "fixture");
    return {
      kind: "snapshot",
      snapshot: management((payload as { workspace_id: string }).workspace_id),
    } as TResponse;
  };
  const native = async <T,>() => {
    nativeCalls += 1;
    return { kind: "snapshot", snapshot: management("local", true) } as T;
  };
  const first = createAuthenticatedServerRuntimeBundle(
    "identity:1",
    invokeCommand,
    undefined,
    native,
  );
  const second = createAuthenticatedServerRuntimeBundle(
    "identity:2",
    invokeCommand,
    undefined,
    native,
  );
  assert.equal(first.remoteAuthorization("a"), first.remoteAuthorization("a"));
  assert.notEqual(
    first.remoteAuthorization("a").contextKey,
    second.remoteAuthorization("a").contextKey,
  );
  await assert.rejects(
    first.remoteCapability.invoke({
      workspace_id: "a",
      content_id: "server.forum",
      action: "forum.boards_list",
      effect: "read_only",
      idempotency_key: null,
      arguments: {},
    }),
    { code: "remote.connection_refused" },
  );
  await assert.rejects(
    first.remoteAuthorization("a").manage({ kind: "snapshot" }),
    { code: "remote.connection_refused" },
  );
  assert.equal(
    (await first.remoteAuthorization("b").manage({ kind: "snapshot" })).kind,
    "snapshot",
  );
  assert.equal(
    (await second.remoteAuthorization("a").manage({ kind: "snapshot" })).kind,
    "snapshot",
  );
  assert.equal(
    nativeCalls,
    0,
    "all remote paths stay on the fixed network bridge",
  );
});

test("permission edits retain all file rules and unknown grants; unavailable components never gain permission", () => {
  const value = empty();
  value.grants.push({
    permission_id: "legacy:preserved",
    definition_version: 2,
    security_epoch: 3,
  });
  value.file_rules.push({
    rule_id: "rule",
    root_id: "root",
    directory_anchor: "anchor",
    root_security_generation: 7,
    definition_version: 4,
    include_descendants: true,
    allow: ["list", "download"],
    deny: ["delete"],
  });
  const catalog = management("target").permissions;
  const unavailable = catalog[1];
  const modify = catalog[0];
  assert.ok(unavailable && modify);
  assert.deepEqual(
    setAuthorizationPermission(value, unavailable, true, true),
    value,
  );
  const heldUnavailable = copyAuthorization(value);
  heldUnavailable.grants.push({
    permission_id: unavailable.permission_id,
    definition_version: 3,
    security_epoch: 5,
  });
  assert.equal(
    setAuthorizationPermission(
      heldUnavailable,
      unavailable,
      false,
      false,
    ).grants.some((grant) => grant.permission_id === unavailable.permission_id),
    false,
    "unavailable does not block explicit revocation of an existing grant",
  );
  assert.deepEqual(
    setAuthorizationPermission(value, modify, true, false),
    value,
  );
  const changed = setAuthorizationPermission(value, modify, true, true);
  assert.deepEqual(changed.file_rules, value.file_rules);
  assert.equal(
    changed.grants.some((grant) => grant.permission_id === "legacy:preserved"),
    true,
  );
  const cloned = copyAuthorization(value);
  assert.notEqual(cloned.file_rules[0]?.allow, value.file_rules[0]?.allow);
  assert.equal(
    permissionIsConfigurable({
      ...modify,
      permission_id: "module:server.pixel_room:manage",
    }),
    false,
  );
  assert.equal(
    permissionIsConfigurable({
      ...modify,
      permission_id: "module:system.mod_store:operate",
    }),
    false,
  );
  assert.deepEqual(authorizationDifference(value, changed).added, [
    AUTHORIZATION_MODIFY,
  ]);
});

test("failure classes are not success and preserve effect uncertainty", () => {
  assert.equal(
    authorizationFailure("server.authorization_conflict"),
    "conflict",
  );
  assert.equal(authorizationFailure("server.authorization_denied"), "denied");
  assert.equal(
    authorizationFailure("identity.authentication_required"),
    "denied",
  );
  assert.equal(
    authorizationFailure("server.owner_authentication_required"),
    "denied",
  );
  assert.equal(
    authorizationFailure("server.authorization_unavailable"),
    "unavailable",
  );
  assert.equal(
    authorizationFailure("remote.mutation_effect_uncertain"),
    "effect_uncertain",
  );
  assert.equal(
    authorizationFailure(new Error("remote.response_receive_failed")),
    "effect_uncertain",
  );
});

test("remote panel exposes only finite authorization views, not owner controls or opaque directory inputs", () => {
  const state = management("target");
  const runtime = createRemoteServerAuthorizationRuntime(
    "target",
    "identity:1",
    new RemoteWorkspaceConnectionState(),
  );
  const html = renderToStaticMarkup(
    <ServerAuthorizationPanel runtime={runtime} initialSnapshot={state} />,
  );
  assert.match(html, /共享用户与权限/);
  assert.match(html, /改名后的核心组/);
  assert.doesNotMatch(
    html,
    /初始化分组|激活分组授权|服务器邀请|监听容量|加入密码|纯服务器模式|像素管理员/,
  );
  assert.doesNotMatch(html, /opaque|宿主路径/);
});
