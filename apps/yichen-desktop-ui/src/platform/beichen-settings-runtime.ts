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
  sovitsImport: Object.freeze({
    tauriCommand: "beichen_settings_sovits_import",
    protocolCommand: "beichen.settings.sovits_import",
  }),
  sequenceMonitoring: Object.freeze({
    tauriCommand: "beichen_settings_sequence_monitoring",
    protocolCommand: "beichen.settings.sequence.monitoring",
  }),
  sequenceSkillReveal: Object.freeze({
    tauriCommand: "beichen_settings_sequence_skill_reveal",
    protocolCommand: "beichen.settings.sequence.skill_reveal",
  }),
  sequenceEdit: Object.freeze({
    tauriCommand: "beichen_settings_sequence_edit",
    protocolCommand: "beichen.settings.sequence.edit",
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

export type BeichenSettingsSovitsImportRequest =
  | Readonly<{ action: "pick"; slot: "gpt" | "sovits" | "reference" }>
  | Readonly<{
      action: "start";
      channel_id: string;
      selections: Readonly<{ gpt: string; sovits: string; reference?: string }>;
      reference?: Readonly<{ text: string; language: "zh" | "en" }>;
    }>;

export const SEQUENCE_MONITOR_RULES = [
  "error_threshold", "request_threshold", "token_threshold", "relative_request_threshold",
  "relative_token_threshold", "duration_ms_threshold", "relative_duration_threshold", "minimum_samples",
] as const;
type SequenceMonitorRules = Readonly<Record<(typeof SEQUENCE_MONITOR_RULES)[number], number | null>>;
export type SequenceMonitoringRequest =
  | Readonly<{ action: "snapshot"; harness: "beichen" | "workbench";
      view: "overview" | "tools" | "mcp" | "skills"; offset: number; expected: string | null }>
  | Readonly<{ action: "apply_rules"; operation_id: string; expected_revision: number; rules: SequenceMonitorRules }>
  | Readonly<{ action: "set_caller_access"; operation_id: string; expected_revision: number;
      target: { kind: "tool_group" | "mcp" | "skill" | "ability"; id: string };
      changed_field?: "beichen" | "workbench";
      flags: { beichen: boolean; workbench: boolean } }>;

export type SequenceSkillRevealRequest = Readonly<{
  identity: Readonly<{ origin: "protocol" | "material"; ref_id: string; version: string }>;
  content_pin: string;
  ordinal: number;
  sha256: string;
}>;

export type SequenceEditSettingsRequest =
  | Readonly<{ action: "list" }>
  | Readonly<{ action: "preview" | "grant" | "revoke"; proposal_id: string; candidate_sha256: string }>;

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
  sovitsImport(request: BeichenSettingsSovitsImportRequest): Promise<unknown>;
  sequenceMonitoring?(request: SequenceMonitoringRequest): Promise<unknown>;
  sequenceSkillReveal?(request: SequenceSkillRevealRequest): Promise<unknown>;
  sequenceEdit?(request: SequenceEditSettingsRequest): Promise<unknown>;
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
    sovitsImport(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.sovitsImport;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
    },
    sequenceMonitoring(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.sequenceMonitoring;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
    },
    sequenceSkillReveal(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.sequenceSkillReveal;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
    },
    sequenceEdit(request) {
      const command = BEICHEN_SETTINGS_COMMANDS.sequenceEdit;
      return invokeCommand(command.tauriCommand, command.protocolCommand, request);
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
  "sovits_import",
  "sequence_monitoring",
  "sequence_skill_reveal",
  "sequence_edit",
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
  | BridgeRequestBase<"work_mode_switch", BeichenSettingsWorkModeSwitchRequest>
  | BridgeRequestBase<"sovits_import", BeichenSettingsSovitsImportRequest>
  | BridgeRequestBase<"sequence_monitoring", SequenceMonitoringRequest>
  | BridgeRequestBase<"sequence_skill_reveal", SequenceSkillRevealRequest>
  | BridgeRequestBase<"sequence_edit", SequenceEditSettingsRequest>;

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
  action?: BeichenSettingsBridgeAction,
): BeichenSettingsBridgeResponse {
  return {
    source: BEICHEN_SETTINGS_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_SETTINGS_BRIDGE_VERSION,
    request_id: requestId,
    ok: false,
    error_code: safeBridgeErrorCode(errorCode, action),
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
      case "sovits_import":
        result = await runtime.sovitsImport(request.payload);
        break;
      case "sequence_monitoring":
        if (!runtime.sequenceMonitoring) throw new Error("beichen.settings.bridge.command_failed");
        result = await runtime.sequenceMonitoring(request.payload);
        break;
      case "sequence_skill_reveal":
        if (!runtime.sequenceSkillReveal) throw new Error("beichen.settings.bridge.command_failed");
        result = await runtime.sequenceSkillReveal(request.payload);
        break;
      case "sequence_edit":
        if (!runtime.sequenceEdit) throw new Error("beichen.settings.bridge.command_failed");
        result = await runtime.sequenceEdit(request.payload);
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
      request.action,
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
    case "sovits_import":
      return validSovitsImportPayload(payload);
    case "sequence_monitoring":
      return validSequenceMonitoringPayload(payload);
    case "sequence_edit":
      return payload.action === "list"
        ? hasExactKeys(payload, ["action"])
        : (payload.action === "preview" || payload.action === "grant" || payload.action === "revoke") &&
          hasExactKeys(payload, ["action", "proposal_id", "candidate_sha256"]) &&
          typeof payload.proposal_id === "string" && /^[a-f0-9]{32}$/.test(payload.proposal_id) &&
          typeof payload.candidate_sha256 === "string" && /^[a-f0-9]{64}$/.test(payload.candidate_sha256);
    case "sequence_skill_reveal": {
      const { identity, content_pin, ordinal, sha256 } = payload;
      return hasExactKeys(payload, ["identity", "content_pin", "ordinal", "sha256"]) && isPlainRecord(identity) &&
        hasExactKeys(identity, ["origin", "ref_id", "version"]) &&
        (identity.origin === "protocol" || identity.origin === "material") &&
        typeof identity.ref_id === "string" && /^[a-zA-Z0-9._-]{1,256}$/.test(identity.ref_id) &&
        typeof identity.version === "string" && identity.version.length > 0 && identity.version.length <= 128 &&
        identity.version.trim() === identity.version && ![...identity.version].some(char => char.charCodeAt(0) < 32) &&
        typeof ordinal === "number" && Number.isSafeInteger(ordinal) && ordinal >= 0 && ordinal < 4096 &&
        typeof content_pin === "string" && /^[a-f0-9]{64}$/.test(content_pin) &&
        typeof sha256 === "string" && /^[a-f0-9]{64}$/.test(sha256);
    }
  }
}

function validSequenceMonitoringPayload(payload: Record<string, unknown>): boolean {
  if (payload.action === "snapshot") {
    const { harness, view, offset, expected } = payload;
    return hasExactKeys(payload, ["action", "harness", "view", "offset", "expected"]) &&
      (harness === "beichen" || harness === "workbench") &&
      (view === "overview" || view === "tools" || view === "mcp" || view === "skills") &&
      typeof offset === "number" && Number.isSafeInteger(offset) && offset >= 0 && offset <= 100_000 &&
      (view !== "overview" || offset === 0) &&
      (expected === null ? offset === 0 : typeof expected === "string" && /^[a-f0-9]{64}$/.test(expected));
  }
  if (typeof payload.operation_id !== "string" || !/^[a-f0-9]{32}$/.test(payload.operation_id) ||
      typeof payload.expected_revision !== "number" || !Number.isSafeInteger(payload.expected_revision) ||
      payload.expected_revision < 0) return false;
  if (payload.action === "apply_rules") {
    const { rules } = payload;
    return hasExactKeys(payload, ["action", "operation_id", "expected_revision", "rules"]) && isPlainRecord(rules) &&
      hasExactKeys(rules, SEQUENCE_MONITOR_RULES) && SEQUENCE_MONITOR_RULES.every(key => {
        const value = rules[key];
        const relative = key.startsWith("relative"), required = key === "minimum_samples" || key === "error_threshold";
        return value === null ? !required : typeof value === "number" && Number.isFinite(value) && value > 0 &&
          value <= (relative ? 100 : key === "minimum_samples" ? 30 : 1_000_000_000) && (relative || Number.isSafeInteger(value));
      });
  }
  if (payload.action !== "set_caller_access") return false;
  const { target, flags, changed_field } = payload;
  const keys = ["action", "operation_id", "expected_revision", "target", "flags"];
  return (hasExactKeys(payload, keys) || ((changed_field === "beichen" || changed_field === "workbench") &&
      hasExactKeys(payload, [...keys, "changed_field"]))) &&
    isPlainRecord(target) && hasExactKeys(target, ["kind", "id"]) &&
    typeof target.kind === "string" && ["tool_group", "mcp", "skill", "ability"].includes(target.kind) &&
    typeof target.id === "string" && /^[a-zA-Z0-9._:-]{1,128}$/.test(target.id) &&
    isPlainRecord(flags) && hasExactKeys(flags, ["beichen", "workbench"]) &&
    typeof flags.beichen === "boolean" && typeof flags.workbench === "boolean";
}

function validSovitsImportPayload(payload: Record<string, unknown>): boolean {
  if (payload.action === "pick") {
    return hasExactKeys(payload, ["action", "slot"]) &&
      (payload.slot === "gpt" || payload.slot === "sovits" || payload.slot === "reference");
  }
  if (payload.action !== "start" || typeof payload.channel_id !== "string" ||
      !payload.channel_id.length || Array.from(payload.channel_id).length > 128 ||
      /[\u0000-\u001f]/u.test(payload.channel_id) || !isPlainRecord(payload.selections)) return false;
  const hasReference = Object.hasOwn(payload.selections, "reference");
  if (!hasExactKeys(payload, hasReference ? ["action", "channel_id", "selections", "reference"] : ["action", "channel_id", "selections"]) ||
      !hasExactKeys(payload.selections, hasReference ? ["gpt", "sovits", "reference"] : ["gpt", "sovits"]) ||
      !Object.values(payload.selections).every(ref => typeof ref === "string" && /^[a-f0-9]{32}$/.test(ref))) return false;
  if (!hasReference) return true;
  const reference = payload.reference;
  return isPlainRecord(reference) && hasExactKeys(reference, ["text", "language"]) &&
    typeof reference.text === "string" && !!reference.text.trim() && Array.from(reference.text).length <= 2_000 &&
    (reference.language === "zh" || reference.language === "en");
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
  "beichen.ordinary_request_slots_exhausted",
  "beichen.runtime_not_started",
  "beichen.settings_request_invalid",
  "sidecar.handler_failed",
  "sidecar.operation_unsupported",
]);

const SOVITS_IMPORT_SAFE_ERROR_CODES = new Set([
  "model.local_desktop_required",
  "model.import_platform_unsupported",
  "model.import_request_invalid",
  "model.import_source_invalid",
  "model.import_source_unavailable",
  "model.import_selection_expired",
  "model.import_file_invalid",
  "model.import_path_invalid",
  "model.import_space_insufficient",
  "model.inference_runtime_missing",
  "model.inference_runtime_incompatible",
  "model.prepare_busy",
  "model.prepare_recovery_required",
  "model.prepare_failed",
  "model.reference_text_required",
]);

const SEQUENCE_MONITORING_SAFE_ERROR_CODES = new Set([
  "beichen.sequence.monitoring_conflict",
  "beichen.sequence.monitoring_denied",
  "beichen.sequence.monitoring_outcome_unknown",
  "beichen.sequence.monitoring_unavailable",
]);

function safeBridgeErrorCode(value: string, action?: BeichenSettingsBridgeAction): string {
  if (NOTEBOOK_READ_SAFE_ERROR_CODES.has(value) || SOVITS_IMPORT_SAFE_ERROR_CODES.has(value)) return value;
  if (action === "sequence_monitoring" && SEQUENCE_MONITORING_SAFE_ERROR_CODES.has(value)) return value;
  return /^(?:beichen\.settings(?=\.)|xingshi\.formal|notebook\.active_note_revision_conflict|identity\.authentication_required|resource\.manager_session_interrupted|governance_credential)[a-z0-9._-]{0,140}$/u.test(
    value,
  )
    ? value
    : "beichen.settings.bridge.command_failed";
}
