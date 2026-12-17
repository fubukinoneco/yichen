import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { createContext, runInContext } from "node:vm";

import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";
import {
  BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE,
  BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
  BEICHEN_SETTINGS_BRIDGE_VERSION,
  BEICHEN_SETTINGS_COMMANDS,
  type BeichenSettingsBridgeRequest,
  type BeichenSettingsBridgeResponse,
  type BeichenSettingsRuntimePort,
  beichenSettingsBridgeFailure,
  createBeichenSettingsRuntime,
  decodeBeichenSettingsBridgeRequest,
  dispatchBeichenSettingsBridgeRequest,
} from "../src/platform/beichen-settings-runtime.js";

const projection = {
  target_work_mode_id: 2,
  scope_key: "native:desktop-conversation",
  persona: {
    personality: "",
    work_modes: [{ mode_id: 1, title: "日常模式", prompt: "" }],
    active_work_modes: { "native:desktop-conversation": 2 },
  },
} as const;

function request(
  action: BeichenSettingsBridgeRequest["action"],
  payload: unknown,
  requestId = "work-mode-request-1",
): unknown {
  return {
    source: BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE,
    version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    request_id: requestId,
    action,
    payload,
  };
}

test("Sequence monitoring bridge accepts bounded private choices without caller identity", () => {
  const snapshot = { action: "snapshot", harness: "workbench", view: "mcp", offset: 0, expected: null };
  const edit = { action: "set_caller_access", operation_id: "a".repeat(32), expected_revision: 1,
    target: { kind: "mcp", id: "user.tools.test" }, flags: { beichen: true, workbench: false } };
  for (const payload of [snapshot, { ...snapshot, offset: 8, expected: "b".repeat(64) }, edit,
    { ...edit, changed_field: "beichen" }, { ...edit, changed_field: "workbench" }]) {
    assert.equal(decodeBeichenSettingsBridgeRequest(request("sequence_monitoring", payload)).status, "accepted");
  }
  for (const payload of [{ ...snapshot, actor_id: "owner" }, { ...snapshot, harness: "native_admin" },
    { ...snapshot, offset: 8 }, { ...snapshot, offset: -1 }, { ...snapshot, view: "*" },
    { ...edit, target: { ...edit.target, kind: "renderer" } }, { ...edit, flags: { ...edit.flags, workbench: 0 } },
    { ...edit, changed_field: "both" }, { ...edit, changed_field: "workbench", actor_id: "not-native" }]) {
    assert.equal(decodeBeichenSettingsBridgeRequest(request("sequence_monitoring", payload)).status, "rejected");
  }
});

test("Sequence monitoring bridge preserves only safe classified failures without retrying", async () => {
  const decoded = decodeBeichenSettingsBridgeRequest(request("sequence_monitoring", {
    action: "snapshot", harness: "workbench", view: "mcp", offset: 0, expected: null,
  }));
  if (decoded.status !== "accepted") assert.fail("valid Sequence monitoring request rejected");
  for (const [code, expected] of [
    ["beichen.operation_busy", "beichen.operation_busy"],
    ["beichen.sequence.monitoring_conflict", "beichen.sequence.monitoring_conflict"],
    ["beichen.sequence.monitoring_denied", "beichen.sequence.monitoring_denied"],
    ["beichen.sequence.monitoring_outcome_unknown", "beichen.sequence.monitoring_outcome_unknown"],
    ["beichen.sequence.monitoring_unavailable", "beichen.sequence.monitoring_unavailable"],
    ["beichen.sequence.monitoring_conflict.private", "beichen.settings.bridge.command_failed"],
    ["beichen.sequence.monitoring_denied I:\\private\\settings.json", "beichen.settings.bridge.command_failed"],
  ] as const) {
    let calls = 0;
    const runtime = createBeichenSettingsRuntime(async () => {
      calls += 1;
      throw new DesktopRuntimeError(code, "synthetic-sequence-trace");
    });
    const response = await dispatchBeichenSettingsBridgeRequest(decoded.request, runtime);
    if (response.ok) assert.fail("expected Sequence monitoring failure");
    assert.equal(response.error_code, expected);
    assert.equal(calls, 1);
  }
  const unrelated = beichenSettingsBridgeFailure("fixture", "beichen.sequence.monitoring_denied", "notebook_read");
  if (unrelated.ok) assert.fail("expected a bridge failure");
  assert.equal(unrelated.error_code, "beichen.settings.bridge.command_failed");
});

test("Sequence edit management bridge forwards only an exact candidate reference", async () => {
  const reference = { proposal_id: "a".repeat(32), candidate_sha256: "b".repeat(64) };
  const grants: unknown[] = [];
  const runtime = createBeichenSettingsRuntime(async <TRequest, TResponse>(native: string, operation: string, payload: TRequest) => {
    grants.push({ native, operation, payload });
    return { state: "granted" } as TResponse;
  });
  for (const action of ["preview", "grant", "revoke"] as const) {
    const decoded = decodeBeichenSettingsBridgeRequest(request("sequence_edit", { action, ...reference }));
    assert.equal(decoded.status, "accepted");
    if (decoded.status !== "accepted") throw new Error("valid Sequence edit request rejected");
    assert.equal((await dispatchBeichenSettingsBridgeRequest(decoded.request, runtime)).ok, true);
  }
  assert.deepEqual(grants, ["preview", "grant", "revoke"].map(action => ({
    native: "beichen_settings_sequence_edit", operation: "beichen.settings.sequence.edit",
    payload: { action, ...reference },
  })));
  for (const payload of [
    { action: "grant", ...reference, issuer: "beichen" },
    { action: "grant", ...reference, core_admin: true },
    { action: "grant", proposal_id: reference.proposal_id },
    { action: "apply", ...reference },
    { action: "revoke", ...reference, candidate_sha256: "*" },
    { action: "list", viewer: "different-user" },
  ]) {
    assert.equal(decodeBeichenSettingsBridgeRequest(request("sequence_edit", payload)).status, "rejected");
  }
});

test("work-mode settings use dedicated native commands", () => {
  assert.deepEqual(BEICHEN_SETTINGS_COMMANDS.workModeRead, {
    tauriCommand: "beichen_settings_work_mode_read",
    protocolCommand: "beichen.settings.work_mode.read",
  });
  assert.deepEqual(BEICHEN_SETTINGS_COMMANDS.workModeSwitch, {
    tauriCommand: "beichen_settings_work_mode_switch",
    protocolCommand: "beichen.settings.work_mode.switch",
  });
});

test("work-mode bridge admits only exact identity-free payloads", () => {
  assert.equal(
    decodeBeichenSettingsBridgeRequest(request("work_mode_read", {})).status,
    "accepted",
  );
  assert.equal(
    decodeBeichenSettingsBridgeRequest(
      request("work_mode_switch", {
        target_work_mode_id: 2,
        password: "secret",
      }),
    ).status,
    "accepted",
  );
  for (const payload of [
    { target_work_mode_id: 2, password: "secret", person_id: "PID_OTHER" },
    { target_work_mode_id: 2, password: "secret", scope_key: "other" },
    { target_work_mode_id: 0, password: "secret" },
    { target_work_mode_id: 2, password: "" },
  ]) {
    assert.deepEqual(
      decodeBeichenSettingsBridgeRequest(
        request("work_mode_switch", payload, "work-mode-invalid"),
      ),
      {
        status: "rejected",
        requestId: "work-mode-invalid",
        errorCode: "beichen.settings.bridge.invalid_request",
      },
    );
  }
});

test("work-mode bridge dispatches the fixed read and switch methods", async () => {
  const calls: unknown[] = [];
  const runtime: BeichenSettingsRuntimePort = {
    promptRead: async () => {
      throw new Error("unused");
    },
    notebookRead: async () => {
      throw new Error("unused");
    },
    notebookSave: async () => {
      throw new Error("unused");
    },
    workModeRead: async () => {
      calls.push(["read"]);
      return projection;
    },
    workModeSwitch: async (payload) => {
      calls.push(["switch", payload]);
      return { ...projection, applied: true };
    },
    sovitsImport: async () => {
      throw new Error("unused");
    },
  };
  const read = decodeBeichenSettingsBridgeRequest(
    request("work_mode_read", {}),
  );
  const switched = decodeBeichenSettingsBridgeRequest(
    request("work_mode_switch", {
      target_work_mode_id: 2,
      password: "secret",
    }),
  );
  assert.equal(read.status, "accepted");
  assert.equal(switched.status, "accepted");
  if (read.status !== "accepted" || switched.status !== "accepted") return;
  assert.equal(
    (await dispatchBeichenSettingsBridgeRequest(read.request, runtime)).ok,
    true,
  );
  assert.equal(
    (await dispatchBeichenSettingsBridgeRequest(switched.request, runtime)).ok,
    true,
  );
  assert.deepEqual(calls, [
    ["read"],
    ["switch", { target_work_mode_id: 2, password: "secret" }],
  ]);
});

const notebookReadFailures = {
  "beichen.operation_busy": "北辰正在处理其他操作，暂时无法完成当前请求。",
  "beichen.not_ready": "北辰尚未就绪，暂时无法完成当前请求。",
  "beichen.not_running": "北辰未运行，暂时无法完成当前请求。",
  "beichen.identity_owner_mismatch":
    "当前身份与北辰状态不一致，暂不能继续此操作。请确认当前身份。",
  "beichen.request_owner_mismatch":
    "请求身份不一致，暂不能继续此操作。请确认当前身份。",
  "beichen.request_cancelled": "本次请求已取消。",
  "beichen.state_unavailable": "暂不能获取北辰状态，当前操作暂不可用。",
  "beichen.request_failed": "北辰请求处理失败。",
  "beichen.request_timed_out": "请求超时，暂时无法确认操作结果。",
  "beichen.ordinary_request_slots_exhausted": "此前有请求仍未返回，北辰暂不接收新的普通请求。请先核对已有结果，不要重复提交；若持续未恢复，可在北辰设置中手动重载。",
  "beichen.runtime_not_started": "北辰尚未启动，暂时无法完成当前请求。",
  "beichen.settings_request_invalid": "设置请求无效，暂时无法完成此操作。",
  "sidecar.handler_failed": "北辰后台处理请求失败。",
  "sidecar.operation_unsupported": "当前北辰后台不支持此操作。",
} as const;

test("settings bridge preserves only the exact approved notebook failure literals", () => {
  for (const code of Object.keys(notebookReadFailures)) {
    assert.deepEqual(beichenSettingsBridgeFailure("note-error", code), {
      source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
      version: BEICHEN_SETTINGS_BRIDGE_VERSION,
      request_id: "note-error",
      ok: false,
      error_code: code,
    });
  }
  const privateCodes = [
    "",
    "beichen.unknown_failure",
    "beichen.settings_private_exception",
    "sidecar.private_exception",
    "I:\\private\\settings.json",
    ...Object.keys(notebookReadFailures).flatMap((code) => [
      `${code}.private`,
      `${code}_private`,
      `${code}-private`,
      `${code} private detail`,
      `${code}\nprivate detail`,
      code.toUpperCase(),
    ]),
  ];
  for (const code of privateCodes) {
    assert.deepEqual(beichenSettingsBridgeFailure("note-error", code), {
      source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
      version: BEICHEN_SETTINGS_BRIDGE_VERSION,
      request_id: "note-error",
      ok: false,
      error_code: "beichen.settings.bridge.command_failed",
    });
  }
});

test("existing settings and notebook errors retain their bridge codes", () => {
  for (const code of [
    "beichen.settings.bridge.invalid_request",
    "beichen.settings.bridge.unsupported_action",
    "beichen.settings.bridge.response_too_large",
    "beichen.settings.bridge.command_failed",
    "beichen.settings.work_mode_read_failed",
    "beichen.settings.work_mode_response_invalid",
    "beichen.settings.work_mode_switch_invalid",
    "beichen.settings.work_mode_switch_reauth_failed",
    "beichen.settings.work_mode_switch_failed",
    "beichen.settings.work_mode_switch_unconfirmed",
    "xingshi.formal.notebook_read_failed",
    "xingshi.formal.storage_busy",
    "xingshi.formal.external_access_locked",
    "notebook.active_note_revision_conflict",
    "identity.authentication_required",
    "resource.manager_session_interrupted",
  ]) {
    const response = beichenSettingsBridgeFailure("existing-error", code);
    assert.equal(response.ok, false);
    if (response.ok) assert.fail("expected bridge failure");
    assert.equal(response.error_code, code);
  }
});

function settingsUiBridge() {
  type HostMessage = Readonly<{
    source: object;
    origin: string;
    data: unknown;
  }>;
  const messages: BeichenSettingsBridgeRequest[] = [];
  const listeners: Array<(event: HostMessage) => void> = [];
  const timers = new Map<number, () => void>();
  let sequence = 0;
  let guardCalls = 0;
  let networkCalls = 0;
  const parent = {
    postMessage(message: BeichenSettingsBridgeRequest, origin: string) {
      assert.equal(origin, "https://desktop.invalid");
      // Match the browser's cross-realm postMessage boundary.
      messages.push(structuredClone(message));
    },
  };
  const context = createContext({
    embedded: true,
    window: {
      parent,
      addEventListener(name: string, listener: (event: HostMessage) => void) {
        assert.equal(name, "message");
        listeners.push(listener);
      },
    },
    crypto: { randomUUID: () => `note-ui-${++sequence}` },
    setTimeout(callback: () => void) {
      const id = ++sequence;
      timers.set(id, callback);
      return id;
    },
    clearTimeout: (id: number) => timers.delete(id),
    xingshiExternalAccess: {
      guard(callback: () => Promise<unknown>) {
        guardCalls += 1;
        return callback();
      },
    },
    fetch() {
      networkCalls += 1;
      throw new Error("offline test must not fetch");
    },
  });
  runInContext(
    readFileSync(resolve("core/beichen_hub/native_ui/bridges.js"), "utf8"),
    context,
  );
  const respond = (data: unknown, origin = "https://desktop.invalid", source: object = parent) => {
    for (const listener of listeners) {
      listener({ source, origin, data });
    }
  };
  respond({
    source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    ready: true,
  });
  return {
    messages,
    timers,
    guardCalls: () => guardCalls,
    networkCalls: () => networkCalls,
    respond,
    request: runInContext("beichenSettingsHostRequest", context) as (
      action: BeichenSettingsBridgeRequest["action"],
      payload: unknown,
    ) => Promise<unknown>,
  };
}

test("SoVITS picker and start only admit fixed slots, opaque refs, and optional transcript", async () => {
  const selections = { gpt: "1".repeat(32), sovits: "2".repeat(32) };
  const pick = { action: "pick", slot: "gpt" };
  const start = { action: "start", channel_id: "gpt_sovits_minimal", selections };
  const withWav = { ...start, selections: { ...selections, reference: "3".repeat(32) },
    reference: { text: "Synthetic transcript", language: "en" } };
  const calls: unknown[] = [];
  const runtime = createBeichenSettingsRuntime(async <TRequest, TResponse>(...args: [string, string, TRequest]) => {
    calls.push(args);
    return null as TResponse;
  });
  for (const payload of [pick, start, withWav]) {
    const decoded = decodeBeichenSettingsBridgeRequest(request("sovits_import", payload));
    assert.equal(decoded.status, "accepted");
    if (decoded.status !== "accepted") assert.fail("expected SoVITS request");
    assert.equal((await dispatchBeichenSettingsBridgeRequest(decoded.request, runtime)).ok, true);
  }
  assert.deepEqual(calls, [pick, start, withWav].map(payload => [
    "beichen_settings_sovits_import", "beichen.settings.sovits_import", payload,
  ]));
  for (const payload of [
    { ...pick, path: "I:\\private.ckpt" }, { ...pick, scope: "another-person" },
    { ...start, selections: { ...selections, gpt: "I:\\private.ckpt" } },
    { ...start, selections: { ...selections, content_base64: "A===" } },
    { ...start, selections: withWav.selections },
    { ...withWav, reference: { ...withWav.reference, language: "auto" } },
  ]) {
    assert.equal(decodeBeichenSettingsBridgeRequest(request("sovits_import", payload)).status, "rejected");
  }
});

test("native SoVITS picker waits for a correlated host reply without a dialog timeout", async () => {
  const ui = settingsUiBridge();
  let settled = false;
  const pending = ui.request("sovits_import", { action: "pick", slot: "gpt" }).then(value => { settled = true; return value; });
  await new Promise<void>(resolve => setImmediate(resolve));
  const sent = ui.messages[0];
  assert.ok(sent);
  assert.equal(ui.timers.size, 0);
  const response = { source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE, version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    request_id: sent.request_id, ok: true, result: null };
  ui.respond(response, "https://foreign.invalid");
  ui.respond(response, "https://desktop.invalid", {});
  ui.respond({ ...response, request_id: "other" });
  await new Promise<void>(resolve => setImmediate(resolve));
  assert.equal(settled, false);
  ui.respond(response);
  assert.equal(await pending, null);
  assert.equal(ui.guardCalls(), 0);
  assert.equal(ui.networkCalls(), 0);
});

async function routeSettingsFailure(
  failure: unknown,
  action: "notebook_read" | "notebook_save" | "work_mode_switch" = "notebook_read",
  payload: unknown = {},
) {
  const calls: unknown[] = [];
  const runtime = createBeichenSettingsRuntime(async (...args) => {
    calls.push(args);
    throw failure;
  });
  const ui = settingsUiBridge();
  const pending = ui.request(action, payload).then(
    () => assert.fail("expected settings rejection"),
    (error: unknown) => error as Error & { code: string },
  );
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(ui.messages.length, 1);
  const decoded = decodeBeichenSettingsBridgeRequest(ui.messages[0]);
  assert.equal(decoded.status, "accepted");
  if (decoded.status !== "accepted") assert.fail("expected settings request");
  const response: BeichenSettingsBridgeResponse =
    await dispatchBeichenSettingsBridgeRequest(decoded.request, runtime);
  ui.respond(response);
  const error = await pending;
  ui.respond(response);
  await new Promise<void>((resolve) => setImmediate(resolve));
  const command = {
    notebook_read: BEICHEN_SETTINGS_COMMANDS.notebookRead,
    notebook_save: BEICHEN_SETTINGS_COMMANDS.notebookSave,
    work_mode_switch: BEICHEN_SETTINGS_COMMANDS.workModeSwitch,
  }[action];
  assert.deepEqual(calls, [
    [command.tauriCommand, command.protocolCommand, payload],
  ]);
  assert.equal(ui.messages.length, 1, "failure must not replay a request");
  assert.equal(ui.messages[0]?.action, action);
  assert.equal(ui.guardCalls(), action === "work_mode_switch" ? 0 : 1);
  assert.equal(
    ui.timers.size,
    0,
    "failure must clear its timer, not schedule retries",
  );
  assert.equal(ui.networkCalls(), 0);
  return { response, error };
}

test("approved native notebook failures reach the UI with localized messages and no replays", async () => {
  for (const [code, message] of Object.entries(notebookReadFailures)) {
    const { response, error } = await routeSettingsFailure(
      new DesktopRuntimeError(code, "synthetic-note-trace"),
    );
    assert.equal(response.ok, false);
    if (response.ok) assert.fail("expected bridge failure");
    assert.equal(response.error_code, code);
    assert.equal(error.code, code);
    assert.equal(error.message, message);
  }
});

test("native and private unknown notebook failures route to safe localized fallbacks", async () => {
  for (const [failure, code, message] of [
    [
      new DesktopRuntimeError(
        "xingshi.formal.notebook_read_failed",
        "synthetic-note-trace",
      ),
      "xingshi.formal.notebook_read_failed",
      "未能读取主动笔记，请稍后刷新。",
    ],
    ...[
      new DesktopRuntimeError(
        "sidecar.private_exception",
        "synthetic-note-trace",
      ),
      new DesktopRuntimeError(
        "beichen.operation_busy.private",
        "synthetic-note-trace",
      ),
      new DesktopRuntimeError(
        "beichen.settings_request_invalid.private",
        "synthetic-note-trace",
      ),
      new Error("beichen.operation_busy I:\\private\\settings.json"),
    ].map(
      (failure) =>
        [
          failure,
          "beichen.settings.bridge.command_failed",
          "暂时无法完成此操作。",
        ] as const,
    ),
  ] as const) {
    const { response, error } = await routeSettingsFailure(failure);
    assert.equal(response.ok, false);
    if (response.ok) assert.fail("expected bridge failure");
    assert.equal(response.error_code, code);
    assert.equal(error.code, code);
    assert.equal(error.message, message);
    assert.doesNotMatch(error.message, /private|Exception|beichen\.|sidecar\./);
  }
});

test("notebook save failures retain safe messages without retrying submission", async () => {
  for (const [code, message] of [
    ["beichen.operation_busy", notebookReadFailures["beichen.operation_busy"]],
    [
      "xingshi.formal.notebook_save_failed",
      "保存结果尚未确认，当前输入已保留。请先读取核对，不要重复提交。",
    ],
  ] as const) {
    const { error } = await routeSettingsFailure(
      new DesktopRuntimeError(code, "synthetic-save-trace"),
      "notebook_save",
      {
        field_key: "temporary_memo",
        content: "synthetic draft",
        reason: null,
        expected_revision: 0,
        password: "synthetic-only-password",
      },
    );
    assert.equal(error.code, code);
    assert.equal(error.message, message);
  }
});

test("work mode reports an unconfirmed switch or exhausted request slots without replay", async () => {
  for (const [code, message] of [
    ["beichen.settings.work_mode_switch_unconfirmed", "未收到可确认的切换结果，请先读取当前工作模式，不要重复切换。"],
    ["beichen.ordinary_request_slots_exhausted", notebookReadFailures["beichen.ordinary_request_slots_exhausted"]],
  ] as const) {
    const { response, error } = await routeSettingsFailure(
      new DesktopRuntimeError(code, "synthetic-work-mode-trace"),
      "work_mode_switch",
      { password: "fixture-only", target_work_mode_id: 2 },
    );
    if (response.ok) assert.fail("expected a bridge failure");
    assert.equal(response.error_code, code);
    assert.equal(error.code, code);
    assert.equal(error.message, message);
  }
});
