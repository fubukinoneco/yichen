import assert from "node:assert/strict";
import test from "node:test";

import {
  BEICHEN_ASSIGNABLE_HARD_PERMISSIONS,
  BEICHEN_GOVERNANCE_BRIDGE_ACTIONS,
  BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
  BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
  BEICHEN_GOVERNANCE_BRIDGE_VERSION,
  BEICHEN_GOVERNANCE_COMMANDS,
  BEICHEN_HARD_PERMISSIONS,
  type BeichenGovernanceBridgeRequest,
  beichenGovernanceBridgeOrigin,
  beichenGovernanceBridgeReady,
  decodeBeichenGovernanceBridgeRequest,
  dispatchBeichenGovernanceBridgeRequest,
  isTrustedBeichenGovernanceBridgeEvent,
} from "../src/platform/beichen-governance-runtime.js";

const addAdminRequest: BeichenGovernanceBridgeRequest = {
  source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
  version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
  request_id: "governance-request-1",
  action: "proposal_create",
  payload: {
    kind: "add_external_core_admin",
    reason: "新增已核实的核心管理员",
    target_person_id: "PID_PERSON_01",
    personality: null,
    work_mode_id: null,
    work_mode_prompt: null,
  },
};

test("core status query is read-only and returns the authoritative switch revision", async () => {
  const query: BeichenGovernanceBridgeRequest = {
    ...addAdminRequest,
    action: "beichen_core_status",
    payload: {},
  };
  assert.equal(decodeBeichenGovernanceBridgeRequest(query).status, "accepted");
  for (const payload of [{ enabled: true }, { password: "password" }]) {
    assert.equal(
      decodeBeichenGovernanceBridgeRequest({ ...query, payload }).status,
      "rejected",
    );
  }
  const calls: unknown[] = [];
  const result = await dispatchBeichenGovernanceBridgeRequest(
    query,
    async <T>(command: string, args?: unknown) => {
      calls.push({ command, args });
      return { enabled: true, governance_revision: 17 } as T;
    },
  );
  assert.deepEqual(calls, [
    { command: "governance_beichen_core_status", args: undefined },
  ]);
  assert.equal(result.ok, true);
  if (result.ok) {
    assert.deepEqual(result.result, { enabled: true, governance_revision: 17 });
  }
});

test("tool automatic approval has an independent protected switch and read-only query", async () => {
  const request: BeichenGovernanceBridgeRequest = {
    ...addAdminRequest,
    action: "root_set_tool_auto_approve",
    payload: {
      voter_person_id: "PID_PERSON_01",
      password: "password",
      reason: "Approve tools",
      enabled: true,
    },
  };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(request).status,
    "accepted",
  );
  for (const payload of [
    { ...request.payload, enabled: "true" },
    { ...request.payload, password: "" },
    { ...request.payload, beichen_core_enabled: true },
    { ...request.payload, permanent: true },
  ])
    assert.equal(
      decodeBeichenGovernanceBridgeRequest({ ...request, payload }).status,
      "rejected",
    );
  const calls: unknown[] = [];
  const invoke = async <T>(command: string, args?: unknown) => {
    calls.push({ command, args });
    return { enabled: false } as T;
  };
  await dispatchBeichenGovernanceBridgeRequest(request, invoke);
  const query: BeichenGovernanceBridgeRequest = {
    ...addAdminRequest,
    action: "tool_approval_settings",
    payload: {},
  };
  assert.equal(decodeBeichenGovernanceBridgeRequest(query).status, "accepted");
  await dispatchBeichenGovernanceBridgeRequest(query, invoke);
  assert.deepEqual(calls, [
    {
      command: "governance_root_set_tool_auto_approve",
      args: { request: request.payload },
    },
    { command: "governance_tool_approval_settings", args: undefined },
  ]);
});

test("unified basic persona bridge validates the entire candidate without admitting extra controls", () => {
  const payload = {
    kind: "persona_update",
    reason: "Save complete page",
    basic_persona: {
      appearance: { ai_name: "Name", avatar_data_url: null as string | null },
      personality: "",
      work_modes: [
        { mode_id: 1, title: "Daily", prompt: "" },
        { mode_id: 2, title: "Focus", prompt: "Focus" },
      ],
      work_mode_selection: { scope_key: "desktop-scope", mode_id: 2 },
      expected_base_revision: "a".repeat(64),
    },
  };
  const request = { ...addAdminRequest, payload };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(request).status,
    "accepted",
  );
  for (const invalid of [
    { ...payload, personality: null },
    { ...payload, kind: "work_mode_update" },
    {
      ...payload,
      basic_persona: { ...payload.basic_persona, active_work_modes: {} },
    },
    {
      ...payload,
      basic_persona: {
        ...payload.basic_persona,
        expected_base_revision: "stale-not-hash",
      },
    },
    {
      ...payload,
      basic_persona: {
        ...payload.basic_persona,
        work_modes: [{ mode_id: 1, title: "Daily", prompt: "x".repeat(32769) }],
      },
    },
    {
      ...payload,
      basic_persona: {
        ...payload.basic_persona,
        work_mode_selection: { scope_key: "desktop", mode_id: 3 },
      },
    },
    {
      ...payload,
      basic_persona: {
        ...payload.basic_persona,
        appearance: {
          ai_name: "Name",
          avatar_data_url: null,
          password: "private",
        },
      },
    },
  ])
    assert.equal(
      decodeBeichenGovernanceBridgeRequest({ ...request, payload: invalid })
        .status,
      "rejected",
    );
  const withAvatar = structuredClone(payload);
  withAvatar.basic_persona.appearance.avatar_data_url =
    "data:image/png;base64," + Buffer.alloc(1024 * 1024).toString("base64");
  assert.equal(
    decodeBeichenGovernanceBridgeRequest({ ...request, payload: withAvatar })
      .status,
    "accepted",
  );
  const oversized = structuredClone(payload);
  oversized.basic_persona.work_modes = Array.from(
    { length: 99 },
    (_, index) => ({
      mode_id: index + 1,
      title: "Mode",
      prompt: "x".repeat(32768),
    }),
  );
  assert.equal(
    decodeBeichenGovernanceBridgeRequest({ ...request, payload: oversized })
      .status,
    "rejected",
  );
});

test("proposal detail preserves safe diagnostics and one MiB avatars but caps the four MiB frame", async () => {
  const request: BeichenGovernanceBridgeRequest = {
    ...addAdminRequest,
    action: "proposal_get",
    payload: { proposal_id: "proposal-test" },
  };
  const detail = {
    proposal: { state: "apply_failed" },
    failure_code: "beichen.governance.persona.base_revision_mismatch",
    candidate_content: { avatar: Buffer.alloc(1024 * 1024).toString("base64") },
  };
  const accepted = await dispatchBeichenGovernanceBridgeRequest(
    request,
    async <T>() => detail as T,
  );
  assert.equal(accepted.ok, true);
  if (accepted.ok) assert.deepEqual(accepted.result, detail);
  const rejected = await dispatchBeichenGovernanceBridgeRequest(
    request,
    async <T>() =>
      ({
        ...detail,
        candidate_content: { avatar: "x".repeat(4 * 1024 * 1024) },
      }) as T,
  );
  assert.equal(rejected.ok, false);
  if (!rejected.ok)
    assert.equal(
      rejected.error_code,
      "beichen.governance.bridge.response_too_large",
    );
});

test("governance bridge exposes only fixed governance actions and commands", () => {
  assert.equal(
    BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    "yichen.beichen.governance",
  );
  assert.equal(
    BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    "yichen.desktop.governance",
  );
  assert.equal(BEICHEN_GOVERNANCE_BRIDGE_VERSION, 1);
  assert.deepEqual(beichenGovernanceBridgeReady(), {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: 1,
    ready: true,
  });
  assert.deepEqual(Object.keys(BEICHEN_GOVERNANCE_COMMANDS), [
    ...BEICHEN_GOVERNANCE_BRIDGE_ACTIONS,
  ]);
  assert.equal(BEICHEN_HARD_PERMISSIONS.length, 12);
  assert.equal(BEICHEN_ASSIGNABLE_HARD_PERMISSIONS.length, 11);
  assert.equal(
    (BEICHEN_ASSIGNABLE_HARD_PERMISSIONS as readonly string[]).includes(
      "memory.privileged_maintain",
    ),
    false,
  );
  assert.equal(
    (BEICHEN_HARD_PERMISSIONS as readonly string[]).includes(
      "communication.proactive_send",
    ),
    false,
  );
  for (const action of [
    "group_create",
    "group_update",
    "group_delete",
    "person_group_assign",
  ] as const) {
    assert.equal(
      BEICHEN_GOVERNANCE_COMMANDS[action],
      "governance_settings_save",
    );
  }
  assert.equal(
    Object.values(BEICHEN_GOVERNANCE_COMMANDS).includes(
      "governance_group_update",
    ),
    false,
  );
});

test("governance decoder rejects generic invoke and malformed fixed proposals", () => {
  assert.equal(
    decodeBeichenGovernanceBridgeRequest({
      source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
      version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
      request_id: "governance-group-page",
      action: "group_list",
      payload: { limit: 100, offset: 50_000 },
    }).status,
    "accepted",
  );
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(addAdminRequest).status,
    "accepted",
  );

  assert.deepEqual(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      request_id: "governance-request-2",
      action: "invoke",
      payload: { command: "arbitrary" },
    }),
    {
      status: "rejected",
      requestId: "governance-request-2",
      errorCode: "beichen.governance.bridge.unsupported_action",
    },
  );

  assert.deepEqual(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      request_id: "governance-request-3",
      payload: {
        ...addAdminRequest.payload,
        target_person_id: null,
      },
    }),
    {
      status: "rejected",
      requestId: "governance-request-3",
      errorCode: "beichen.governance.bridge.invalid_request",
    },
  );

  assert.equal(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      request_id: "governance-request-6",
      payload: {
        kind: "work_mode_update",
        reason: "调整第二号工作状态",
        target_person_id: null,
        personality: null,
        work_mode_id: 2,
        work_mode_prompt: "处理工程任务时保持严谨并优先验证。",
      },
    }).status,
    "accepted",
  );

  assert.equal(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      request_id: "governance-request-4",
      payload: {
        kind: "persona_update",
        reason: "明确修改完整人格提示词",
        target_person_id: null,
        personality: "你的名字叫小明。",
        work_mode_id: null,
        work_mode_prompt: null,
      },
    }).status,
    "accepted",
  );

  assert.deepEqual(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      request_id: "governance-request-5",
      payload: {
        kind: "canvas_replace",
        reason: "不再支持的旧流程",
        target_person_id: null,
        personality: null,
        work_mode_id: null,
        work_mode_prompt: null,
      },
    }),
    {
      status: "rejected",
      requestId: "governance-request-5",
      errorCode: "beichen.governance.bridge.invalid_request",
    },
  );
});

test("governance dispatch maps each action to one fixed Tauri command", async () => {
  const calls: Array<Readonly<{ command: string; args: unknown }>> = [];
  const response = await dispatchBeichenGovernanceBridgeRequest(
    addAdminRequest,
    async <T>(command: string, args?: Readonly<Record<string, unknown>>) => {
      calls.push({ command, args });
      return { proposal_id: "proposal-1" } as T;
    },
  );
  assert.deepEqual(calls, [
    {
      command: "governance_proposal_create",
      args: { request: addAdminRequest.payload },
    },
  ]);
  assert.deepEqual(response, {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: addAdminRequest.request_id,
    ok: true,
    result: { proposal_id: "proposal-1" },
  });

  const listRequest: BeichenGovernanceBridgeRequest = {
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "governance-list-1",
    action: "core_list",
    payload: { limit: 20, offset: 0 },
  };
  const listCalls: Array<Readonly<{ command: string; args: unknown }>> = [];
  await dispatchBeichenGovernanceBridgeRequest(
    listRequest,
    async <T>(command: string, args?: Readonly<Record<string, unknown>>) => {
      listCalls.push({ command, args });
      return [] as T;
    },
  );
  assert.deepEqual(listCalls[0], {
    command: "governance_settings_page",
    args: {
      request: {
        dataset: "external_core_admins",
        limit: 20,
        offset: 0,
      },
    },
  });
});

test("social-governance table writes require a password and use the protected save route", async () => {
  const request: BeichenGovernanceBridgeRequest = {
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "governance-group-update-1",
    action: "group_update",
    payload: {
      group_id: "PGR_0123456789ABCDEFGHJKMNPQRS",
      display_name: "研究组",
      soft_prompt_description: "只处理已核实的研究资料。",
      hard_permissions: ["workspace.write"],
      expected_group_revision: 7,
      expected_governance_revision: 11,
      password: "single-use-password",
    },
  };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(request).status,
    "accepted",
  );
  assert.deepEqual(
    decodeBeichenGovernanceBridgeRequest({
      ...request,
      request_id: "governance-group-update-missing-password",
      payload: (() => {
        const { password: _password, ...withoutPassword } = request.payload;
        return withoutPassword;
      })(),
    }),
    {
      status: "rejected",
      requestId: "governance-group-update-missing-password",
      errorCode: "beichen.governance.bridge.invalid_request",
    },
  );

  const calls: Array<Readonly<{ command: string; args: unknown }>> = [];
  const response = await dispatchBeichenGovernanceBridgeRequest(
    request,
    async <T>(command: string, args?: Readonly<Record<string, unknown>>) => {
      calls.push({ command, args });
      throw "beichen.governance.settings_save_reauth_failed";
    },
  );
  assert.deepEqual(calls, [
    {
      command: "governance_settings_save",
      args: {
        request: {
          password: "single-use-password",
          mutation: {
            operation: "group_update",
            group_id: "PGR_0123456789ABCDEFGHJKMNPQRS",
            display_name: "研究组",
            soft_prompt_description: "只处理已核实的研究资料。",
            hard_permissions: ["workspace.write"],
            expected_group_revision: 7,
            expected_governance_revision: 11,
          },
        },
      },
    },
  ]);
  assert.deepEqual(response, {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: request.request_id,
    ok: false,
    error_code: "beichen.governance.settings_save_reauth_failed",
  });
  assert.equal(
    JSON.stringify(response).includes(request.payload.password),
    false,
  );
});

test("work-mode proposals accept optional titles without changing other proposal kinds", () => {
  const payload = {
    kind: "work_mode_update",
    reason: "Save an additional work state",
    target_person_id: null,
    personality: null,
    work_mode_id: 7,
    work_mode_prompt: "Read evidence before acting.",
    work_mode_title: "Research",
  };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest({ ...addAdminRequest, payload })
      .status,
    "accepted",
  );
  for (const title of ["", 4, "x".repeat(129)]) {
    assert.equal(
      decodeBeichenGovernanceBridgeRequest({
        ...addAdminRequest,
        payload: { ...payload, work_mode_title: title },
      }).status,
      "rejected",
    );
  }
  assert.equal(
    decodeBeichenGovernanceBridgeRequest({
      ...addAdminRequest,
      payload: {
        ...addAdminRequest.payload,
        work_mode_title: "Unrelated change",
      },
    }).status,
    "rejected",
  );
});

test("credential failures never reflect password or thrown objects", async () => {
  const request: BeichenGovernanceBridgeRequest = {
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "credential-vote-1",
    action: "credential_vote",
    payload: {
      voter_person_id: "PID_PERSON_01",
      password: "never-return-this-password",
      proposal_id: "proposal-1",
      proposal_hash: "c".repeat(64),
      decision: "yes",
    },
  };
  const response = await dispatchBeichenGovernanceBridgeRequest(
    request,
    async () => {
      throw { password: request.payload.password, sql: "SELECT secret" };
    },
  );
  assert.deepEqual(response, {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: request.request_id,
    ok: false,
    error_code: "beichen.governance.bridge.command_failed",
  });
  assert.equal(
    JSON.stringify(response).includes(request.payload.password),
    false,
  );
});

test("credential override adopt is a fixed exact password action", () => {
  const decoded = decodeBeichenGovernanceBridgeRequest({
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "credential-override-1",
    action: "credential_override_adopt",
    payload: {
      voter_person_id: "PID_PERSON_01",
      password: "local-password",
      proposal_id: "proposal-1",
    },
  });
  assert.equal(decoded.status, "accepted");
  assert.equal(
    BEICHEN_GOVERNANCE_COMMANDS.credential_override_adopt,
    "governance_credential_override_adopt",
  );
});

test("installation root overrides are fixed password actions", async () => {
  const switchRequest: BeichenGovernanceBridgeRequest = {
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "root-switch-1",
    action: "root_set_beichen_core",
    payload: {
      voter_person_id: "PID_PERSON_01",
      password: "root-password",
      enabled: true,
      reason: "人工开启北辰核心权限",
    },
  };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(switchRequest).status,
    "accepted",
  );
  const calls: Array<Readonly<{ command: string; args: unknown }>> = [];
  await dispatchBeichenGovernanceBridgeRequest(
    switchRequest,
    async <T>(command: string, args?: Readonly<Record<string, unknown>>) => {
      calls.push({ command, args });
      return { governance_revision: 8 } as T;
    },
  );
  assert.deepEqual(calls[0], {
    command: "governance_root_set_beichen_core_enabled",
    args: { request: switchRequest.payload },
  });

  const addRequest: BeichenGovernanceBridgeRequest = {
    source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: "root-force-add-1",
    action: "root_force_add_core_admin",
    payload: {
      voter_person_id: "PID_PERSON_01",
      password: "root-password",
      target_person_id: "PID_PERSON_02",
      target_password: "target-password",
      reason: "原生核心管理员强制指定",
    },
  };
  assert.equal(
    decodeBeichenGovernanceBridgeRequest(addRequest).status,
    "accepted",
  );
  assert.deepEqual(
    decodeBeichenGovernanceBridgeRequest({
      ...addRequest,
      payload: { ...addRequest.payload, reason: "" },
    }),
    {
      status: "rejected",
      requestId: addRequest.request_id,
      errorCode: "beichen.governance.bridge.invalid_request",
    },
  );
});

test("governance bridge accepts only the exact loopback iframe origin and source", () => {
  const source = {};
  const origin = beichenGovernanceBridgeOrigin(
    "http://127.0.0.1:8765/governance#access_token=opaque",
  );
  assert.equal(origin, "http://127.0.0.1:8765");
  assert.equal(
    isTrustedBeichenGovernanceBridgeEvent({ source, origin }, source, origin),
    true,
  );
  assert.equal(
    isTrustedBeichenGovernanceBridgeEvent(
      { source: {}, origin },
      source,
      origin,
    ),
    false,
  );
  assert.throws(() =>
    beichenGovernanceBridgeOrigin("https://example.com/governance"),
  );
});
