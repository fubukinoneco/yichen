import { AlertTriangle, RefreshCw, Sparkles } from "lucide-react";
import { type FormEvent, Suspense, useEffect, useRef, useState } from "react";

import type {
  ConfirmationBinding,
  DesktopExitPlan,
  IdentityAuthResult,
  IdentityAuthStatus,
  IdentityCreateRequest,
  IdentityImportRequest,
  IdentityLoginRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import { type LoadState, selectForegroundStartup } from "./app/app-state.js";
import { useAppController } from "./app/use-app-controller";
import {
  authErrorMessage,
  isIdentityInitializationFailure,
  type LockedIdentityRecovery,
  mayLoadPrivateSystems,
  recoveredIdentityAccount,
  registrationPassphraseError,
} from "./core/auth-view";
import { createFrontendBuildInfo } from "./core/build-info";
import { exitConfirmationView } from "./core/confirmation-view";
import { formatReleaseVersion } from "./core/release-version.js";
import { effectAttributes } from "./design/effects.js";
import { useVisualPreferenceStyle } from "./design/visual-preference-style.js";
import { useSystemNotifications } from "./notifications/system-notification-bridge.js";
import { DesktopRuntimeError } from "./platform/ipc-client";
import type { AvailableUpdate } from "./platform/desktop-update-runtime.js";
import { CloseChoiceLayer } from "./ui/close-choice-layer.js";
import { ConfirmationLayer } from "./ui/confirmation-layer";
import { SystemErrorPage, SystemLoadingPage } from "./ui/system-pages";
import { TerminalExitLayer } from "./ui/terminal-exit-layer.js";

const buildInfo = createFrontendBuildInfo(__YICHEN_UI_VERSION__);
const displayVersion = formatReleaseVersion(buildInfo.uiVersion);
const loadAuthenticatedDesktop = () => import("./ui/authenticated-desktop.js");
export const authAnnouncements = [
  {
    id: `internal-v${buildInfo.uiVersion}`,
    title: "内部正式版公告",
    version: `易辰 v${displayVersion}`,
    message:
      `当前为易辰 v${displayVersion} 内部正式版。本版从全新工作区开始，不接管旧测试版数据。后续更新将逐版本说明支持来源；涉及数据结构变化时，会先说明转换、备份与验证要求。感谢您的反馈。`,
  },
] as const;
const personalSystemLoadingCopy = {
  title: "正在打开个人系统",
  detail: "正在装载当前身份的运行模式与本机设置",
} as const;

type AuthMode = "login" | "register";
type RegistrationMode = "new_identity" | "existing_identity";

export function App() {
  const controller = useAppController();
  const { state } = controller;
  const authStatus = state.auth.status === "ready" ? state.auth.value : null;
  const mayPrepareDesktop = authStatus !== null && mayLoadPrivateSystems(authStatus);
  const [desktopChunk, setDesktopChunk] = useState<
    LoadState<Awaited<ReturnType<typeof loadAuthenticatedDesktop>>>
  >({ status: "loading" });
  const chunkStatus = desktopChunk.status;
  useEffect(() => {
    if (!mayPrepareDesktop || chunkStatus !== "loading") return;
    let active = true;
    void loadAuthenticatedDesktop().then(
      (value) => { if (active) setDesktopChunk({ status: "ready", value }); },
      () => { if (active) setDesktopChunk({ status: "failed", message: "桌面界面未能装载" }); },
    );
    return () => { active = false; };
  }, [mayPrepareDesktop, chunkStatus]);
  const foregroundStartup = selectForegroundStartup(state, !mayPrepareDesktop
    ? "pending"
    : chunkStatus === "failed" ? "failed" : "loading");
  const desktopLoadFailed = mayPrepareDesktop && desktopChunk.status === "failed";
  const visualStyle = useVisualPreferenceStyle(
    state.privateSystems.status === "ready"
      ? state.privateSystems.value.visualPreferences
      : null,
    state.auth.status === "ready" ? (state.auth.value.person_id ?? null) : null,
  );
  useSystemNotifications(state.commandErrors, state.aiFloating.errorCode);
  const runtimeStatus =
    state.bootstrap.status === "ready"
      ? `核心 ${formatReleaseVersion(state.bootstrap.value.kernel_version)} · WebView2 ${state.bootstrap.value.webview2_version}`
      : "桌面运行时正在初始化";
  const exit = (
    <>
    <ExitConfirmation
      plan={state.exitPlan}
      busy={state.busy.exit}
      update={controller.updateExitTarget}
      error={state.commandErrors.exit ?? null}
      onCancel={controller.cancelExit}
      onConfirm={controller.confirmExit}
    />
    {controller.terminalExitPending && state.exitPlan === null && <TerminalExitLayer
      busy={state.busy.exit}
      error={state.commandErrors.exit ?? null}
      onRetry={controller.prepareExit}
    />}
    </>
  );
  const closeChoice = controller.closePromptOpen && !controller.terminalExitPending ? (
    <CloseChoiceLayer
      busy={controller.closeDecisionBusy}
      error={controller.closePreferenceError}
      onCancel={controller.cancelClosePrompt}
      onDecide={controller.decideClose}
    />
  ) : null;

  if (controller.phase === "booting") {
    return (
      <main className="system-shell" data-private-systems-loaded="false">
        <SystemHeader
          onExit={controller.requestCloseChoice}
          exitBusy={state.busy.exit}
        />
        <SystemLoadingPage
          title="正在启动易辰"
          detail="正在连接桌面核心与身份服务"
          progress={foregroundStartup}
        />
        {exit}
        {closeChoice}
      </main>
    );
  }

  if (controller.phase === "failed" || desktopLoadFailed) {
    return (
      <main className="system-shell" data-private-systems-loaded="false">
        <SystemHeader
          onExit={controller.requestCloseChoice}
          exitBusy={state.busy.exit}
        />
        <SystemErrorPage
          message={controller.failureMessage ??
            (desktopChunk.status === "failed" ? desktopChunk.message : "系统状态不可用")}
          onRetry={() => {
            if (desktopLoadFailed) setDesktopChunk({ status: "loading" });
            controller.retry();
          }}
          progress={foregroundStartup}
        />
        {exit}
        {closeChoice}
      </main>
    );
  }

  if (controller.phase === "locked" && state.auth.status === "ready") {
    return (
      <main
      className="auth-shell auth-ui-v2"
        data-private-systems-loaded="false"
        data-runtime-event={state.runtimeEventReceived ? "received" : "waiting"}
      >
        <SystemHeader
          onExit={controller.requestCloseChoice}
          exitBusy={state.busy.exit}
        />
        <AuthAnnouncementRail announcements={authAnnouncements} />
        <IdentityGate
          status={state.auth.value}
          disabled={false}
          onAuthenticated={controller.authenticate}
          createIdentity={controller.createIdentity}
          importIdentity={controller.importIdentity}
          loginIdentity={controller.loginIdentity}
          recoverInitialization={controller.recoverIdentityInitialization}
          confirmBackup={controller.confirmIdentityBackup}
          selectFormalPackage={controller.selectFormalPackage}
        />
        <footer className="auth-runtime-status">{runtimeStatus}</footer>
        {exit}
        {closeChoice}
      </main>
    );
  }

  if (
    authStatus === null ||
    !mayPrepareDesktop ||
    controller.phase === "loading_private" ||
    state.privateSystems.status !== "ready" ||
    desktopChunk.status !== "ready"
  ) {
    return (
      <main className="system-shell" data-private-systems-loaded={state.privateSystems.status === "ready"}>
        <SystemHeader
          onExit={controller.requestCloseChoice}
          exitBusy={state.busy.exit}
        />
        <SystemLoadingPage {...personalSystemLoadingCopy} progress={foregroundStartup} />
        {exit}
        {closeChoice}
      </main>
    );
  }

  const { AuthenticatedDesktop } = desktopChunk.value;
  return (
    <Suspense
      fallback={
        <main className="system-shell" data-private-systems-loaded="true">
          <SystemHeader onExit={controller.requestCloseChoice} exitBusy={state.busy.exit} />
          <SystemLoadingPage
            {...personalSystemLoadingCopy}
            progress={selectForegroundStartup(state, "loading")}
          />
          {exit}
          {closeChoice}
        </main>
      }
    >
      <AuthenticatedDesktop
        authStatus={authStatus}
        closeChoice={closeChoice}
        controller={controller}
        exit={exit}
        privateSystems={state.privateSystems.value}
        visualStyle={visualStyle}
      />
    </Suspense>
  );
}

export function SystemHeader({
  onExit,
  exitBusy,
}: Readonly<{ onExit: () => void; exitBusy: boolean }>) {
  return (
    <header className="bootstrap-header">
      <strong>{buildInfo.productName}</strong>
      <span className="authenticated-identity">
        <span>v{displayVersion}</span>
        <button
          type="button"
          disabled={exitBusy}
          onClick={() => void onExit()}
          {...effectAttributes("press_feedback")}
        >
          退出易辰
        </button>
      </span>
    </header>
  );
}

export function AuthAnnouncementRail({
  announcements,
}: Readonly<{
  announcements: ReadonlyArray<{
    id: string;
    title: string;
    version: string;
    message: string;
  }>;
}>) {
  return (
    <aside className="auth-announcement-rail" aria-label="公告">
      {announcements.map((announcement) => (
        <article className="auth-announcement-bubble" key={announcement.id}>
          <header>
            <Sparkles size={18} aria-hidden="true" />
            <span>
              <strong>{announcement.title}</strong>
              <small>{announcement.version}</small>
            </span>
          </header>
          <p>{announcement.message}</p>
        </article>
      ))}
    </aside>
  );
}

function ExitConfirmation({
  plan,
  busy,
  update,
  error,
  onCancel,
  onConfirm,
}: Readonly<{
  plan: DesktopExitPlan | null;
  busy: boolean;
  update: AvailableUpdate | null;
  error: string | null;
  onCancel: () => void;
  onConfirm: (binding: ConfirmationBinding) => Promise<void>;
}>) {
  if (plan === null) return busy && update !== null ? <UpdateExitProgress /> : null;
  const model = exitConfirmationView(plan, update === null ? undefined : update.repair_current ? "repair" : "upgrade");
  return (
    <ConfirmationLayer
      model={busy && update !== null ? { ...model, summary: "正在完成退出准备并打开维护窗口。" } : model}
      busy={busy}
      error={error}
      onCancel={onCancel}
      onConfirm={onConfirm}
    />
  );
}

function UpdateExitProgress() {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => { if (element?.open) element.close(); };
  }, []);
  return <dialog ref={dialog} className="confirmation-layer" aria-label="正在准备退出"
    onCancel={(event) => event.preventDefault()}>
    <header className="confirmation-header"><h2>正在准备退出并打开维护窗口</h2></header>
    <progress aria-label="正在检查当前任务和保存状态" />
  </dialog>;
}

function CreateIdentityConfirmation({
  onCancel,
  onUseExisting,
  onConfirm,
}: Readonly<{
  onCancel: () => void;
  onUseExisting: () => void;
  onConfirm: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    if (!element.open) element.showModal();
    cancel.current?.focus();
    return () => { if (element.open) element.close(); };
  }, []);

  function dismiss(action: () => void) {
    dialog.current?.close();
    action();
  }

  return (
    <dialog
      ref={dialog}
      className="confirmation-layer identity-create-confirmation"
      aria-labelledby="identity-create-confirmation-title"
      aria-describedby="identity-create-confirmation-priority"
      onCancel={(event) => {
        event.preventDefault();
        dismiss(onCancel);
      }}
      {...effectAttributes("fade_in")}
    >
      <header className="confirmation-header">
        <AlertTriangle size={20} aria-hidden="true" />
        <h2 id="identity-create-confirmation-title">创建身份前，请确认</h2>
      </header>
      <ol className="identity-guide-steps">
        <li id="identity-create-confirmation-priority">
          <strong>请确认：你从未在任何设备注册过易辰。</strong>
          已有身份请选「引用已有身份」，不要重新注册。
        </li>
        <li>
          <strong>身份由你保管。</strong>
          易辰免费、开源，身份在本机管理，没有官方账号服务器。丢了凭证或忘了密码，官方无法找回。请妥善保管凭证和密码，不要外泄；保管和分享由你负责。
          <a href="https://github.com/fubukinoneco/yichen" target="_blank" rel="noopener noreferrer"
            aria-label="GitHub 桌面源码">
            github.com/fubukinoneco/yichen
          </a>
        </li>
        <li>
          <strong>请依法使用。</strong>
          易辰不提供违法用途指引，你需对自己的操作和后果负责。
        </li>
      </ol>
      <footer className="confirmation-actions">
        <button type="button" onClick={() => dismiss(onUseExisting)} {...effectAttributes("press_feedback")}>
          引用已有身份
        </button>
        <button ref={cancel} type="button" onClick={() => dismiss(onCancel)} {...effectAttributes("press_feedback")}>
          取消
        </button>
        <button type="button" data-confirm="true" onClick={() => dismiss(onConfirm)} {...effectAttributes("press_feedback")}>
          从未注册，创建身份
        </button>
      </footer>
    </dialog>
  );
}

export function IdentityGate({
  status,
  disabled,
  onAuthenticated,
  createIdentity,
  importIdentity,
  loginIdentity,
  recoverInitialization,
  confirmBackup,
  selectFormalPackage,
}: Readonly<{
  status: IdentityAuthStatus;
  disabled: boolean;
  onAuthenticated: (status: IdentityAuthStatus) => void;
  createIdentity: (
    payload: IdentityCreateRequest,
  ) => Promise<IdentityAuthResult>;
  importIdentity: (
    payload: IdentityImportRequest,
  ) => Promise<IdentityAuthResult>;
  loginIdentity: (payload: IdentityLoginRequest) => Promise<IdentityAuthResult>;
  recoverInitialization: (
    code: string,
    isCurrentRequest: () => boolean,
  ) => Promise<LockedIdentityRecovery>;
  confirmBackup: () => Promise<IdentityAuthResult>;
  selectFormalPackage: () => Promise<string | null>;
}>) {
  const firstRegistration =
    status.setup_state === "first_registration_required";
  const defaultIdentity = status.default_identity ?? null;
  const localIdentities =
    status.identities ?? (defaultIdentity === null ? [] : [defaultIdentity]);
  const [mode, setMode] = useState<AuthMode>(
    firstRegistration ? "register" : "login",
  );
  const [registrationMode, setRegistrationMode] =
    useState<RegistrationMode>("new_identity");
  const [packagePath, setPackagePath] = useState("");
  const [accountName, setAccountName] = useState(
    defaultIdentity?.account_name ?? "",
  );
  const [displayName, setDisplayName] = useState("");
  const [deviceName, setDeviceName] = useState(
    defaultIdentity?.device_name ?? "Windows 设备",
  );
  const [passphrase, setPassphrase] = useState("");
  const [passphraseConfirmation, setPassphraseConfirmation] = useState("");
  const [pendingPackageLocation, setPendingPackageLocation] = useState<
    string | null
  >(
    status.phase === "backup_confirmation_required"
      ? (defaultIdentity?.package_path ?? null)
      : null,
  );
  const [busy, setBusy] = useState(false);
  const [creationConfirmation, setCreationConfirmation] = useState(false);
  const existingIdentityTab = useRef<HTMLButtonElement>(null);
  const identityOperationInFlight = useRef(false);
  const identityRequestGeneration = useRef(0);
  const identityGateMounted = useRef(true);
  const [error, setError] = useState<string | null>(null);
  const [initializationRecovery, setInitializationRecovery] = useState<Readonly<{
    code: string;
    accountName: string;
  }> | null>(null);
  useEffect(() => {
    identityGateMounted.current = true;
    return () => {
      identityGateMounted.current = false;
      identityRequestGeneration.current += 1;
    };
  }, []);

  const isCurrentIdentityRequest = (generation: number) =>
    identityGateMounted.current &&
    identityRequestGeneration.current === generation;

  async function refreshAfterInitializationFailure(
    code: string,
    attemptedAccount: string,
    generation: number,
  ) {
    const recovery = await recoverInitialization(code, () =>
      isCurrentIdentityRequest(generation),
    );
    if (
      !isCurrentIdentityRequest(generation) ||
      recovery.status === "obsolete"
    )
      return;
    const recoveredAccount =
      recovery.status === "ready"
        ? recoveredIdentityAccount(recovery.identity, attemptedAccount)
        : null;
    setPassphrase("");
    setPassphraseConfirmation("");
    setInitializationRecovery(
      recoveredAccount === null ? { code, accountName: attemptedAccount } : null,
    );
    setError(
      authErrorMessage(code) +
        (recoveredAccount === null ? "；本机身份列表暂时无法读取" : ""),
    );
    if (recoveredAccount !== null) {
      setMode("login");
      setAccountName(recoveredAccount);
      setPackagePath("");
      setPendingPackageLocation(null);
    }
  }

  async function choosePackage() {
    if (identityOperationInFlight.current || initializationRecovery !== null) return;
    const selected = await selectFormalPackage();
    if (selected !== null) {
      setPackagePath(selected);
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!creationConfirmation) void submitIdentity(false);
  }

  async function submitIdentity(confirmedCreation: boolean) {
    if (
      identityOperationInFlight.current ||
      busy ||
      disabled ||
      initializationRecovery !== null
    ) {
      return;
    }
    if (mode === "register" && registrationMode === "new_identity") {
      const mismatch = registrationPassphraseError(passphrase, passphraseConfirmation);
      if (mismatch !== null) {
        setError(mismatch);
        return;
      }
      if (!confirmedCreation) {
        setError(null);
        setCreationConfirmation(true);
        return;
      }
    } else if (confirmedCreation) {
      return;
    }
    identityOperationInFlight.current = true;
    const generation = ++identityRequestGeneration.current;
    setBusy(true);
    setError(null);
    try {
      await nextBrowserPaint();
      let result: IdentityAuthResult;
      if (mode === "login") {
        result = await loginIdentity({
          account_name: accountName,
          passphrase,
        });
      } else if (registrationMode === "new_identity") {
        result = await createIdentity({
          account_name: accountName,
          display_name: displayName,
          device_name: deviceName,
          passphrase,
        });
      } else {
        result = await importIdentity({
          source_package_path: packagePath,
          account_name: accountName,
          device_name: deviceName,
          passphrase,
        });
      }
      if (!isCurrentIdentityRequest(generation)) return;
      setPassphrase("");
      setPassphraseConfirmation("");
      if (result.status.phase === "backup_confirmation_required") {
        setPendingPackageLocation(
          result.package_location ??
            result.status.default_identity?.package_path ??
            null,
        );
      } else {
        onAuthenticated(result.status);
      }
    } catch (cause) {
      if (!isCurrentIdentityRequest(generation)) return;
      setPassphrase("");
      setPassphraseConfirmation("");
      if (
        cause instanceof DesktopRuntimeError &&
        isIdentityInitializationFailure(cause.code)
      ) {
        setInitializationRecovery({ code: cause.code, accountName });
        await refreshAfterInitializationFailure(cause.code, accountName, generation);
        return;
      }
      setError(
        cause instanceof DesktopRuntimeError
          ? authErrorMessage(cause.code)
          : "身份操作失败",
      );
    } finally {
      if (isCurrentIdentityRequest(generation)) {
        identityOperationInFlight.current = false;
        setBusy(false);
      }
    }
  }

  async function retryInitializationRecovery() {
    if (identityOperationInFlight.current || busy || disabled || initializationRecovery === null)
      return;
    identityOperationInFlight.current = true;
    const generation = ++identityRequestGeneration.current;
    setBusy(true);
    try {
      await refreshAfterInitializationFailure(
        initializationRecovery.code,
        initializationRecovery.accountName,
        generation,
      );
    } finally {
      if (isCurrentIdentityRequest(generation)) {
        identityOperationInFlight.current = false;
        setBusy(false);
      }
    }
  }

  function switchMode(nextMode: AuthMode) {
    if (identityOperationInFlight.current || initializationRecovery !== null) return;
    identityRequestGeneration.current += 1;
    setMode(nextMode);
    setPackagePath("");
    setAccountName(
      nextMode === "login" ? (defaultIdentity?.account_name ?? "") : "",
    );
    setDisplayName("");
    setDeviceName(defaultIdentity?.device_name ?? "Windows 设备");
    setPassphrase("");
    setPassphraseConfirmation("");
    setError(null);
  }

  function switchRegistrationMode(nextMode: RegistrationMode) {
    if (identityOperationInFlight.current || initializationRecovery !== null) return;
    identityRequestGeneration.current += 1;
    setRegistrationMode(nextMode);
    setPackagePath("");
    setAccountName("");
    setDisplayName("");
    setPassphrase("");
    setPassphraseConfirmation("");
    setError(null);
  }

  async function acknowledgeBackup() {
    if (identityOperationInFlight.current || busy || disabled) return;
    identityOperationInFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await nextBrowserPaint();
      const result = await confirmBackup();
      onAuthenticated(result.status);
    } catch (cause) {
      setError(
        cause instanceof DesktopRuntimeError
          ? authErrorMessage(cause.code)
          : "身份包保存确认失败",
      );
    } finally {
      identityOperationInFlight.current = false;
      setBusy(false);
    }
  }

  if (
    status.phase === "backup_confirmation_required" ||
    pendingPackageLocation !== null
  ) {
    return (
      <section
        className="identity-gate identity-gate--backup"
        aria-label="身份凭证保存确认"
      >
        <div className="identity-panel identity-backup-panel">
          <header>
            <h1>请保存你的身份凭证</h1>
          </header>
          <dl>
            <dt>保存位置</dt>
            <dd>{pendingPackageLocation ?? defaultIdentity?.package_path}</dd>
          </dl>
          <details className="identity-backup-guide identity-guide-disclosure">
            <summary id="identity-backup-guide-label">
              <strong>查看保存与换机引导</strong>
            </summary>
            <div
              className="identity-guide-body"
              role="region"
              aria-labelledby="identity-backup-guide-label"
              tabIndex={0}
            >
              <p>以后换手机或电脑，可用这份凭证继续使用同一个易辰身份。</p>
              <ol className="identity-guide-steps">
                <li>
                  <strong>找到凭证。</strong>易辰已将 .yid 文件保存到上方位置。
                </li>
                <li>
                  <strong>另存一份。</strong>放在只有自己能访问、换设备后也找得到的地方。
                </li>
                <li>
                  <strong>在另一台设备使用。</strong>
                  选「引用已有身份」，使用这份凭证、原账号名和密码，不要再次选「新用户」。
                </li>
              </ol>
            </div>
          </details>
          <p className="identity-guide-warning identity-backup-warning">
            <strong>注意：</strong>不要把凭证或密码发给别人。丢了凭证或忘了密码，官方无法找回。
          </p>
          {error === null ? null : (
            <p className="auth-error" role="alert">
              {error}
            </p>
          )}
          <button
            className="primary-action"
            type="button"
            disabled={disabled || busy}
            onClick={() => void acknowledgeBackup()}
            {...effectAttributes("press_feedback")}
          >
            {busy ? "正在载入个人工作区…" : "我已保存，进入易辰"}
          </button>
        </div>
      </section>
    );
  }

  return (
    <section
      className={`identity-gate identity-gate--credentials${mode === "register" ? " identity-gate--registration" : ""}`}
      aria-label="身份确认"
    >
      <div className="identity-panel">
        <div className="identity-brand-mark" aria-hidden="true">
          <img src="/brand/celestial-mark.png" alt="" />
        </div>
        {firstRegistration ? (
          <header className="identity-first-run-heading">
            <h1>首次建立易辰身份</h1>
          </header>
        ) : (
          <nav className="auth-tabs" aria-label="身份方式">
            <button
              type="button"
              aria-pressed={mode === "login"}
              disabled={disabled || busy || initializationRecovery !== null}
              onClick={() => switchMode("login")}
              {...effectAttributes("press_feedback")}
            >
              登录
            </button>
            <button
              type="button"
              aria-pressed={mode === "register"}
              disabled={disabled || busy || initializationRecovery !== null}
              onClick={() => switchMode("register")}
              {...effectAttributes("press_feedback")}
            >
              注册身份
            </button>
          </nav>
        )}
        {mode === "register" ? (
          <nav className="registration-tabs" aria-label="注册方式">
            <button
              type="button"
              aria-pressed={registrationMode === "new_identity"}
              disabled={disabled || busy || initializationRecovery !== null}
              onClick={() => switchRegistrationMode("new_identity")}
              {...effectAttributes("press_feedback")}
            >
              新用户
            </button>
            <button
              ref={existingIdentityTab}
              type="button"
              aria-pressed={registrationMode === "existing_identity"}
              disabled={disabled || busy || initializationRecovery !== null}
              onClick={() => switchRegistrationMode("existing_identity")}
              {...effectAttributes("press_feedback")}
            >
              引用已有身份
            </button>
          </nav>
        ) : null}
        <form
          className={mode === "register" ? "identity-registration-form" : undefined}
          data-registration-mode={mode === "register" ? registrationMode : undefined}
          onSubmit={submit}
        >
          {mode === "register" ? (
            <div className="identity-registration-guide">
              <p className="identity-registration-hint">
                已有身份？请选<strong>「引用已有身份」</strong>。
              </p>
              <details className="identity-guide-disclosure">
                <summary id="identity-registration-guide-label">
                  <strong>跨设备使用引导</strong>
                </summary>
                <div
                  className="identity-guide-body"
                  role="region"
                  aria-labelledby="identity-registration-guide-label"
                  tabIndex={0}
                >
                  <p>
                    同一个人请用<strong>同一份身份凭证</strong>，这样易辰才能认出是你。
                    从未注册过易辰，才需要选「新用户」。
                  </p>
                  <ol className="identity-guide-steps">
                    <li>
                      <strong>带上原凭证。</strong>
                      把之前保存的 .yid 文件从电脑复制到手机，也可以从手机复制到电脑。
                    </li>
                    <li>
                      <strong>在新设备选「引用已有身份」。</strong>点「选择导入源」，选中这份文件。
                    </li>
                    <li>
                      <strong>填写原账号名和原密码，</strong>并给这台设备取名，再点「引用身份并注册设备」。
                    </li>
                  </ol>
                  <p className="identity-guide-warning">
                    <strong>注意：</strong>同名新注册也是另一个身份。引用凭证不会自动同步聊天和文件；两台设备首次互联仍需本人确认。
                  </p>
                </div>
              </details>
            </div>
          ) : (
            <p className="identity-login-hint">
              本机已有这个身份，直接登录即可。只在另一台设备用过？请到「注册身份」选择<strong>「引用已有身份」</strong>，不用重新注册。
            </p>
          )}
          <div className="auth-form-field">
            <label htmlFor="identity-account-name">账号名</label>
            {mode === "login" ? (
              <select
                id="identity-account-name"
                value={accountName}
                disabled={disabled || busy || initializationRecovery !== null}
                required
                autoComplete="username"
                onChange={(event) => setAccountName(event.target.value)}
              >
                {localIdentities.map((identity) => (
                  <option
                    key={identity.person_id}
                    value={identity.account_name}
                  >
                    {identity.account_name} · {identity.display_name}
                  </option>
                ))}
              </select>
            ) : (
              <input
                id="identity-account-name"
                value={accountName}
                disabled={disabled || busy || initializationRecovery !== null}
                maxLength={64}
                required
                autoComplete="username"
                onChange={(event) => setAccountName(event.target.value)}
              />
            )}
          </div>
          {mode === "register" && registrationMode === "new_identity" ? (
            <label>
              显示名
              <input
                value={displayName}
                disabled={disabled || busy || initializationRecovery !== null}
                maxLength={128}
                required
                autoComplete="name"
                onChange={(event) => setDisplayName(event.target.value)}
              />
            </label>
          ) : null}
          {mode === "register" ? (
            <label className="auth-device-field">
              设备名称
              <input
                value={deviceName}
                disabled={disabled || busy || initializationRecovery !== null}
                maxLength={128}
                required
                onChange={(event) => setDeviceName(event.target.value)}
              />
            </label>
          ) : null}
          {mode === "register" && registrationMode === "existing_identity" ? (
            <label className="auth-package-field">
              待引用的正式身份包
              <span className="path-control">
                <input value={packagePath} readOnly required />
                <button
                  type="button"
                  onClick={() => void choosePackage()}
                  disabled={disabled || busy || initializationRecovery !== null}
                  {...effectAttributes("press_feedback")}
                >
                  选择导入源
                </button>
              </span>
              <small>
                请选择本人之前保存的 .yid 文件。
              </small>
            </label>
          ) : null}
          <label className="auth-passphrase-field">
            个人密码
            <input
              type="password"
              value={passphrase}
              disabled={disabled || busy || initializationRecovery !== null}
              required
              autoComplete={
                mode === "register" && registrationMode === "new_identity"
                  ? "new-password"
                  : "current-password"
              }
              onChange={(event) => setPassphrase(event.target.value)}
            />
          </label>
          {mode === "register" && registrationMode === "new_identity" ? (
            <label htmlFor="identity-passphrase-confirmation">
              再次输入个人密码
              <input
                id="identity-passphrase-confirmation"
                type="password"
                value={passphraseConfirmation}
                disabled={disabled || busy || initializationRecovery !== null}
                required
                autoComplete="new-password"
                onChange={(event) => setPassphraseConfirmation(event.target.value)}
              />
            </label>
          ) : null}
          {error === null ? null : (
            <p className="auth-error" role="alert">
              {error}
            </p>
          )}
          {initializationRecovery === null ? (
            <button
              className="primary-action"
              type="submit"
              disabled={disabled || busy}
              {...effectAttributes("press_feedback")}
            >
              {busy
                ? "处理中"
                : mode === "login"
                  ? "登录"
                  : registrationMode === "new_identity"
                    ? "创建新身份"
                    : "引用身份并注册设备"}
            </button>
          ) : (
            <button
              className="primary-action"
              type="button"
              title="重新读取本机身份列表"
              disabled={disabled || busy}
              onClick={() => void retryInitializationRecovery()}
              {...effectAttributes("press_feedback")}
            >
              <RefreshCw size={18} aria-hidden="true" />
              {busy ? "正在读取本机身份" : "重新读取本机身份"}
            </button>
          )}
        </form>
      </div>
      {creationConfirmation && mode === "register" && registrationMode === "new_identity" ? (
        <CreateIdentityConfirmation
          onCancel={() => setCreationConfirmation(false)}
          onUseExisting={() => {
            setCreationConfirmation(false);
            switchRegistrationMode("existing_identity");
            existingIdentityTab.current?.focus();
          }}
          onConfirm={() => {
            setCreationConfirmation(false);
            void submitIdentity(true);
          }}
        />
      ) : null}
    </section>
  );
}

function nextBrowserPaint(): Promise<void> {
  return new Promise((resolve) =>
    window.requestAnimationFrame(() => resolve()),
  );
}
