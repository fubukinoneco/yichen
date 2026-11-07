import type {
  ServerAuthorizationManagedMember,
  ServerAuthorizationManagementRequest,
  ServerAuthorizationPermissionEntry,
  ServerAuthorizationSnapshot,
} from "../../../../../.tmp/yichen-contracts/index.js";

export const AUTHORIZATION_MODIFY = "server.authorization.modify";
export const AUTHORIZATION_CORE_GROUP = "core_administrator";

export function copyAuthorization(
  value: ServerAuthorizationSnapshot,
): ServerAuthorizationSnapshot {
  return {
    schema_version: value.schema_version,
    grants: value.grants.map((grant) => ({ ...grant })),
    file_rules: value.file_rules.map((rule) => ({
      ...rule,
      allow: [...rule.allow],
      deny: [...rule.deny],
    })),
  };
}

export function hasAuthorizationModify(
  value: ServerAuthorizationSnapshot,
): boolean {
  return value.grants.some(
    (grant) => grant.permission_id === AUTHORIZATION_MODIFY,
  );
}

export function memberIsProtected(
  member: ServerAuthorizationManagedMember,
): boolean {
  return (
    member.authorization !== null &&
    hasAuthorizationModify(member.authorization.snapshot)
  );
}

export function canSelectAuthorizationGroup(
  current: ServerAuthorizationSnapshot | null,
  template: ServerAuthorizationSnapshot,
  localOwner: boolean,
): boolean {
  if (localOwner) return true;
  // Transfer preserves the personal snapshot; only the first join copies.
  return !hasAuthorizationModify(current ?? template);
}

export function permissionLabel(
  entry: ServerAuthorizationPermissionEntry,
): string {
  if (entry.display_name !== null) return entry.display_name;
  const labels: Record<string, string> = {
    [AUTHORIZATION_MODIFY]: "权限修改",
    "module:system.resource_manager:manage": "资源管理与共享作业",
    "module:server.forum:manage": "论坛管理",
    "module:system.download_center:view_owner": "查看传输成员归属",
  };
  return labels[entry.permission_id] ?? entry.permission_id;
}

export function permissionIsConfigurable(
  entry: ServerAuthorizationPermissionEntry,
): boolean {
  return (
    entry.permission_id === AUTHORIZATION_MODIFY ||
    entry.permission_id === "module:system.resource_manager:manage" ||
    entry.permission_id === "module:server.forum:manage" ||
    entry.permission_id === "module:system.download_center:view_owner" ||
    /^component:[^:]+:use$/.test(entry.permission_id)
  );
}

export function setAuthorizationPermission(
  value: ServerAuthorizationSnapshot,
  entry: ServerAuthorizationPermissionEntry,
  enabled: boolean,
  localOwner: boolean,
): ServerAuthorizationSnapshot {
  const next = copyAuthorization(value);
  if (
    (enabled && !entry.available) ||
    !permissionIsConfigurable(entry) ||
    (entry.permission_id === AUTHORIZATION_MODIFY && !localOwner)
  )
    return next;
  next.grants = next.grants.filter(
    (grant) => grant.permission_id !== entry.permission_id,
  );
  if (enabled)
    next.grants.push({
      permission_id: entry.permission_id,
      definition_version: entry.definition_version,
      security_epoch: entry.security_epoch,
    });
  next.grants.sort((left, right) =>
    left.permission_id.localeCompare(right.permission_id),
  );
  return next;
}

export type AuthorizationDifference = Readonly<{
  added: string[];
  removed: string[];
  updated: string[];
  changedFileRules: number;
}>;

export function authorizationDifference(
  before: ServerAuthorizationSnapshot,
  after: ServerAuthorizationSnapshot,
): AuthorizationDifference {
  const previous = new Map(
    before.grants.map((grant) => [grant.permission_id, grant]),
  );
  const next = new Map(
    after.grants.map((grant) => [grant.permission_id, grant]),
  );
  const oldRules = new Map(
    before.file_rules.map((rule) => [rule.rule_id, JSON.stringify(rule)]),
  );
  const newRules = new Map(
    after.file_rules.map((rule) => [rule.rule_id, JSON.stringify(rule)]),
  );
  return {
    added: [...next.keys()].filter((id) => !previous.has(id)).sort(),
    removed: [...previous.keys()].filter((id) => !next.has(id)).sort(),
    updated: [...next.keys()]
      .filter(
        (id) =>
          previous.has(id) &&
          JSON.stringify(previous.get(id)) !== JSON.stringify(next.get(id)),
      )
      .sort(),
    changedFileRules: new Set(
      [...oldRules.keys(), ...newRules.keys()].filter(
        (id) => oldRules.get(id) !== newRules.get(id),
      ),
    ).size,
  };
}

export function authorizationOperationId(
  request: ServerAuthorizationManagementRequest,
): string | null {
  if (request.kind === "write") return request.request.operation_id;
  if (
    request.kind === "initialize" ||
    request.kind === "activate_migration" ||
    request.kind === "set_member_status" ||
    request.kind === "revoke_member_device"
  )
    return request.operation_id;
  return null;
}

export function authorizationErrorCode(cause: unknown): string {
  if (typeof cause === "string") return cause;
  if (
    typeof cause === "object" &&
    cause !== null &&
    "code" in cause &&
    typeof cause.code === "string"
  )
    return cause.code;
  return cause instanceof Error
    ? cause.message
    : "server.authorization_unavailable";
}

export type AuthorizationFailure =
  | "conflict"
  | "denied"
  | "unavailable"
  | "effect_uncertain";
export function authorizationFailure(cause: unknown): AuthorizationFailure {
  const code = authorizationErrorCode(cause);
  if (code.includes("conflict")) return "conflict";
  if (
    code.includes("uncertain") ||
    code === "remote.request_send_failed" ||
    code === "remote.response_receive_failed" ||
    code === "remote.response_binding_invalid"
  )
    return "effect_uncertain";
  if (
    code.includes("denied") ||
    code.includes("forbidden") ||
    code.includes("owner_required") ||
    code === "identity.authentication_required" ||
    code === "server.owner_authentication_required" ||
    code === "server.account_login_required" ||
    code === "remote.authentication_rejected" ||
    code === "remote.session_expired"
  )
    return "denied";
  return "unavailable";
}

export function newAuthorizationId(): string {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  if (bytes.every((byte) => byte === 0))
    throw new Error("server.authorization_random_unavailable");
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}
