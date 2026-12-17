import assert from "node:assert/strict";
import test from "node:test";
import { joinErrorMessage } from "../src/components/workspaces/workspace-management-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { RemoteWorkspaceConnectionState } from "../src/platform/remote-capability-runtime.js";
import { createServerControlRuntime } from "../src/platform/server-control-runtime.js";
import {
  createWorkspaceInterconnectRuntime,
  type WorkspaceInterconnectCommandInvoker,
  type WorkspaceInterconnectSnapshot,
} from "../src/platform/workspace-interconnect-runtime.js";

const snapshot: WorkspaceInterconnectSnapshot = {
  schema_version: 1,
  hosting_mode: "none",
  workspaces: { schema_version: 1, active_workspace_id: "local", entries: [] },
  personal_hosting: {
    supported: false,
    enabled: false,
    beichen_enabled: false,
    join_password_configured: false,
    listener_state: "stopped",
    invitation_code: null,
    listen_addresses: [],
    tls_fingerprint: null,
    error_code: null,
  },
};

test("account registration keeps the account password separate from answers and the entry password", async () => {
  const calls: unknown[] = [];
  const invoke: WorkspaceInterconnectCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return snapshot as TResponse;
  };
  const request = {
    join: {
      target: "server" as const,
      invitation_code: "invitation",
      server_nickname: "Nickname",
      join_password: "registration-gate",
      registration_policy_revision: 1,
      registration_answers: [{ field_id: "user_nickname", value: "Nickname" }],
    },
    account: { account_name: "alice", password: "account-password" },
  };
  const runtime = createWorkspaceInterconnectRuntime(invoke);
  assert.deepEqual(await runtime.registerServerAccount?.(request), snapshot);
  assert.deepEqual(calls, [
    {
      tauri: "workspace_server_account_register",
      protocol: "workspace.server_account.register",
      payload: request,
    },
  ]);
  assert.equal(
    JSON.stringify(request.join.registration_answers).includes("password"),
    false,
  );
});

test("explicit account login resumes only its authenticated workspace and retires old in-flight reads", async () => {
  const state = new RemoteWorkspaceConnectionState();
  for (const workspace of ["target", "other"]) {
    await assert.rejects(
      state.run(workspace, async () => {
        throw new DesktopRuntimeError("server.account_login_required", "test");
      }),
    );
  }
  const calls: unknown[] = [];
  const invoke: WorkspaceInterconnectCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return { workspace_id: "target", snapshot } as TResponse;
  };
  const runtime = createWorkspaceInterconnectRuntime(invoke, state);
  const login = await runtime.loginServerAccount?.({
    invitation_code: "invitation",
    account_name: "alice",
    password: "account-password",
  });
  assert.equal(state.isPaused("target"), false);
  assert.equal(login?.workspace_id, "target");
  assert.equal(login?.snapshot, snapshot);
  assert.equal(state.isPaused("other"), true);
  assert.deepEqual(calls, [
    {
      tauri: "workspace_server_account_login",
      protocol: "workspace.server_account.login",
      payload: {
        invitation_code: "invitation",
        account_name: "alice",
        password: "account-password",
      },
    },
  ]);

  let finish: (() => void) | undefined;
  const stale = state.run(
    "target",
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );
  await runtime.loginServerAccount?.({
    invitation_code: "invitation",
    account_name: "bob",
    password: "another-password",
  });
  finish?.();
  await assert.rejects(
    stale,
    (error: unknown) =>
      error instanceof DesktopRuntimeError &&
      error.code === "remote.request_context_changed",
  );
});

test("account login errors stay specific without revealing whether the account exists", () => {
  assert.match(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.name_invalid", "test"),
    ),
    /账号需为/,
  );
  assert.match(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.password_invalid", "test"),
    ),
    /账号密码需为/,
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.credentials_rejected", "test"),
    ),
    "账号或密码不正确，或账号当前不可登录",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.name_unavailable", "test"),
    ),
    "这个账号已被注册，请登录已有账号或更换账号名",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError("server.account_login_required", "test"),
    ),
    "登录已失效，请重新登录服务器账号",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.server_identity_changed", "test"),
    ),
    "服务器身份与本机记录不一致，已停止发送账号密码；请核实邀请来源",
  );
  assert.equal(
    joinErrorMessage(
      new DesktopRuntimeError("server.account.device_limit_reached", "test"),
    ),
    "这个账号的设备数已达到上限，请联系服务器管理员",
  );
});

test("administrator reset and account management use dedicated commands", async () => {
  const calls: unknown[] = [];
  const invoke: WorkspaceInterconnectCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return snapshot as TResponse;
  };
  await createWorkspaceInterconnectRuntime(invoke).manageServerAccount?.({
    workspace_id: "workspace",
    action: { kind: "logout", all_devices: true },
  });
  await createServerControlRuntime(invoke).resetAccountPassword?.(
    "member",
    "replacement-password",
  );
  assert.deepEqual(calls, [
    {
      tauri: "workspace_server_account_manage",
      protocol: "workspace.server_account.manage",
      payload: {
        workspace_id: "workspace",
        action: { kind: "logout", all_devices: true },
      },
    },
    {
      tauri: "server_control_account_password_reset",
      protocol: "server.control.account_password_reset",
      payload: { member_id: "member", new_password: "replacement-password" },
    },
  ]);
});

test("target locators reach prepare join account login and reconnect without rewriting invitations", async () => {
  const calls: Array<{ tauri: string; protocol: string; payload: unknown }> =
    [];
  const invoke: WorkspaceInterconnectCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return (
      tauri === "workspace_server_account_login"
        ? { workspace_id: "target", snapshot }
        : snapshot
    ) as TResponse;
  };
  const runtime = createWorkspaceInterconnectRuntime(invoke);
  const locator = "https://ddns.example:28451";
  const join = {
    target: "server" as const,
    invitation_code: "unchanged-signed-invitation",
    target_locator: locator,
    server_nickname: "Nickname",
    join_password: null,
    registration_policy_revision: null,
    registration_answers: [],
  };
  await runtime.prepareServerJoin(join.invitation_code, locator);
  await runtime.join(join);
  await runtime.registerServerAccount?.({
    join,
    account: { account_name: "alice", password: "synthetic-account-password" },
  });
  await runtime.loginServerAccount?.({
    invitation_code: join.invitation_code,
    target_locator: locator,
    account_name: "alice",
    password: "synthetic-account-password",
  });
  await runtime.reconnect("target", locator);
  assert.deepEqual(calls[0]?.payload, {
    invitation_code: join.invitation_code,
    target_locator: locator,
  });
  assert.equal((calls[1]?.payload as typeof join).target_locator, locator);
  assert.equal(
    (calls[1]?.payload as typeof join).invitation_code,
    join.invitation_code,
  );
  assert.equal(
    (calls[2]?.payload as { join: typeof join }).join.target_locator,
    locator,
  );
  assert.equal(
    (calls[3]?.payload as { target_locator: string }).target_locator,
    locator,
  );
  assert.deepEqual(calls[4]?.payload, {
    workspace_id: "target",
    target_locator: locator,
  });

  await runtime.prepareServerJoin(join.invitation_code);
  await runtime.reconnect("target");
  assert.deepEqual(calls[5]?.payload, {
    invitation_code: join.invitation_code,
  });
  assert.deepEqual(calls[6]?.payload, { workspace_id: "target" });
});

test("locator editing echoes the native account binding and revision and clears explicitly", async () => {
  const calls: unknown[] = [];
  const result = {
    workspace_id: "target",
    locator_binding_id: "ab".repeat(32),
    target_locator: "https://ddns.example:443",
    locator_revision: 3,
  };
  const invoke: WorkspaceInterconnectCommandInvoker = async <
    TRequest,
    TResponse,
  >(
    tauri: string,
    protocol: string,
    payload: TRequest,
  ) => {
    calls.push({ tauri, protocol, payload });
    return result as TResponse;
  };
  const state = new RemoteWorkspaceConnectionState();
  await assert.rejects(
    state.run("target", async () => {
      throw new DesktopRuntimeError(
        "server.account_login_required",
        "synthetic",
      );
    }),
  );
  const runtime = createWorkspaceInterconnectRuntime(invoke, state);
  assert.deepEqual(await runtime.getTargetLocator?.("target"), result);
  await runtime.setTargetLocator?.(
    "target",
    null,
    result.locator_binding_id,
    result.locator_revision,
  );
  assert.equal(
    state.isPaused("target"),
    true,
    "editing a location is not authentication or permission to resume",
  );
  assert.deepEqual(calls, [
    {
      tauri: "workspace_interconnect_get_target_locator",
      protocol: "workspace.interconnect.target_locator_get",
      payload: { workspace_id: "target" },
    },
    {
      tauri: "workspace_interconnect_set_target_locator",
      protocol: "workspace.interconnect.target_locator_set",
      payload: {
        workspace_id: "target",
        target_locator: null,
        expected_locator_binding_id: result.locator_binding_id,
        expected_locator_revision: result.locator_revision,
      },
    },
  ]);
});
