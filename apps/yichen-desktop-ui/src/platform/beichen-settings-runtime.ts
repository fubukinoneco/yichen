import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const BEICHEN_SETTINGS_COMMANDS = Object.freeze({
  promptRead: Object.freeze({
    tauriCommand: "xingshi_formal_prompt_read",
    protocolCommand: "xingshi.formal.prompt.read",
  }),
  notebookRead: Object.freeze({
    tauriCommand: "xingshi_formal_notebook_read",
    protocolCommand: "xingshi.formal.notebook.read",
  }),
  notebookSave: Object.freeze({
    tauriCommand: "xingshi_formal_notebook_save",
    protocolCommand: "xingshi.formal.notebook.save",
  }),
  workModeRead: Object.freeze({
    tauriCommand: "beichen_settings_work_mode_read",
    protocolCommand: "beichen.settings.work_mode.read",
  }),
  workModeSwitch: Object.freeze({
    tauriCommand: "beichen_settings_work_mode_switch",
    protocolCommand: "beichen.settings.work_mode.switch",
  }),
});

export type BeichenPromptSection =
  | "personality"
  | "tool_navigation"
  | "notebook";

export type BeichenPromptSource = "configuration" | "latest";

export type BeichenSettingsPromptReadRequest = Readonly<{
  section: BeichenPromptSection;
  source: BeichenPromptSource;
  work_mode_id?: number;
}>;

export type BeichenSettingsPromptProjection = Readonly<{
  section: BeichenPromptSection;
  source: BeichenPromptSource;
  state: "available" | "unavailable";
  content: string;
  snapshot_id: string | null;
  created_at: string;
  work_mode_id: number;
  token_estimate: number;
  token_estimate_kind: string;
  includes_tool_schemas: boolean;
  reason_code?: string;
}>;

export const BEICHEN_ACTIVE_NOTE_FIELD_KEYS = [
  "current_inner_state",
  "ideas_and_wishes",
  "temporary_memo",
  "self_reflection_reference",
  "interests_and_arrangements",
  "emotion_calibration",
] as const;

export type BeichenActiveNoteFieldKey =
  (typeof BEICHEN_ACTIVE_NOTE_FIELD_KEYS)[number];

export type BeichenActiveNoteField = Readonly<{
  field_key: BeichenActiveNoteFieldKey;
  display_name: string;
  guidance: string;
  content: string;
  reason: string | null;
  expression_scope: ReadonlyArray<string>;
  revision: number;
  modified_at: string | null;
  modified_by: string;
}>;

export type BeichenSettingsNotebookReadResult = Readonly<{
  rows: ReadonlyArray<BeichenActiveNoteField>;
  total: number;
  prompt: BeichenSettingsPromptProjection;
  applied?: boolean;
  row?: BeichenActiveNoteField;
}>;

export type BeichenSettingsNotebookSaveRequest = Readonly<{
  field_key: BeichenActiveNoteFieldKey;
  content: string;
  reason?: string | null;
  expected_revision: number;
  password: string;
}>;

export type BeichenSettingsNotebookSaveResult = Readonly<{
  result: BeichenSettingsNotebookReadResult & Readonly<{ applied: true }>;
  candidate_sha256: string;
  reauth_receipt_id: string;
}>;

export type BeichenSettingsWorkModeProjection = Readonly<{
  target_work_mode_id: number;
  scope_key: string;
  persona: Readonly<{
    personality: string;
    work_modes: ReadonlyArray<
      Readonly<{
        mode_id: number;
        title: string;
        prompt: string;
      }>
    >;
    active_work_modes: Readonly<Record<string, number>>;
  }>;
}>;

export type BeichenSettingsWorkModeSwitchRequest = Readonly<{
  target_work_mode_id: number;
  password: string;
}>;

export type BeichenSettingsCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export interface BeichenSettingsRuntimePort {
  promptRead(
    request: BeichenSettingsPromptReadRequest,
  ): Promise<BeichenSettingsPromptProjection>;
  notebookRead(): Promise<BeichenSettingsNotebookReadResult>;
  notebookSave(
    request: BeichenSettingsNotebookSaveRequest,
  ): Promise<BeichenSettingsNotebookSaveResult>;
  workModeRead(): Promise<BeichenSettingsWorkModeProjection>;
  workModeSwitch(
    request: BeichenSettingsWorkModeSwitchRequest,
  ): Promise<BeichenSettingsWorkModeProjection & Readonly<{ applied: true }>>;
}

export function createBeichenSettingsRuntime(
  invokeCommand: BeichenSettingsCommandInvoker,
): BeichenSettingsRuntimePort {
  return {
    promptRead(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.promptRead;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    notebookRead() {
      const command = BEICHEN_SETTINGS_COMMANDS.notebookRead;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    notebookSave(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.notebookSave;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
    workModeRead() {
      const command = BEICHEN_SETTINGS_COMMANDS.workModeRead;
      return invokeCommand(command.tauriCommand, command.protocolCommand, {});
    },
    workModeSwitch(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.workModeSwitch;
      return invokeCommand(
        command.tauriCommand,
        command.protocolCommand,
        request,
      );
    },
  };
}

export const beichenSettingsRuntime =
  createBeichenSettingsRuntime(invokeDesktopCommand);

// The embedded Beichen settings pages use a deliberately separate, tiny
// postMessage bridge. It cannot invoke arbitrary Desktop commands or select a
// different person/workspace; those scopes are derived by the Tauri commands.
export const BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE = "yichen.beichen.settings";
export const BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE =
  "yichen.desktop.beichen_settings";
export const BEICHEN_SETTINGS_BRIDGE_VERSION = 1;
export const BEICHEN_SETTINGS_BRIDGE_MAX_MESSAGE_BYTES = 96 * 1024;
export const BEICHEN_SETTINGS_BRIDGE_PROMPT_MAX_MESSAGE_BYTES = 384 * 1024;
export const BEICHEN_SETTINGS_BRIDGE_ACTIONS = [
  "prompt_read",
  "notebook_read",
  "notebook_save",
  "work_mode_read",
  "work_mode_switch",
] as const;

export type BeichenSettingsBridgeAction =
  (typeof BEICHEN_SETTINGS_BRIDGE_ACTIONS)[number];

type BridgeRequestBase<
  TAction extends BeichenSettingsBridgeAction,
  TPayload,
> = Readonly<{
  source: typeof BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE;
  version: typeof BEICHEN_SETTINGS_BRIDGE_VERSION;
  request_id: string;
  action: TAction;
  payload: TPayload;
}>;

export type BeichenSettingsBridgeRequest =
  | BridgeRequestBase<"prompt_read", BeichenSettingsPromptReadRequest>
  | BridgeRequestBase<"notebook_read", Readonly<Record<string, never>>>
  | BridgeRequestBase<"notebook_save", BeichenSettingsNotebookSaveRequest>
  | BridgeRequestBase<"work_mode_read", Readonly<Record<string, never>>>
  | BridgeRequestBase<"work_mode_switch", BeichenSettingsWorkModeSwitchRequest>;

export type BeichenSettingsBridgeResponse =
  | Readonly<{
      source: typeof BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE;
      version: typeof BEICHEN_SETTINGS_BRIDGE_VERSION;
      request_id: string;
      ok: true;
      result: unknown;
    }>
  | Readonly<{
      source: typeof BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE;
      version: typeof BEICHEN_SETTINGS_BRIDGE_VERSION;
      request_id: string;
      ok: false;
      error_code: string;
    }>;

export type BeichenSettingsBridgeReady = Readonly<{
  source: typeof BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE;
  version: typeof BEICHEN_SETTINGS_BRIDGE_VERSION;
  ready: true;
}>;

export type BeichenSettingsBridgeDecodeResult =
  | Readonly<{ status: "ignored" }>
  | Readonly<{
      status: "rejected";
      requestId: string;
      errorCode:
        | "beichen.settings.bridge.invalid_request"
        | "beichen.settings.bridge.unsupported_action";
    }>
  | Readonly<{ status: "accepted"; request: BeichenSettingsBridgeRequest }>;

const BRIDGE_REQUEST_KEYS = [
  "action",
  "payload",
  "request_id",
  "source",
  "version",
] as const;
const PROMPT_READ_KEYS = ["section", "source", "work_mode_id"] as const;
const PROMPT_READ_DEFAULT_KEYS = ["section", "source"] as const;
const NOTEBOOK_SAVE_KEYS = [
  "content",
  "expected_revision",
  "field_key",
  "password",
  "reason",
] as const;
const NOTEBOOK_SAVE_NO_REASON_KEYS = [
  "content",
  "expected_revision",
  "field_key",
  "password",
] as const;
const WORK_MODE_SWITCH_KEYS = ["password", "target_work_mode_id"] as const;
const REQUEST_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const ACTIVE_NOTE_FIELDS = new Set<string>(BEICHEN_ACTIVE_NOTE_FIELD_KEYS);
const PROMPT_SECTIONS = new Set<BeichenPromptSection>([
  "personality",
  "tool_navigation",
  "notebook",
]);
const PROMPT_SOURCES = new Set<BeichenPromptSource>([
  "configuration",
  "latest",
]);

export function beichenSettingsBridgeOrigin(frontendUrl: string): string {
  let url: URL;
  try {
    url = new URL(frontendUrl);
  } catch {
    throw new Error("beichen.settings.bridge.invalid_frontend_url");
  }
  const loopback =
    url.hostname === "127.0.0.1" ||
    url.hostname === "localhost" ||
    url.hostname === "[::1]";
  if (
    url.protocol !== "http:" ||
    !loopback ||
    url.port === "" ||
    url.username !== "" ||
    url.password !== ""
  ) {
    throw new Error("beichen.settings.bridge.invalid_frontend_url");
  }
  return url.origin;
}

export function isTrustedBeichenSettingsBridgeEvent(
  event: Readonly<{ source: unknown; origin: string }>,
  expectedSource: unknown,
  expectedOrigin: string,
): boolean {
  return (
    expectedSource !== null &&
    expectedSource !== undefined &&
    event.source === expectedSource &&
    event.origin === expectedOrigin
  );
}

export function decodeBeichenSettingsBridgeRequest(
  value: unknown,
): BeichenSettingsBridgeDecodeResult {
  if (
    !isPlainRecord(value) ||
    !hasExactKeys(value, BRIDGE_REQUEST_KEYS) ||
    encodedMessageBytes(value) > bridgeRequestLimit(value)
  ) {
    return { status: "ignored" };
  }
  if (
    value.source !== BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE ||
    value.version !== BEICHEN_SETTINGS_BRIDGE_VERSION ||
    !validRequestId(value.request_id)
  ) {
    return { status: "ignored" };
  }
  const requestId = value.request_id;
  if (
    typeof value.action !== "string" ||
    !BEICHEN_SETTINGS_BRIDGE_ACTIONS.includes(
      value.action as BeichenSettingsBridgeAction,
    )
  ) {
    return {
      status: "rejected",
      requestId,
      errorCode: "beichen.settings.bridge.unsupported_action",
    };
  }
  const action = value.action as BeichenSettingsBridgeAction;
  if (!validBridgePayload(action, value.payload)) {
    return {
      status: "rejected",
      requestId,
      errorCode: "beichen.settings.bridge.invalid_request",
    };
  }
  return {
    status: "accepted",
    request: {
      source: BEICHEN_SETTINGS_BRIDGE_REQUEST_SOURCE,
      version: BEICHEN_SETTINGS_BRIDGE_VERSION,
      request_id: requestId,
      action,
      payload: value.payload,
    } as BeichenSettingsBridgeRequest,
  };
}

export function beichenSettingsBridgeFailure(
  requestId: string,
  errorCode: string,
): BeichenSettingsBridgeResponse {
  return {
    source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    request_id: requestId,
    ok: false,
    error_code: safeBridgeErrorCode(errorCode),
  };
}

export function beichenSettingsBridgeReady(): BeichenSettingsBridgeReady {
  return {
    source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    ready: true,
  };
}

export async function dispatchBeichenSettingsBridgeRequest(
  request: BeichenSettingsBridgeRequest,
  runtime: BeichenSettingsRuntimePort = beichenSettingsRuntime,
): Promise<BeichenSettingsBridgeResponse> {
  try {
    let result: unknown;
    switch (request.action) {
      case "prompt_read":
        result = await runtime.promptRead(request.payload);
        break;
      case "notebook_read":
        result = await runtime.notebookRead();
        break;
      case "notebook_save":
        result = await runtime.notebookSave(request.payload);
        break;
      case "work_mode_read":
        result = await runtime.workModeRead();
        break;
      case "work_mode_switch":
        result = await runtime.workModeSwitch(request.payload);
        break;
    }
    const response: BeichenSettingsBridgeResponse = {
      source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
      version: BEICHEN_SETTINGS_BRIDGE_VERSION,
      request_id: request.request_id,
      ok: true,
      result,
    };
    return encodedMessageBytes(response) <= bridgeResponseLimit(request.action)
      ? response
      : beichenSettingsBridgeFailure(
          request.request_id,
          "beichen.settings.bridge.response_too_large",
        );
  } catch (error: unknown) {
    return beichenSettingsBridgeFailure(
      request.request_id,
      error instanceof DesktopRuntimeError
        ? error.code
        : "beichen.settings.bridge.command_failed",
    );
  }
}

function validBridgePayload(
  action: BeichenSettingsBridgeAction,
  payload: unknown,
): payload is BeichenSettingsBridgeRequest["payload"] {
  if (!isPlainRecord(payload)) return false;
  switch (action) {
    case "prompt_read":
      return (
        (hasExactKeys(payload, PROMPT_READ_KEYS) ||
          hasExactKeys(payload, PROMPT_READ_DEFAULT_KEYS)) &&
        typeof payload.section === "string" &&
        PROMPT_SECTIONS.has(payload.section as BeichenPromptSection) &&
        typeof payload.source === "string" &&
        PROMPT_SOURCES.has(payload.source as BeichenPromptSource) &&
        (payload.work_mode_id === undefined ||
          (typeof payload.work_mode_id === "number" &&
            Number.isSafeInteger(payload.work_mode_id) &&
            payload.work_mode_id >= 1))
      );
    case "notebook_read":
      return hasExactKeys(payload, []);
    case "notebook_save": {
      const hasKnownKeys =
        hasExactKeys(payload, NOTEBOOK_SAVE_KEYS) ||
        hasExactKeys(payload, NOTEBOOK_SAVE_NO_REASON_KEYS);
      return (
        hasKnownKeys &&
        typeof payload.field_key === "string" &&
        ACTIVE_NOTE_FIELDS.has(payload.field_key) &&
        typeof payload.content === "string" &&
        Array.from(payload.content).length <= 16_384 &&
        (payload.reason === undefined ||
          payload.reason === null ||
          (typeof payload.reason === "string" &&
            Array.from(payload.reason).length <= 4_096)) &&
        typeof payload.expected_revision === "number" &&
        Number.isSafeInteger(payload.expected_revision) &&
        payload.expected_revision >= 0 &&
        typeof payload.password === "string" &&
        payload.password.length > 0 &&
        Array.from(payload.password).length <= 1_024
      );
    }
    case "work_mode_read":
      return hasExactKeys(payload, []);
    case "work_mode_switch":
      return (
        hasExactKeys(payload, WORK_MODE_SWITCH_KEYS) &&
        typeof payload.target_work_mode_id === "number" &&
        Number.isSafeInteger(payload.target_work_mode_id) &&
        payload.target_work_mode_id >= 1 &&
        typeof payload.password === "string" &&
        payload.password.length > 0 &&
        Array.from(payload.password).length <= 1_024
      );
  }
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return false;
  }
  try {
    const prototype = Object.getPrototypeOf(value);
    return prototype === Object.prototype || prototype === null;
  } catch {
    return false;
  }
}

function hasExactKeys(
  value: Record<string, unknown>,
  expected: ReadonlyArray<string>,
): boolean {
  const keys = Object.keys(value).sort();
  const expectedKeys = [...expected].sort();
  return (
    keys.length === expectedKeys.length &&
    keys.every((key, index) => key === expectedKeys[index])
  );
}

function validRequestId(value: unknown): value is string {
  return typeof value === "string" && REQUEST_ID_PATTERN.test(value);
}

function encodedMessageBytes(value: unknown): number {
  try {
    const encoded = JSON.stringify(value);
    return encoded === undefined
      ? Number.POSITIVE_INFINITY
      : new TextEncoder().encode(encoded).length;
  } catch {
    return Number.POSITIVE_INFINITY;
  }
}

function bridgeRequestLimit(value: unknown): number {
  return isPlainRecord(value) && value.action === "notebook_save"
    ? BEICHEN_SETTINGS_BRIDGE_PROMPT_MAX_MESSAGE_BYTES
    : BEICHEN_SETTINGS_BRIDGE_MAX_MESSAGE_BYTES;
}

function bridgeResponseLimit(action: BeichenSettingsBridgeAction): number {
  return action === "prompt_read" || action === "notebook_read"
    ? BEICHEN_SETTINGS_BRIDGE_PROMPT_MAX_MESSAGE_BYTES
    : BEICHEN_SETTINGS_BRIDGE_MAX_MESSAGE_BYTES;
}

// Keep the content-free literals approved by native notebook_read_failure_code.
const NOTEBOOK_READ_SAFE_ERROR_CODES = new Set([
  "beichen.operation_busy",
  "beichen.not_ready",
  "beichen.not_running",
  "beichen.identity_owner_mismatch",
  "beichen.request_owner_mismatch",
  "beichen.request_cancelled",
  "beichen.state_unavailable",
  "beichen.request_failed",
  "beichen.request_timed_out",
  "beichen.runtime_not_started",
  "beichen.settings_request_invalid",
  "sidecar.handler_failed",
  "sidecar.operation_unsupported",
]);

function safeBridgeErrorCode(value: string): string {
  if (NOTEBOOK_READ_SAFE_ERROR_CODES.has(value)) return value;
  return /^(?:beichen\.settings(?=\.)|xingshi\.formal|notebook\.active_note_revision_conflict|identity\.authentication_required|resource\.manager_session_interrupted|governance_credential)[a-z0-9._-]{0,140}$/u.test(
    value,
  )
    ? value
    : "beichen.settings.bridge.command_failed";
}
