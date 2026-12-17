import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

import type { IdentityAuthStatus } from "../../../.tmp/yichen-contracts/index.js";

import {
  authErrorMessage,
  isIdentityInitializationFailure,
  isIdentityLogoutRevokedFailure,
  mayLoadPrivateSystems,
  readIdentityLogoutRecovery,
  readLockedIdentityRecovery,
  recoveredIdentityAccount,
  registrationPassphraseError,
} from "../src/core/auth-view.js";

const desktopUiRoot = resolve(process.cwd(), "apps/yichen-desktop-ui");
const appSource = readFileSync(resolve(desktopUiRoot, "src/App.tsx"), "utf8");
const stylesSource = readFileSync(
  resolve(desktopUiRoot, "src/styles.css"),
  "utf8",
);

test("locked status never permits private subsystem loading", () => {
  assert.equal(
    mayLoadPrivateSystems({
      phase: "locked",
      setup_state: "first_registration_required",
      identity_count: 0,
      default_identity: null,
      identities: [],
      session_kind: null,
      person_id: null,
      display_name: null,
      device_id: null,
      personal_workspace_id: null,
    }),
    false,
  );
});

test("only authenticated status permits the next loading stage", () => {
  assert.equal(
    mayLoadPrivateSystems({
      phase: "authenticated",
      setup_state: "ready",
      identity_count: 1,
      default_identity: null,
      identities: [],
      session_kind: "formal_device",
      person_id: "a".repeat(64),
      display_name: "Person",
      device_id: "b".repeat(32),
      personal_workspace_id: "c".repeat(32),
    }),
    true,
  );
});

test("authenticated status without a personal workspace stays gated", () => {
  assert.equal(
    mayLoadPrivateSystems({
      phase: "authenticated",
      setup_state: "ready",
      identity_count: 1,
      default_identity: null,
      identities: [],
      session_kind: "formal_device",
      person_id: "a".repeat(64),
      display_name: "Person",
      device_id: "b".repeat(32),
      personal_workspace_id: null,
    }),
    false,
  );
});

test("backup confirmation status cannot initialize private systems", () => {
  assert.equal(
    mayLoadPrivateSystems({
      phase: "backup_confirmation_required",
      setup_state: "ready",
      identity_count: 1,
      default_identity: null,
      identities: [],
      session_kind: "formal_device",
      person_id: "a".repeat(64),
      display_name: "Person",
      device_id: "b".repeat(32),
      personal_workspace_id: "c".repeat(32),
    }),
    false,
  );
});

test("unknown backend codes do not expose technical text", () => {
  assert.equal(authErrorMessage("internal.private.path"), "身份操作失败");
});

test("new identity confirmation compares the exact password and never enters a credential payload", () => {
  assert.equal(registrationPassphraseError("中文 password ", "中文 password "), null);
  for (const confirmation of ["", "中文 password", "中文 Password "]) {
    assert.match(registrationPassphraseError("中文 password ", confirmation)!, /不一致/);
  }
  const guard = appSource.indexOf("const mismatch = registrationPassphraseError(passphrase, passphraseConfirmation)");
  const create = appSource.indexOf("result = await createIdentity({");
  assert.ok(guard >= 0 && guard < create);
  assert.match(appSource.slice(guard, create), /if \(mismatch !== null\) \{\s*setError\(mismatch\);\s*return;/);
  assert.match(appSource, /mode === "register" && registrationMode === "new_identity" \? \(\s*<label htmlFor="identity-passphrase-confirmation">/);
  assert.match(appSource, /id="identity-passphrase-confirmation"[\s\S]*?required[\s\S]*?autoComplete="new-password"/);
  for (const action of ["createIdentity", "loginIdentity", "importIdentity"]) {
    const payload = appSource.match(new RegExp(`result = await ${action}\\(\\{([\\s\\S]*?)\\}\\);`))?.[1];
    assert.ok(payload);
    assert.doesNotMatch(payload, /confirmation|Confirmation/);
  }
  assert.equal(appSource.match(/setPassphrase\(""\);/g)?.length, appSource.match(/setPassphraseConfirmation\(""\);/g)?.length);
});

test("new identity creation has a distinct affirmative action before the native call", () => {
  assert.match(appSource, /if \(!creationConfirmation\) void submitIdentity\(false\)/);
  assert.match(
    appSource,
    /if \(!confirmedCreation\) \{\s*setError\(null\);\s*setCreationConfirmation\(true\);\s*return;/,
  );
  assert.equal(appSource.match(/submitIdentity\(true\)/g)?.length, 1);
  assert.match(appSource, /data-confirm="true" onClick=\{\(\) => dismiss\(onConfirm\)\}[\s\S]*?>\s*从未注册，创建身份/u);
});

test("credential resource exhaustion is distinct from generic unavailable storage", () => {
  assert.equal(
    authErrorMessage("identity.device_secret_store_resource_exhausted"),
    "Windows 安全存储资源不足，请检查凭据存储后重试",
  );
});

test("post-password local device and profile failures do not accuse the root credential", () => {
  const missing = authErrorMessage("identity.device_secret_missing");
  assert.match(missing, /身份包已解锁/);
  assert.match(missing, /YICHEN_DATA_ROOT/);
  assert.match(missing, /不会停用原设备或迁移数据/);
  assert.match(
    authErrorMessage("identity.device_registration_unreadable"),
    /设备登记文件/,
  );
  assert.match(
    authErrorMessage("identity.profile_integrity_failed"),
    /现有数据未被覆盖/,
  );
  assert.doesNotMatch(missing, /身份包已损坏/);
});

test("retired hardware gates do not retain machine-binding diagnostics", () => {
  for (const code of [
    "identity.device_binding_mismatch",
    "identity.device_hardware_mismatch",
    "identity.hardware_identity_unavailable",
  ]) {
    assert.equal(authErrorMessage(code), "身份操作失败");
  }
});

test("identity transition contention has an actionable message", () => {
  assert.equal(
    authErrorMessage("xingshi.offline_recovery_active"),
    "系统恢复或身份切换正在进行，请稍后重试",
  );
});

function recoveredLockedStatus(): IdentityAuthStatus {
  const identity = {
    person_id: "a".repeat(64),
    account_name: "registered-account",
    display_name: "Registered Person",
    package_path: "synthetic/formal.yid",
    device_name: "Synthetic Device",
  };
  return {
    phase: "locked",
    setup_state: "ready",
    identity_count: 1,
    default_identity: identity,
    identities: [identity],
    session_kind: null,
    person_id: null,
    display_name: null,
    device_id: null,
    personal_workspace_id: null,
  };
}

test("post-prepare recovery refreshes durable local registration without authentication", async () => {
  let reads = 0;
  const status = recoveredLockedStatus();
  const recovery = await readLockedIdentityRecovery(
    "component.identity_cleanup_failed",
    async () => { reads += 1; return status; },
    () => true,
  );
  assert.equal(reads, 1);
  assert.equal(recovery.status, "ready");
  if (recovery.status !== "ready") throw new Error("locked recovery expected");
  assert.equal(mayLoadPrivateSystems(recovery.identity), false);
  assert.equal(recoveredIdentityAccount(recovery.identity, " registered-account "), "registered-account");
  assert.equal(recoveredIdentityAccount(recovery.identity, "another-account"), null);
  for (const code of [
    "component.identity_cleanup_failed",
    "identity.initialization_transition_failed",
    "identity.initialization_publication_failed",
  ]) {
    assert.equal(isIdentityInitializationFailure(code), true);
    assert.match(authErrorMessage(code), /身份已验证/);
    assert.match(authErrorMessage(code), /身份记录已保留/);
    assert.doesNotMatch(authErrorMessage(code), /密码错误|身份包已损坏|创建新身份/);
  }
});

test("ordinary password rejection never triggers a status query or automatic retry", async () => {
  let reads = 0;
  const recovery = await readLockedIdentityRecovery(
    "identity.package_authentication_failed",
    async () => { reads += 1; return recoveredLockedStatus(); },
    () => true,
  );
  assert.equal(recovery.status, "not_required");
  assert.equal(reads, 0);
  assert.equal(isIdentityInitializationFailure("xingshi.formal_state_unavailable"), false);
});

test("late locked recovery cannot replace a newer UI request or scope", async () => {
  let generation = 1;
  let resolveStatus!: (status: IdentityAuthStatus) => void;
  const pending = new Promise<IdentityAuthStatus>((resolve) => { resolveStatus = resolve; });
  const recovery = readLockedIdentityRecovery(
    "identity.initialization_transition_failed",
    () => pending,
    () => generation === 1,
  );
  generation = 2;
  resolveStatus(recoveredLockedStatus());
  assert.equal((await recovery).status, "obsolete");
});

test("failed or authenticated status recovery stays blocked and can retry only the read", async () => {
  const unavailable = await readLockedIdentityRecovery(
    "component.identity_cleanup_failed",
    async () => { throw new Error("synthetic status unavailable"); },
    () => true,
  );
  assert.equal(unavailable.status, "unavailable");
  const authenticated = await readLockedIdentityRecovery(
    "component.identity_cleanup_failed",
    async () => ({ ...recoveredLockedStatus(), phase: "authenticated" }),
    () => true,
  );
  assert.equal(authenticated.status, "unavailable");
  const retry = await readLockedIdentityRecovery(
    "component.identity_cleanup_failed",
    async () => recoveredLockedStatus(),
    () => true,
  );
  assert.equal(retry.status, "ready");
  assert.match(appSource, /recoverInitialization\(code, \(\) =>/);
  assert.match(appSource, /onClick=\{\(\) => void retryInitializationRecovery\(\)\}/);
});

test("confirmed logout revocation never reconciles an authenticated or unavailable reply", async () => {
  const code = "identity.logout_recovery_required";
  assert.equal(isIdentityLogoutRevokedFailure(code), true);
  assert.equal(isIdentityLogoutRevokedFailure("desktop.invalid_command_name"), false);
  assert.equal(isIdentityLogoutRevokedFailure("identity.authentication_worker_unavailable"), false);
  for (const readStatus of [
    async (): Promise<IdentityAuthStatus> => { throw new Error("synthetic registry unavailable"); },
    async (): Promise<IdentityAuthStatus> => ({ ...recoveredLockedStatus(), phase: "authenticated" }),
  ]) {
    assert.equal((await readIdentityLogoutRecovery(code, readStatus, () => true)).status, "unavailable");
  }
  const locked = await readIdentityLogoutRecovery(code, async () => recoveredLockedStatus(), () => true);
  assert.equal(locked.status, "ready");
  assert.match(authErrorMessage(code), /身份已退出/);
  assert.match(authErrorMessage(code), /重试读取本机身份/);
});

test("unrevoked logout failures preserve real authentication and late recovery is ignored", async () => {
  const authenticated: IdentityAuthStatus = { ...recoveredLockedStatus(), phase: "authenticated" };
  const current = await readIdentityLogoutRecovery(
    "desktop.invalid_command_name",
    async () => authenticated,
    () => true,
  );
  assert.equal(current.status, "ready");
  if (current.status !== "ready") throw new Error("current identity expected");
  assert.equal(current.identity, authenticated);
  let active = true;
  let resolveStatus!: (status: IdentityAuthStatus) => void;
  const pending = new Promise<IdentityAuthStatus>((resolve) => { resolveStatus = resolve; });
  const recovery = readIdentityLogoutRecovery(
    "identity.logout_recovery_required",
    () => pending,
    () => active,
  );
  active = false;
  resolveStatus(recoveredLockedStatus());
  assert.equal((await recovery).status, "obsolete");
});

test("identity submissions use a synchronous in-flight guard", () => {
  assert.match(appSource, /const identityOperationInFlight = useRef\(false\)/);
  assert.equal(
    appSource.match(
      /if\s*\(\s*identityOperationInFlight\.current\s*\|\|\s*busy\s*\|\|\s*disabled/g,
    )?.length,
    3,
  );
  assert.equal(
    appSource.match(/identityOperationInFlight\.current = true;/g)?.length,
    3,
  );
  assert.equal(
    appSource.match(/identityOperationInFlight\.current = false;/g)?.length,
    3,
  );
});

test("authentication transitions share one intact UTF-8 loading message", () => {
  assert.equal(appSource.match(/正在打开个人系统/g)?.length, 1);
  assert.equal(
    appSource.match(/正在装载当前身份的运行模式与本机设置/g)?.length,
    1,
  );
  assert.equal(
    appSource.match(
      /<SystemLoadingPage\s+\{\.\.\.personalSystemLoadingCopy\}\s+progress=\{[^}]*\}\s*\/>/g,
    )?.length,
    2,
  );
  assert.doesNotMatch(appSource, /姝|鎵|绯|瑁|褰|韬|闈||鐨|/);
});

test("credential UI keeps the visual redesign scoped to login and registration", () => {
  assert.match(
    appSource,
    /identity-gate identity-gate--credentials\$\{mode === "register" \? " identity-gate--registration" : ""\}/,
  );
  assert.match(appSource, /<img src="\/brand\/celestial-mark\.png" alt="" \/>/);
  assert.match(
    stylesSource,
    /\.auth-shell\s*\{[^}]*celestial-shell-background\.png[^}]*\}/s,
  );

  const panelStyle = stylesSource.match(
    /\.identity-gate--credentials \.identity-panel\s*\{([^}]*)\}/s,
  )?.[1];
  assert.ok(panelStyle);
  assert.match(panelStyle, /background: var\(--color-auth-panel-surface\)/);
  assert.doesNotMatch(panelStyle, /\bopacity\s*:/);
  assert.doesNotMatch(panelStyle, /\boverflow\s*:|\bmax-height\s*:|scrollbar-gutter/);

  assert.match(
    stylesSource,
    /\.auth-announcement-rail\s*\{[^}]*background: transparent[^}]*\}/s,
  );
  assert.match(appSource, /className="auth-announcement-bubble"/);
  assert.match(appSource, /createFrontendBuildInfo\(__YICHEN_UI_VERSION__\)/u);
  assert.match(appSource, /const displayVersion = formatReleaseVersion\(buildInfo\.uiVersion\)/u);
  assert.match(appSource, /version: `易辰 v\$\{displayVersion\}`/u);
  assert.match(appSource, /<small>\{announcement\.version\}<\/small>/u);
});

test("registration reflows fields without hiding controls or adding an inner scroller", () => {
  assert.match(appSource, /className=\{mode === "register" \? "identity-registration-form" : undefined\}/);
  assert.match(appSource, /data-registration-mode=\{mode === "register" \? registrationMode : undefined\}/);
  assert.ok(appSource.indexOf('className="auth-device-field"') < appSource.indexOf('className="auth-package-field"'));
  assert.match(stylesSource, /\.identity-gate--registration\s*\{[^}]*minmax\(100px, 1fr\) minmax\(0, 520px\)/s);
  assert.match(stylesSource, /\.identity-panel \.identity-registration-form\s*\{[^}]*repeat\(2, minmax\(0, 1fr\)\)/s);
  assert.match(stylesSource, /\.identity-gate--credentials\s*\{[^}]*align-items: safe center/s);
  assert.match(stylesSource, /\.auth-shell\s*\{[^}]*min-width: 0;[^}]*min-height: 0;/s);
});

test("auth artwork ships as a wide backdrop and transparent star mark", () => {
  const backdrop = readPngHeader(
    resolve(desktopUiRoot, "public/brand/celestial-shell-background.png"),
  );
  const mark = readPngHeader(
    resolve(desktopUiRoot, "public/brand/celestial-mark.png"),
  );

  assert.ok(backdrop.width >= 1600);
  assert.ok(backdrop.width / backdrop.height > 1.7);
  assert.ok(mark.width >= 512);
  assert.equal(mark.width, mark.height);
  assert.equal(mark.colorType, 6);
});

function readPngHeader(path: string): Readonly<{
  width: number;
  height: number;
  colorType: number;
}> {
  const png = readFileSync(path);
  assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
  return {
    width: png.readUInt32BE(16),
    height: png.readUInt32BE(20),
    colorType: png[25] ?? -1,
  };
}
