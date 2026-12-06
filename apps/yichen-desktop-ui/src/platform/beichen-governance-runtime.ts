import { invoke } from "@tauri-apps/api/core";

export const BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE =
  "yichen.beichen.governance";
export const BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE =
  "yichen.desktop.governance";
export const BEICHEN_GOVERNANCE_BRIDGE_VERSION = 1;
export const BEICHEN_GOVERNANCE_BRIDGE_MAX_MESSAGE_BYTES = 128 * 1024;
const BASIC_PERSONA_BRIDGE_MAX_MESSAGE_BYTES = 4 * 1024 * 1024;

export const BEICHEN_GOVERNANCE_BRIDGE_ACTIONS = [
  "group_list",
  "group_create",
  "group_update",
  "group_delete",
  "person_group_assign",
  "core_list",
  "proposal_create",
  "proposal_list",
  "proposal_get",
  "proposal_apply",
  "credential_vote",
  "credential_override_adopt",
  "root_set_beichen_core",
  "beichen_core_status",
  "tool_approval_settings",
  "root_set_tool_auto_approve",
  "root_force_add_core_admin",
] as const;

export type BeichenGovernanceBridgeAction =
  (typeof BEICHEN_GOVERNANCE_BRIDGE_ACTIONS)[number];

export const BEICHEN_HARD_PERMISSIONS = [
  "group.policy.manage",
  "group.membership.assign",
  "memory.privileged_maintain",
  "connector.manage",
  "restricted_data.access",
  "automation.manage",
  "workspace.write",
  "process.control",
  "external.publish",
  "thread.cross_control",
  "system.maintenance",
  "system.settings",
] as const;

export const BEICHEN_ASSIGNABLE_HARD_PERMISSIONS = [
  "group.policy.manage",
  "group.membership.assign",
  "connector.manage",
  "restricted_data.access",
  "automation.manage",
  "workspace.write",
  "process.control",
  "external.publish",
  "thread.cross_control",
  "system.maintenance",
  "system.settings",
] as const;

export type BeichenHardPermission =
  (typeof BEICHEN_ASSIGNABLE_HARD_PERMISSIONS)[number];

export const BEICHEN_GOVERNANCE_COMMANDS = Object.freeze({
  group_list: "governance_settings_page",
  // Settings-originated table writes must pass the native, candidate-bound
  // password route.  The legacy direct commands remain outside this bridge for
  // their existing non-settings callers.
  group_create: "governance_settings_save",
  group_update: "governance_settings_save",
  group_delete: "governance_settings_save",
  person_group_assign: "governance_settings_save",
  core_list: "governance_settings_page",
  proposal_create: "governance_proposal_create",
  proposal_list: "governance_settings_page",
  proposal_get: "governance_proposal_get",
  proposal_apply: "governance_proposal_apply_governance_change",
  credential_vote: "governance_credential_cast_vote",
  credential_override_adopt: "governance_credential_override_adopt",
  root_set_beichen_core: "governance_root_set_beichen_core_enabled",
  beichen_core_status: "governance_beichen_core_status",
  tool_approval_settings: "governance_tool_approval_settings",
  root_set_tool_auto_approve: "governance_root_set_tool_auto_approve",
  root_force_add_core_admin: "governance_root_force_add_core_admin",
} satisfies Readonly<Record<BeichenGovernanceBridgeAction, string>>);

type BridgeRequestBase<
  TAction extends BeichenGovernanceBridgeAction,
  TPayload,
> = Readonly<{
  source: typeof BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE;
  version: typeof BEICHEN_GOVERNANCE_BRIDGE_VERSION;
  request_id: string;
  action: TAction;
  payload: TPayload;
}>;

type SettingsPagePayload = Readonly<{ limit: number; offset: number }>;

export type BeichenGovernanceBridgeRequest =
  | BridgeRequestBase<"group_list", SettingsPagePayload>
  | BridgeRequestBase<
      "group_create",
      Readonly<{
        display_name: string;
        soft_prompt_description: string;
        hard_permissions: ReadonlyArray<BeichenHardPermission>;
        expected_governance_revision: number;
        password: string;
      }>
    >
  | BridgeRequestBase<
      "group_update",
      Readonly<{
        group_id: string;
        display_name: string;
        soft_prompt_description: string;
        hard_permissions: ReadonlyArray<BeichenHardPermission>;
        expected_group_revision: number;
        expected_governance_revision: number;
        password: string;
      }>
    >
  | BridgeRequestBase<
      "group_delete",
      Readonly<{
        group_id: string;
        expected_group_revision: number;
        expected_governance_revision: number;
        password: string;
      }>
    >
  | BridgeRequestBase<
      "person_group_assign",
      Readonly<{
        target_person_id: string;
        target_group_id: string;
        expected_relationship_revision: number;
        expected_governance_revision: number;
        password: string;
      }>
    >
  | BridgeRequestBase<"core_list", SettingsPagePayload>
  | BridgeRequestBase<
      "proposal_create",
      Readonly<
        | {
            kind:
              | "add_external_core_admin"
              | "remove_external_core_admin"
              | "persona_update"
              | "work_mode_update";
            reason: string;
            target_person_id: string | null;
            personality: string | null;
            work_mode_id: number | null;
            work_mode_prompt: string | null;
            work_mode_title?: string | null;
          }
        | {
            kind: "persona_update";
            reason: string;
            basic_persona: Readonly<{
              appearance: Readonly<{
                ai_name: string;
                avatar_data_url: string | null;
              }>;
              personality: string;
              work_modes: ReadonlyArray<
                Readonly<{ mode_id: number; title: string; prompt: string }>
              >;
              work_mode_selection: Readonly<{
                scope_key: string;
                mode_id: number;
              }>;
              expected_base_revision: string;
            }>;
          }
      >
    >
  | BridgeRequestBase<"proposal_list", SettingsPagePayload>
  | BridgeRequestBase<"proposal_get", Readonly<{ proposal_id: string }>>
  | BridgeRequestBase<"proposal_apply", Readonly<{ proposal_id: string }>>
  | BridgeRequestBase<
      "credential_vote",
      Readonly<{
        voter_person_id: string;
        password: string;
        proposal_id: string;
        proposal_hash: string;
        decision: "yes" | "no";
      }>
    >
  | BridgeRequestBase<
      "credential_override_adopt",
      Readonly<{
        voter_person_id: string;
        password: string;
        proposal_id: string;
      }>
    >
  | BridgeRequestBase<
      "root_set_beichen_core" | "root_set_tool_auto_approve",
      Readonly<{
        voter_person_id: string;
        password: string;
        enabled: boolean;
        reason: string;
      }>
    >
  | BridgeRequestBase<"tool_approval_settings", Readonly<Record<string, never>>>
  | BridgeRequestBase<"beichen_core_status", Readonly<Record<string, never>>>
  | BridgeRequestBase<
      "root_force_add_core_admin",
      Readonly<{
        voter_person_id: string;
        password: string;
        target_person_id: string;
        target_password: string;
        reason: string;
      }>
    >;

export type BeichenGovernanceBridgeResponse =
  | Readonly<{
      source: typeof BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE;
      version: typeof BEICHEN_GOVERNANCE_BRIDGE_VERSION;
      request_id: string;
      ok: true;
      result: unknown;
    }>
  | Readonly<{
      source: typeof BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE;
      version: typeof BEICHEN_GOVERNANCE_BRIDGE_VERSION;
      request_id: string;
      ok: false;
      error_code: string;
    }>;

export type BeichenGovernanceBridgeReady = Readonly<{
  source: typeof BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE;
  version: typeof BEICHEN_GOVERNANCE_BRIDGE_VERSION;
  ready: true;
}>;

export type BeichenGovernanceBridgeDecodeResult =
  | Readonly<{ status: "ignored" }>
  | Readonly<{
      status: "rejected";
      requestId: string;
      errorCode:
        | "beichen.governance.bridge.invalid_request"
        | "beichen.governance.bridge.unsupported_action";
    }>
  | Readonly<{
      status: "accepted";
      request: BeichenGovernanceBridgeRequest;
    }>;

export type BeichenGovernanceCommandInvoker = <T>(
  command: string,
  args?: Readonly<Record<string, unknown>>,
) => Promise<T>;

const REQUEST_KEYS = [
  "action",
  "payload",
  "request_id",
  "source",
  "version",
] as const;
const REQUEST_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const PID_PATTERN = /^PID_[A-Za-z0-9][A-Za-z0-9_-]{0,123}$/;
const GROUP_ID_PATTERN = /^PGR_[0-9A-HJKMNP-TV-Z]{26}$/;
const SHA256_PATTERN = /^[0-9a-f]{64}$/;
const HARD_PERMISSIONS = new Set<string>(BEICHEN_ASSIGNABLE_HARD_PERMISSIONS);
const PROPOSAL_KINDS = new Set([
  "add_external_core_admin",
  "remove_external_core_admin",
  "persona_update",
  "work_mode_update",
]);

const PAYLOAD_KEYS: Readonly<
  Record<BeichenGovernanceBridgeAction, ReadonlyArray<string>>
> = Object.freeze({
  group_list: ["limit", "offset"],
  group_create: [
    "display_name",
    "expected_governance_revision",
    "hard_permissions",
    "password",
    "soft_prompt_description",
  ],
  group_update: [
    "display_name",
    "expected_governance_revision",
    "expected_group_revision",
    "group_id",
    "hard_permissions",
    "password",
    "soft_prompt_description",
  ],
  group_delete: [
    "expected_governance_revision",
    "expected_group_revision",
    "group_id",
    "password",
  ],
  person_group_assign: [
    "expected_governance_revision",
    "expected_relationship_revision",
    "password",
    "target_group_id",
    "target_person_id",
  ],
  core_list: ["limit", "offset"],
  proposal_create: [
    "kind",
    "personality",
    "reason",
    "target_person_id",
    "work_mode_id",
    "work_mode_prompt",
  ],
  proposal_list: ["limit", "offset"],
  proposal_get: ["proposal_id"],
  proposal_apply: ["proposal_id"],
  credential_vote: [
    "decision",
    "password",
    "proposal_hash",
    "proposal_id",
    "voter_person_id",
  ],
  credential_override_adopt: ["password", "proposal_id", "voter_person_id"],
  root_set_beichen_core: ["enabled", "password", "reason", "voter_person_id"],
  root_set_tool_auto_approve: [
    "enabled",
    "password",
    "reason",
    "voter_person_id",
  ],
  tool_approval_settings: [],
  beichen_core_status: [],
  root_force_add_core_admin: [
    "password",
    "reason",
    "target_password",
    "target_person_id",
    "voter_person_id",
  ],
});

export function beichenGovernanceBridgeOrigin(frontendUrl: string): string {
  let url: URL;
  try {
    url = new URL(frontendUrl);
  } catch {
    throw new Error("beichen.governance.bridge.invalid_frontend_url");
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
    throw new Error("beichen.governance.bridge.invalid_frontend_url");
  }
  return url.origin;
}

export function isTrustedBeichenGovernanceBridgeEvent(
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

export function decodeBeichenGovernanceBridgeRequest(
  value: unknown,
): BeichenGovernanceBridgeDecodeResult {
  if (
    !isPlainRecord(value) ||
    !hasExactKeys(value, REQUEST_KEYS) ||
    encodedMessageBytes(value) >
      (value.action === "proposal_create" &&
      isPlainRecord(value.payload) &&
      Object.hasOwn(value.payload, "basic_persona")
        ? BASIC_PERSONA_BRIDGE_MAX_MESSAGE_BYTES
        : BEICHEN_GOVERNANCE_BRIDGE_MAX_MESSAGE_BYTES)
  ) {
    return { status: "ignored" };
  }
  if (
    value.source !== BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE ||
    value.version !== BEICHEN_GOVERNANCE_BRIDGE_VERSION ||
    typeof value.request_id !== "string" ||
    !REQUEST_ID_PATTERN.test(value.request_id)
  ) {
    return { status: "ignored" };
  }
  const requestId = value.request_id;
  if (
    typeof value.action !== "string" ||
    !BEICHEN_GOVERNANCE_BRIDGE_ACTIONS.includes(
      value.action as BeichenGovernanceBridgeAction,
    )
  ) {
    return {
      status: "rejected",
      requestId,
      errorCode: "beichen.governance.bridge.unsupported_action",
    };
  }
  const action = value.action as BeichenGovernanceBridgeAction;
  if (!validPayload(action, value.payload)) {
    return {
      status: "rejected",
      requestId,
      errorCode: "beichen.governance.bridge.invalid_request",
    };
  }
  return {
    status: "accepted",
    request: {
      source: BEICHEN_GOVERNANCE_BRIDGE_REQUEST_SOURCE,
      version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
      request_id: requestId,
      action,
      payload: value.payload,
    } as BeichenGovernanceBridgeRequest,
  };
}

export function beichenGovernanceBridgeFailure(
  requestId: string,
  errorCode: string,
): BeichenGovernanceBridgeResponse {
  return {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    request_id: requestId,
    ok: false,
    error_code: safeErrorCode(errorCode),
  };
}

export function beichenGovernanceBridgeReady(): BeichenGovernanceBridgeReady {
  return {
    source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
    version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
    ready: true,
  };
}

export async function dispatchBeichenGovernanceBridgeRequest(
  request: BeichenGovernanceBridgeRequest,
  commandInvoker: BeichenGovernanceCommandInvoker = invoke,
): Promise<BeichenGovernanceBridgeResponse> {
  try {
    const command = BEICHEN_GOVERNANCE_COMMANDS[request.action];
    const result = await commandInvoker<unknown>(
      command,
      governanceCommandArguments(request),
    );
    const response: BeichenGovernanceBridgeResponse = {
      source: BEICHEN_GOVERNANCE_BRIDGE_RESPONSE_SOURCE,
      version: BEICHEN_GOVERNANCE_BRIDGE_VERSION,
      request_id: request.request_id,
      ok: true,
      result,
    };
    return encodedMessageBytes(response) <=
      (request.action === "proposal_get"
        ? BASIC_PERSONA_BRIDGE_MAX_MESSAGE_BYTES
        : BEICHEN_GOVERNANCE_BRIDGE_MAX_MESSAGE_BYTES)
      ? response
      : beichenGovernanceBridgeFailure(
          request.request_id,
          "beichen.governance.bridge.response_too_large",
        );
  } catch (error: unknown) {
    return beichenGovernanceBridgeFailure(
      request.request_id,
      typeof error === "string"
        ? error
        : "beichen.governance.bridge.command_failed",
    );
  }
}

function governanceCommandArguments(
  request: BeichenGovernanceBridgeRequest,
): Readonly<Record<string, unknown>> | undefined {
  switch (request.action) {
    case "beichen_core_status":
    case "tool_approval_settings":
      return undefined;
    case "group_list":
      return {
        request: {
          dataset: "permission_groups",
          limit: request.payload.limit,
          offset: request.payload.offset,
        },
      };
    case "core_list":
      return {
        request: {
          dataset: "external_core_admins",
          limit: request.payload.limit,
          offset: request.payload.offset,
        },
      };
    case "group_create":
      return {
        request: {
          password: request.payload.password,
          mutation: {
            operation: "group_create",
            display_name: request.payload.display_name,
            soft_prompt_description: request.payload.soft_prompt_description,
            hard_permissions: request.payload.hard_permissions,
            expected_governance_revision:
              request.payload.expected_governance_revision,
          },
        },
      };
    case "group_update":
      return {
        request: {
          password: request.payload.password,
          mutation: {
            operation: "group_update",
            group_id: request.payload.group_id,
            display_name: request.payload.display_name,
            soft_prompt_description: request.payload.soft_prompt_description,
            hard_permissions: request.payload.hard_permissions,
            expected_group_revision: request.payload.expected_group_revision,
            expected_governance_revision:
              request.payload.expected_governance_revision,
          },
        },
      };
    case "group_delete":
      return {
        request: {
          password: request.payload.password,
          mutation: {
            operation: "group_delete",
            group_id: request.payload.group_id,
            expected_group_revision: request.payload.expected_group_revision,
            expected_governance_revision:
              request.payload.expected_governance_revision,
          },
        },
      };
    case "person_group_assign":
      return {
        request: {
          password: request.payload.password,
          mutation: {
            operation: "person_group_assign",
            target_person_id: request.payload.target_person_id,
            target_group_id: request.payload.target_group_id,
            expected_relationship_revision:
              request.payload.expected_relationship_revision,
            expected_governance_revision:
              request.payload.expected_governance_revision,
          },
        },
      };
    case "proposal_list":
      return {
        request: {
          dataset: "governance_proposals",
          limit: request.payload.limit,
          offset: request.payload.offset,
        },
      };
    default:
      return { request: request.payload };
  }
}

function validPayload(
  action: BeichenGovernanceBridgeAction,
  payload: unknown,
): payload is BeichenGovernanceBridgeRequest["payload"] {
  if (!isPlainRecord(payload)) {
    return false;
  }
  const keys =
    action === "proposal_create" && Object.hasOwn(payload, "basic_persona")
      ? ["kind", "reason", "basic_persona"]
      : action === "proposal_create" &&
          Object.hasOwn(payload, "work_mode_title")
        ? [...PAYLOAD_KEYS[action], "work_mode_title"]
        : PAYLOAD_KEYS[action];
  if (!hasExactKeys(payload, keys)) {
    return false;
  }
  switch (action) {
    case "beichen_core_status":
    case "tool_approval_settings":
      return true;
    case "group_list":
    case "core_list":
      return validSettingsPage(payload);
    case "group_create":
      return (
        validDisplayName(payload.display_name) &&
        validDescription(payload.soft_prompt_description) &&
        validPermissionList(payload.hard_permissions) &&
        validRevision(payload.expected_governance_revision) &&
        validPassword(payload.password)
      );
    case "group_update":
      return (
        validGroupId(payload.group_id) &&
        validDisplayName(payload.display_name) &&
        validDescription(payload.soft_prompt_description) &&
        validPermissionList(payload.hard_permissions) &&
        validRevision(payload.expected_group_revision) &&
        validRevision(payload.expected_governance_revision) &&
        validPassword(payload.password)
      );
    case "group_delete":
      return (
        validGroupId(payload.group_id) &&
        validRevision(payload.expected_group_revision) &&
        validRevision(payload.expected_governance_revision) &&
        validPassword(payload.password)
      );
    case "person_group_assign":
      return (
        validPersonId(payload.target_person_id) &&
        validGroupId(payload.target_group_id) &&
        validRevision(payload.expected_relationship_revision) &&
        validRevision(payload.expected_governance_revision) &&
        validPassword(payload.password)
      );
    case "proposal_create":
      return validProposalCreate(payload);
    case "proposal_list":
      return validSettingsPage(payload);
    case "proposal_get":
    case "proposal_apply":
      return validIdentifier(payload.proposal_id, 160);
    case "credential_override_adopt":
      return (
        validPersonId(payload.voter_person_id) &&
        validIdentifier(payload.proposal_id, 160) &&
        validPassword(payload.password)
      );
    case "credential_vote":
      return (
        validPersonId(payload.voter_person_id) &&
        validPassword(payload.password) &&
        validIdentifier(payload.proposal_id, 160) &&
        typeof payload.proposal_hash === "string" &&
        SHA256_PATTERN.test(payload.proposal_hash) &&
        (payload.decision === "yes" || payload.decision === "no")
      );
    case "root_set_beichen_core":
    case "root_set_tool_auto_approve":
      return (
        validPersonId(payload.voter_person_id) &&
        validPassword(payload.password) &&
        typeof payload.enabled === "boolean" &&
        validText(payload.reason, 1, 2_000)
      );
    case "root_force_add_core_admin":
      return (
        validPersonId(payload.voter_person_id) &&
        validPassword(payload.password) &&
        validPersonId(payload.target_person_id) &&
        validPassword(payload.target_password) &&
        validText(payload.reason, 1, 2_000)
      );
  }
}

function validProposalCreate(
  payload: Readonly<Record<string, unknown>>,
): boolean {
  if (Object.hasOwn(payload, "basic_persona")) {
    return (
      payload.kind === "persona_update" &&
      validText(payload.reason, 1, 2_000) &&
      validBasicPersona(payload.basic_persona)
    );
  }
  if (
    typeof payload.kind !== "string" ||
    !PROPOSAL_KINDS.has(payload.kind) ||
    !validText(payload.reason, 1, 2_000) ||
    !validNullablePersonId(payload.target_person_id) ||
    !(
      payload.personality === null ||
      validText(payload.personality, 1, 128 * 1024)
    ) ||
    !(
      payload.work_mode_id === null ||
      validInteger(payload.work_mode_id, 1, 65_535)
    ) ||
    !(
      payload.work_mode_title === undefined ||
      payload.work_mode_title === null ||
      validText(payload.work_mode_title, 1, 128)
    ) ||
    !(
      payload.work_mode_prompt === null ||
      validText(payload.work_mode_prompt, 1, 128 * 1024)
    )
  ) {
    return false;
  }
  if (
    payload.kind === "add_external_core_admin" ||
    payload.kind === "remove_external_core_admin"
  ) {
    return (
      payload.target_person_id !== null &&
      payload.personality === null &&
      payload.work_mode_id === null &&
      payload.work_mode_title == null &&
      payload.work_mode_prompt === null
    );
  }
  if (payload.kind === "persona_update") {
    return (
      payload.target_person_id === null &&
      payload.personality !== null &&
      payload.work_mode_id === null &&
      payload.work_mode_title == null &&
      payload.work_mode_prompt === null
    );
  }
  return (
    payload.target_person_id === null &&
    payload.personality === null &&
    payload.work_mode_id !== null &&
    payload.work_mode_prompt !== null
  );
}

function validBasicPersona(value: unknown): boolean {
  if (
    !isPlainRecord(value) ||
    !hasExactKeys(value, [
      "appearance",
      "personality",
      "work_modes",
      "work_mode_selection",
      "expected_base_revision",
    ])
  )
    return false;
  const appearance = value.appearance,
    selection = value.work_mode_selection;
  if (
    !isPlainRecord(appearance) ||
    !hasExactKeys(appearance, ["ai_name", "avatar_data_url"]) ||
    !validText(appearance.ai_name, 1, 32) ||
    !(
      appearance.avatar_data_url === null ||
      validText(appearance.avatar_data_url, 1, 2_000_000)
    ) ||
    typeof value.personality !== "string" ||
    value.personality.length > 32768 ||
    typeof value.expected_base_revision !== "string" ||
    !SHA256_PATTERN.test(value.expected_base_revision) ||
    !isPlainRecord(selection) ||
    !hasExactKeys(selection, ["scope_key", "mode_id"]) ||
    !validText(selection.scope_key, 1, 1024) ||
    !validInteger(selection.mode_id, 1, 65535) ||
    !Array.isArray(value.work_modes) ||
    value.work_modes.length === 0
  )
    return false;
  const ids = new Set<number>();
  for (const mode of value.work_modes) {
    if (
      !isPlainRecord(mode) ||
      !hasExactKeys(mode, ["mode_id", "title", "prompt"]) ||
      !validInteger(mode.mode_id, 1, 65535) ||
      !validText(mode.title, 1, 128) ||
      typeof mode.prompt !== "string" ||
      mode.prompt.length > 32768 ||
      ids.has(mode.mode_id as number)
    )
      return false;
    ids.add(mode.mode_id as number);
  }
  return (
    ids.has(1) &&
    ids.has(selection.mode_id as number) &&
    new TextEncoder().encode(JSON.stringify(value)).byteLength <=
      3 * 1024 * 1024
  );
}

function validPermissionList(value: unknown): boolean {
  return (
    Array.isArray(value) &&
    value.length <= BEICHEN_ASSIGNABLE_HARD_PERMISSIONS.length &&
    new Set(value).size === value.length &&
    value.every(
      (item) => typeof item === "string" && HARD_PERMISSIONS.has(item),
    )
  );
}

function validDisplayName(value: unknown): boolean {
  return validText(value, 1, 80);
}

function validDescription(value: unknown): boolean {
  return validText(value, 0, 2_000);
}

function validPassword(value: unknown): boolean {
  return validText(value, 1, 4_096);
}

function validPersonId(value: unknown): boolean {
  return typeof value === "string" && PID_PATTERN.test(value);
}

function validNullablePersonId(value: unknown): boolean {
  return value === null || validPersonId(value);
}

function validGroupId(value: unknown): boolean {
  return typeof value === "string" && GROUP_ID_PATTERN.test(value);
}

function validIdentifier(value: unknown, maxBytes: number): boolean {
  return (
    typeof value === "string" &&
    value.trim() === value &&
    value.length > 0 &&
    new TextEncoder().encode(value).length <= maxBytes &&
    !hasControlCharacter(value)
  );
}

function hasControlCharacter(value: string): boolean {
  return Array.from(value).some((character) => {
    const code = character.charCodeAt(0);
    return code <= 31 || code === 127;
  });
}

function validText(
  value: unknown,
  minimumBytes: number,
  maximumBytes: number,
): boolean {
  if (typeof value !== "string") return false;
  const length = new TextEncoder().encode(value).length;
  return (
    length >= minimumBytes && length <= maximumBytes && !value.includes("\0")
  );
}

function validRevision(value: unknown): boolean {
  return validInteger(value, 0, Number.MAX_SAFE_INTEGER);
}

function validSettingsPage(value: Record<string, unknown>): boolean {
  return (
    validInteger(value.limit, 1, 100) &&
    validInteger(value.offset, 0, Number.MAX_SAFE_INTEGER)
  );
}

function validInteger(
  value: unknown,
  minimum: number,
  maximum: number,
): boolean {
  return (
    typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= minimum &&
    value <= maximum
  );
}

function hasExactKeys(
  value: Readonly<Record<string, unknown>>,
  expected: ReadonlyArray<string>,
): boolean {
  const actual = Object.keys(value).sort();
  const wanted = [...expected].sort();
  return (
    actual.length === wanted.length &&
    actual.every((key, index) => key === wanted[index])
  );
}

function isPlainRecord(
  value: unknown,
): value is Readonly<Record<string, unknown>> {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    (Object.getPrototypeOf(value) === Object.prototype ||
      Object.getPrototypeOf(value) === null)
  );
}

function encodedMessageBytes(value: unknown): number {
  try {
    return new TextEncoder().encode(JSON.stringify(value)).length;
  } catch {
    return Number.POSITIVE_INFINITY;
  }
}

function safeErrorCode(value: string): string {
  return /^[a-z0-9][a-z0-9._-]{0,127}$/.test(value)
    ? value
    : "beichen.governance.bridge.command_failed";
}
