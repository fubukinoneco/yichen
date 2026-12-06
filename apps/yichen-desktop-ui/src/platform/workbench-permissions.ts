import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const permissionModes = ["full", "auto_review", "user_approval", "custom"] as const;
export type PermissionMode = typeof permissionModes[number];
export const customDecisions = ["deny", "allow", "user_approval", "auto_review"] as const;
export type CustomDecision = typeof customDecisions[number];
export const reviewRiskLevels = ["low", "medium", "high", "unknown"] as const;
export type ReviewRiskLevel = typeof reviewRiskLevels[number];
export const reviewRiskModes = ["allow", "auto_review", "user_approval"] as const;
export const unknownRiskModes = ["auto_review", "user_approval"] as const;
export type ReviewRiskMode = typeof reviewRiskModes[number];
export type ReviewRiskRules = Readonly<{
  low: ReviewRiskMode; medium: ReviewRiskMode; high: ReviewRiskMode; unknown: typeof unknownRiskModes[number];
}>;
export const defaultReviewRisk: ReviewRiskRules = {
  low: "allow", medium: "auto_review", high: "auto_review", unknown: "user_approval",
};
export function sameReviewRisk(left: ReviewRiskRules, right: ReviewRiskRules): boolean {
  return reviewRiskLevels.every((level) => left[level] === right[level]);
}
export type PermissionTarget = Readonly<{ project_id: string; conversation_id: string | null }>;
export type PermissionSubject = Readonly<{
  subject_id: string;
  display_name: string;
  kind: "local_owner" | "member" | "guest_ai" | "native_software" | "host_framework";
  status: "active" | "inactive" | "unavailable";
  core_admin: boolean | null;
}>;
export type PermissionCeiling = Readonly<{
  features: readonly string[];
  allowed_modes: readonly PermissionMode[];
  model_refs: readonly string[];
  tool_refs: readonly string[];
}>;
export type PermissionSubjectSettings = Readonly<{ subject_id: string; revision: number; ceiling: PermissionCeiling }>;
export type PermissionGrant = Readonly<{
  subject_id: string; target: PermissionTarget; revision: number; rights: readonly string[];
}>;
export type PermissionDefaults = Readonly<{ default_mode: PermissionMode; allowed_modes: readonly PermissionMode[] }>;
type PermissionDefaultSettings = Readonly<{
  revision: number; default_mode: PermissionMode; custom_rules: Readonly<Record<string, CustomDecision>>;
  review_risk_rules?: ReviewRiskRules;
}>;
export type PermissionSnapshot = PermissionDefaultSettings & Readonly<{
  features: readonly string[];
  tool_refs: readonly string[];
  models: readonly Readonly<{ ref: string; display_name: string; channel_id: string }>[];
  server_status: "ready" | "not_configured" | "unavailable";
  subjects: readonly PermissionSubject[];
  subject: PermissionSubjectSettings | null;
  grant: PermissionGrant | null;
}>;
export type PermissionRead = Readonly<{ subject_id?: string; target?: PermissionTarget }>;
export type PermissionUpdate =
  | (Omit<PermissionDefaultSettings, "revision"> & Readonly<{ kind: "defaults"; expected_revision: number }>)
  | (Omit<PermissionSubjectSettings, "revision"> & Readonly<{ kind: "subject"; expected_revision: number }>)
  | (Omit<PermissionGrant, "revision"> & Readonly<{ kind: "grant"; expected_revision: number }>);
export type PermissionResult =
  | (PermissionDefaultSettings & Readonly<{ kind: "defaults" }>)
  | (PermissionSubjectSettings & Readonly<{ kind: "subject" }>)
  | (PermissionGrant & Readonly<{ kind: "grant" }>);
export type ScopedDirectories = PermissionTarget & Readonly<{
  revision: number;
  grants: readonly Readonly<{ grant_ref: string; access: "read" | "write"; display_path: string | null; version?: number }>[];
}>;
export type WorkbenchPermissionRuntime = Readonly<{
  defaults: () => Promise<PermissionDefaults>;
  read: (request?: PermissionRead) => Promise<PermissionSnapshot>;
  write: (request: PermissionUpdate) => Promise<PermissionResult>;
  directories: (scope: PermissionTarget) => Promise<ScopedDirectories>;
  grantReadDirectory: (scope: PermissionTarget, expectedRevision: number, requestId: string) => Promise<ScopedDirectories | null>;
  revokeDirectory: (scope: PermissionTarget, ref: string, expectedRevision: number) => Promise<ScopedDirectories>;
}>;
type Invoke = <Request>(name: string, operation: string, request: Request) => Promise<unknown>;

const subjectKinds = ["local_owner", "member", "guest_ai", "native_software", "host_framework"] as const;
const subjectStates = ["active", "inactive", "unavailable"] as const;
const serverStates = ["ready", "not_configured", "unavailable"] as const;
const rights = ["read", "create_session", "manage", "send", "approve"] as const;
const access = ["read", "write"] as const;

function invalid(): never {
  throw new DesktopRuntimeError("conversation.framework.permission_result_unconfirmed", "");
}
function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) invalid();
  return value as Record<string, unknown>;
}
function text(value: unknown, limit = 256): string {
  if (typeof value !== "string" || value.trim() === "" || value.length > limit || /[\u0000-\u001f\u007f]/u.test(value)) invalid();
  return value;
}
function objectId(value: unknown): string {
  if (typeof value !== "string" || !/^[a-f0-9]{32}$/u.test(value)) invalid();
  return value;
}
function enumValue<T extends string>(value: unknown, values: readonly T[]): T {
  const match = values.find((item) => item === value);
  return match ?? invalid();
}
function revision(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) invalid();
  return value;
}
function rows<T>(value: unknown, limit: number, parse: (item: unknown) => T, key: (item: T) => string): T[] {
  if (!Array.isArray(value) || value.length > limit) invalid();
  const parsed = value.map(parse);
  if (new Set(parsed.map(key)).size !== parsed.length) invalid();
  return parsed;
}
function strings(value: unknown, limit = 1024): string[] {
  return rows(value, limit, (item) => text(item), (item) => item);
}
function modes(value: unknown): PermissionMode[] {
  return rows(value, 4, (item) => enumValue(item, permissionModes), (item) => item);
}
function readCeiling(value: unknown): PermissionCeiling {
  const item = record(value);
  const allowed_modes = modes(item.allowed_modes);
  if (!allowed_modes.includes("user_approval")) invalid();
  return { features: strings(item.features, 32), allowed_modes, model_refs: strings(item.model_refs), tool_refs: strings(item.tool_refs) };
}
function readDefault(value: Record<string, unknown>): PermissionDefaultSettings {
  const entries = Object.entries(record(value.custom_rules));
  if (entries.length > 1024) invalid();
  const risk = value.review_risk_rules === undefined ? defaultReviewRisk : record(value.review_risk_rules);
  return {
    revision: revision(value.revision), default_mode: enumValue(value.default_mode, permissionModes),
    custom_rules: Object.fromEntries(entries.map(([key, rule]) => [text(key), enumValue(rule, customDecisions)])),
    review_risk_rules: {
      low: enumValue(risk.low, reviewRiskModes), medium: enumValue(risk.medium, reviewRiskModes),
      high: enumValue(risk.high, reviewRiskModes), unknown: enumValue(risk.unknown, unknownRiskModes),
    },
  };
}
function readSubject(value: unknown): PermissionSubjectSettings {
  const item = record(value);
  return { subject_id: text(item.subject_id), revision: revision(item.revision), ceiling: readCeiling(item.ceiling) };
}
function readGrant(value: unknown): PermissionGrant {
  const item = record(value);
  const target = record(item.target);
  return { subject_id: text(item.subject_id), revision: revision(item.revision),
    target: { project_id: objectId(target.project_id), conversation_id: target.conversation_id === null ? null : objectId(target.conversation_id) },
    rights: rows(item.rights, 4, (right) => enumValue(right, rights), (right) => right) };
}
function sameTarget(left: PermissionTarget, right: PermissionTarget): boolean {
  return left.project_id === right.project_id && left.conversation_id === right.conversation_id;
}
export function samePermissionList(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((item) => right.includes(item));
}
export function samePermissionCeiling(left: PermissionCeiling, right: PermissionCeiling): boolean {
  return samePermissionList(left.features, right.features) && samePermissionList(left.allowed_modes, right.allowed_modes)
    && samePermissionList(left.model_refs, right.model_refs) && samePermissionList(left.tool_refs, right.tool_refs);
}
export function sameCustomRules(left: Readonly<Record<string, CustomDecision>>, right: Readonly<Record<string, CustomDecision>>): boolean {
  return Object.keys(left).length === Object.keys(right).length &&
    Object.entries(left).every(([ref, decision]) => Object.hasOwn(right, ref) && right[ref] === decision);
}

function readSnapshot(value: unknown, expected: PermissionRead): PermissionSnapshot {
  const item = record(value);
  const subject = item.subject === null ? null : readSubject(item.subject);
  const grant = item.grant === null ? null : readGrant(item.grant);
  if ((subject?.subject_id ?? undefined) !== expected.subject_id ||
    (expected.target === undefined ? grant !== null :
      grant === null || grant.subject_id !== expected.subject_id || !sameTarget(grant.target, expected.target))) invalid();
  return {
    ...readDefault(item), server_status: enumValue(item.server_status, serverStates),
    features: strings(item.features, 32), tool_refs: strings(item.tool_refs),
    models: rows(item.models, 1024, (entry) => {
      const row = record(entry);
      return { ref: text(row.ref), display_name: text(row.display_name, 160), channel_id: text(row.channel_id) };
    }, (row) => row.ref),
    subjects: rows(item.subjects, 514, (entry) => {
      const row = record(entry);
      const status = enumValue(row.status, subjectStates);
      const kind = enumValue(row.kind, subjectKinds);
      const core = row.core_admin;
      if ((core !== null && typeof core !== "boolean") || (status === "unavailable") !== (core === null)
          || (core === true && kind !== "local_owner" && kind !== "host_framework")) invalid();
      return { subject_id: text(row.subject_id), display_name: text(row.display_name), kind, status, core_admin: core };
    }, (row) => row.subject_id),
    subject, grant,
  };
}

function directoryScope({ project_id, conversation_id }: PermissionTarget) {
  return { project_id, ...(conversation_id === null ? {} : { conversation_id }) };
}

function readDirectories(value: unknown, scope: PermissionTarget): ScopedDirectories {
  const item = record(value);
  if (item.project_id !== scope.project_id || item.conversation_id !== scope.conversation_id) invalid();
  return { ...scope, revision: revision(item.revision), grants: rows(item.grants, scope.conversation_id === null ? 64 : 128, (entry) => {
    const row = record(entry);
    const scopeAccess = enumValue(row.access, access);
    const version = row.version === undefined ? undefined : revision(row.version);
    if ((scope.conversation_id === null || version !== undefined) && scopeAccess !== "read" || version === 0) invalid();
    return { grant_ref: objectId(row.grant_ref), access: scopeAccess,
      display_path: row.display_path === null ? null : text(row.display_path, 32768),
      ...(version === undefined ? {} : { version }) };
  }, (row) => row.grant_ref) };
}

export function createWorkbenchPermissionRuntime(invoke: Invoke): WorkbenchPermissionRuntime {
  return {
    async defaults() {
      const item = record(await invoke("conversation_framework_permissions_defaults", "conversation.framework.permissions.defaults", {}));
      const default_mode = enumValue(item.default_mode, permissionModes);
      const allowed_modes = modes(item.allowed_modes);
      if (!allowed_modes.includes(default_mode)) invalid();
      return { default_mode, allowed_modes };
    },
    async read(request = {}) {
      return readSnapshot(await invoke("conversation_framework_permissions_get", "conversation.framework.permissions.get", request), request);
    },
    async write(request) {
      const row = record(await invoke("conversation_framework_permissions_set", "conversation.framework.permissions.set", request));
      if (row.kind !== request.kind) invalid();
      const result = request.kind === "defaults" ? { kind: "defaults" as const, ...readDefault(row) }
        : request.kind === "subject" ? { kind: "subject" as const, ...readSubject(row) }
          : { kind: "grant" as const, ...readGrant(row) };
      if (result.revision < request.expected_revision || result.revision > request.expected_revision + 1
        || !permissionMatches(request, result)) invalid();
      return result;
    },
    async directories(scope) {
      return readDirectories(await invoke("conversation_framework_session_directories_list", "conversation.framework.session.directories.list", directoryScope(scope)), scope);
    },
    async grantReadDirectory(scope, expectedRevision, requestId) {
      const response = record(await invoke("conversation_framework_project_directory_select", "conversation.framework.project.directory.select", {
        ...directoryScope(scope), scope_access: "read", expected_revision: expectedRevision, request_id: requestId,
      }));
      if (response.request_id !== requestId) return invalid();
      if (response.status === "cancelled") return null;
      if (response.status !== "granted") return invalid();
      const grantRef = objectId(response.grant_ref);
      const value = readDirectories(response, scope);
      if (value.revision !== expectedRevision + 1 || !value.grants.some((row) => row.grant_ref === grantRef && row.version !== undefined)) invalid();
      return value;
    },
    async revokeDirectory(scope, ref, expectedRevision) {
      const value = readDirectories(await invoke("conversation_framework_session_directories_revoke",
        "conversation.framework.session.directories.revoke", { ...directoryScope(scope), grant_ref: ref, expected_revision: expectedRevision }), scope);
      if (value.grants.some((row) => row.grant_ref === ref) || value.revision < expectedRevision || value.revision > expectedRevision + 1) invalid();
      return value;
    },
  };
}

export function permissionMatches(request: PermissionUpdate, result: PermissionResult | PermissionSnapshot): boolean {
  if (request.kind === "defaults") return "default_mode" in result && request.default_mode === result.default_mode
    && (request.review_risk_rules === undefined || sameReviewRisk(
      request.review_risk_rules, result.review_risk_rules ?? defaultReviewRisk))
    && sameCustomRules(request.custom_rules, result.custom_rules);
  if (request.kind === "subject") {
    const row = "subject" in result ? result.subject : "ceiling" in result ? result : null;
    return row !== null && request.subject_id === row.subject_id && samePermissionCeiling(request.ceiling, row.ceiling);
  }
  const row = "grant" in result ? result.grant : "rights" in result ? result : null;
  return row !== null && request.subject_id === row.subject_id
    && sameTarget(request.target, row.target) && samePermissionList(request.rights, row.rights);
}

export const workbenchPermissionRuntime = createWorkbenchPermissionRuntime(invokeDesktopCommand);
