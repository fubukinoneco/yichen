import type { IdentityAuthStatus } from "../../../../.tmp/yichen-contracts/index.js";

const ERROR_MESSAGES: Readonly<Record<string, string>> = {
  "identity.backup_confirmation_required": "请先确认身份包备份责任",
  "identity.passphrase_invalid": "请输入有效密码",
  "identity.package_authentication_failed": "密码错误或身份包已损坏",
  "identity.package_target_exists": "目标位置已有文件",
  "identity.package_identity_mismatch": "身份包校验失败",
  "identity.package_storage_unavailable": "无法访问身份包存储",
  "identity.package_invalid": "身份包格式无效或不受支持",
  "identity.device_already_registered": "当前设备已存在登记",
  "identity.device_storage_unavailable": "当前设备的系统安全存储不可用",
  "identity.device_secret_missing":
    "身份包已解锁，但缺少本机设备密钥。请保留现有数据，使用 YICHEN_DATA_ROOT 指定新的本机数据目录后重新启动，再引用同一 .yid；不会停用原设备或迁移数据。",
  "identity.device_registration_unreadable":
    "身份包已解锁，但无法读取本机设备登记文件",
  "identity.device_secret_store_resource_exhausted":
    "Windows 安全存储资源不足，请检查凭据存储后重试",
  "identity.device_integrity_failed": "当前设备凭证校验失败",
  "identity.device_registration_invalid": "当前设备登记无效",
  "identity.crypto_unavailable": "系统安全随机或密码能力不可用",
  "identity.already_authenticated": "当前身份已经登录",
  "identity.authentication_required": "请先完成身份登录",
  "identity.local_registration_required":
    "该身份尚未在当前设备注册，请使用引用已有身份",
  "identity.account_name_conflict": "该账号名已被另一个本机身份使用",
  "identity.local_registry_unavailable": "无法读取本机身份目录",
  "identity.local_registry_invalid": "本机身份目录已损坏或版本不受支持",
  "identity.local_registry_identity_mismatch": "本机身份目录与身份包不一致",
  "identity.local_registry_capacity_exceeded": "本机登记的身份数量已达到上限",
  "identity.profile_unavailable": "身份包已解锁，但无法加载当前身份的本机配置",
  "identity.profile_creation_conflict": "身份配置正在被其他进程创建，请重试",
  "identity.profile_integrity_failed":
    "身份包已解锁，但本机配置校验失败；现有数据未被覆盖",
  "component.identity_cleanup_failed":
    "身份已验证，但本机运行状态清理失败；身份记录已保留，当前仍未登录",
  "identity.initialization_transition_failed":
    "身份已验证，但本机运行状态切换未完成；身份记录已保留，当前仍未登录",
  "identity.initialization_publication_failed":
    "身份已验证，但本机登录提交失败；身份记录已保留",
  "identity.logout_recovery_required":
    "身份已退出，但本机运行状态或身份列表暂时无法恢复；请重试读取本机身份",
  "xingshi.offline_recovery_active": "系统恢复或身份切换正在进行，请稍后重试",
};

export function authErrorMessage(code: string): string {
  return ERROR_MESSAGES[code] ?? "身份操作失败";
}

export function registrationPassphraseError(passphrase: string, confirmation: string): string | null {
  return passphrase === confirmation ? null : "两次输入的个人密码不一致，请重新核对";
}

export function isIdentityInitializationFailure(code: string): boolean {
  return (
    code === "component.identity_cleanup_failed" ||
    code === "identity.initialization_transition_failed" ||
    code === "identity.initialization_publication_failed"
  );
}

type IdentityStatusRecovery =
  | Readonly<{ status: "ready"; identity: IdentityAuthStatus }>
  | Readonly<{ status: "unavailable" | "obsolete" }>;

export type LockedIdentityRecovery =
  | IdentityStatusRecovery
  | Readonly<{ status: "not_required" }>;

export async function readLockedIdentityRecovery(
  code: string,
  readStatus: () => Promise<IdentityAuthStatus>,
  isCurrent: () => boolean,
): Promise<LockedIdentityRecovery> {
  if (!isIdentityInitializationFailure(code)) return { status: "not_required" };
  return readIdentityStatusRecovery(readStatus, isCurrent, true);
}

export function isIdentityLogoutRevokedFailure(code: string): boolean {
  return code === "identity.logout_recovery_required";
}

export function readIdentityLogoutRecovery(
  code: string,
  readStatus: () => Promise<IdentityAuthStatus>,
  isCurrent: () => boolean,
): Promise<IdentityStatusRecovery> {
  return readIdentityStatusRecovery(
    readStatus,
    isCurrent,
    isIdentityLogoutRevokedFailure(code),
  );
}

async function readIdentityStatusRecovery(
  readStatus: () => Promise<IdentityAuthStatus>,
  isCurrent: () => boolean,
  requireLocked: boolean,
): Promise<IdentityStatusRecovery> {
  if (!isCurrent()) return { status: "obsolete" };
  try {
    const identity = await readStatus();
    if (!isCurrent()) return { status: "obsolete" };
    return !requireLocked || identity.phase === "locked"
      ? { status: "ready", identity }
      : { status: "unavailable" };
  } catch {
    return { status: isCurrent() ? "unavailable" : "obsolete" };
  }
}

export function recoveredIdentityAccount(
  status: IdentityAuthStatus,
  attemptedAccount: string,
): string | null {
  const identities =
    status.identities ??
    (status.default_identity === undefined || status.default_identity === null
      ? []
      : [status.default_identity]);
  return (
    identities.find((identity) => identity.account_name === attemptedAccount.trim())
      ?.account_name ?? null
  );
}

export function mayLoadPrivateSystems(status: IdentityAuthStatus): boolean {
  return (
    status.phase === "authenticated" &&
    typeof status.person_id === "string" &&
    typeof status.device_id === "string" &&
    typeof status.personal_workspace_id === "string"
  );
}
