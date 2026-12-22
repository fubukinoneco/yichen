import { isTauri } from "@tauri-apps/api/core";
import { ArrowDownToLine, ExternalLink, Globe, LoaderCircle, Wrench } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { desktopUpdateRuntime, type AvailableUpdate, type DesktopUpdateCheck } from "../../platform/desktop-update-runtime.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsGroup } from "./shared/settings-primitives.js";
import { UpgradeBackups, type UpgradeBackupRuntime } from "./upgrade-backups.js";

type Runtime = Pick<typeof desktopUpdateRuntime, "check" | "checkRepair" | "authorize" | "authorizationStatus" | "openAuthorizationPage">
  & Partial<UpgradeBackupRuntime>;
type CheckOperation = "check" | "check_repair";
type CheckState =
  | { status: "pending"; operation: CheckOperation; startedAt: number }
  | { status: "checked"; operation: CheckOperation; result: DesktopUpdateCheck }
  | { status: "failed"; code: string | null };

// A check belongs to the current settings session, not to one mounting of its page.
export function useUpdateCheck(scope: string | null, runtime: Pick<Runtime, "check" | "checkRepair"> = desktopUpdateRuntime) {
  const session = useMemo(() => ({ scope, runtime, live: false, request: null as symbol | null }), [scope, runtime]);
  const [snapshot, setSnapshot] = useState<{ session: typeof session; state: CheckState } | null>(null);
  useLayoutEffect(() => {
    session.live = true;
    return () => { session.live = false; session.request = null; };
  }, [session]);

  const discard = useCallback(() => {
    if (!session.live) return;
    session.request = null;
    setSnapshot((previous) => previous?.session === session ? null : previous);
  }, [session]);

  const run = useCallback(async (operation: CheckOperation) => {
    if (session.scope === null || !session.live || session.request !== null) return;
    const request = Symbol();
    session.request = request;
    setSnapshot({ session, state: { status: "pending", operation, startedAt: performance.now() } });
    try {
      const result = await (operation === "check" ? session.runtime.check() : session.runtime.checkRepair());
      if (session.request === request) setSnapshot({ session, state: { status: "checked", operation, result } });
    } catch (error) {
      if (session.request === request) setSnapshot({ session, state: { status: "failed", code: settingsDiagnosticCode(error) } });
    } finally {
      if (session.request === request) session.request = null;
    }
  }, [session]);

  return { state: snapshot?.session === session ? snapshot.state : null, discard, run };
}

function CheckProgress({ operation, startedAt }: { operation: CheckOperation; startedAt: number }) {
  const [elapsed, setElapsed] = useState(() => Math.floor((performance.now() - startedAt) / 1000));
  useEffect(() => {
    const refresh = () => setElapsed(Math.floor((performance.now() - startedAt) / 1000));
    refresh();
    const timer = setInterval(refresh, 1000);
    return () => clearInterval(timer);
  }, [startedAt]);
  return <p className="settings-status update-check-progress">
    <LoaderCircle className="spin" size={16} aria-hidden="true" />
    <span role="status">{operation === "check" ? "正在检查当前版本可以怎样升级…" : "正在检查能否修复当前版本…"}</span>
    <span role="timer">已用 {elapsed} 秒</span>
  </p>;
}

function needsAuthorization(code: string | null) {
  return code === "maintenance.github.authorization_required" || code === "maintenance.github.authorization_expired"
    || code === "maintenance.github.authorization_failed" || code === "maintenance.github.access_denied_reauthorize"
    || code === "maintenance.github.refresh_result_unknown_reauthorize" || code === "maintenance.github.credential_save_failed_reauthorize";
}

function networkFailure(code: string | null) {
  if (code === "maintenance.network.response_timeout" || code === "maintenance.download.read_failed")
    return "已连接到发行服务，但未能读完响应。请检查网络或代理设置。";
  if (code === "maintenance.network.system_proxy_unavailable") return "无法使用系统代理，未自动改为直连。请在网络设置中选择手动代理或直连。";
  if (code === "maintenance.network.proxy_invalid") return "当前代理地址不受支持。请在网络设置中选择并保存连接方式。";
  if (code === "maintenance.network.preference_unavailable") return "无法读取本机网络设置。请确认设置可以正常读取后重试。";
  if (code === "maintenance.network.request_timeout" || code === "maintenance.download.connection_timeout"
    || code === "maintenance.download.asset_metadata_timeout") return "等待发行服务响应超时，请检查网络或代理设置。";
  if (code?.startsWith("maintenance.network.") || code === "maintenance.github.api_network_failed"
    || code === "maintenance.github.authorization_network_failed" || code === "maintenance.download.network_failed")
    return "无法通过当前网络连接发行服务，请检查网络或代理设置。";
  return null;
}

function failureText(code: string | null) {
  if (code === "maintenance.update.sealed_installation_required" || code === "maintenance.managed.sealed_release_required") return "当前测试版不支持在线升级。请在已安装的发行版中检查更新。";
  if (needsAuthorization(code)) return "访问发行仓库需要重新确认 GitHub 授权。";
  if (code === "maintenance.download.rate_limited_retry_manually") return "发行服务暂时限制了请求频率，请稍后再试。";
  if (code === "maintenance.update.source_not_supported") return "暂时找不到适合当前安装版本的在线更新。";
  if (code === "maintenance.update.release_history_timeout") return "查找中间版本时超时，请重新检查。";
  if (code === "maintenance.update.release_history_limit") return "未能查找完整发行记录，请联系发布方确认适用的中间版本。";
  if (code === "maintenance.update.release_history_changed" || code === "maintenance.update.release_history_invalid") return "发行记录暂时无法确认，请稍后重新检查。";
  if (code === "maintenance.update.delta_metadata_incomplete") return "发行方的差分清单不完整，不能开始安装。";
  if (code === "maintenance.update.signed_note_missing") return "暂时无法验证在线更新（缺少签名升级清单）。请稍后重试，或使用对应版本的完整安装包。";
  if (code === "maintenance.update.signature_missing") return "升级清单缺少签名文件，无法验证此版本。请稍后重试，或使用对应版本的完整安装包。";
  if (code === "maintenance.owner_migration_requires_supported_validator" || code === "maintenance.startup_protocol_transition_not_approved") return "本机更新器无法验证这次数据迁移，请使用发行方指定的中间版本或安装包。";
  if (code === "maintenance.update.offer_changed") return "发行版或本机版本已变化，请重新检查。";
  if (code === "maintenance.update.delta_not_published") return "此版本未提供在线差分文件，请使用对应版本的安装包。";
  if (code === "maintenance.update.release_not_configured") return "此安装未配置在线发行源，请使用对应版本的安装包。";
  if (code === "maintenance.repair.exact_installed_release_required") return "发行清单和当前安装的版本不匹配，未开始修复。";
  if (code === "maintenance.repair.use_same_build_installer") return "本机缺少可验证的修复程序，请使用安装当前版本时的同一套完整安装包修复。";
  if (code === "maintenance.managed.operation_busy") return "已有维护操作正在处理。";
  return "本次操作未完成，未开始安装。";
}

type Props = Readonly<{
  personId: string | null;
  onBegin?: (offer: AvailableUpdate) => void;
  onNetwork?: () => void;
  runtime?: Runtime;
  check?: ReturnType<typeof useUpdateCheck>;
}>;

export function UpdateSettings(props: Props) {
  const { personId, runtime = desktopUpdateRuntime } = props;
  const enabled = personId !== null && (runtime !== desktopUpdateRuntime || isTauri());
  return props.check === undefined
    ? <StandaloneUpdateSettings key={personId} {...props} enabled={enabled} runtime={runtime} />
    : <UpdateSettingsPage key={personId} {...props} enabled={enabled} runtime={runtime} check={props.check} />;
}

type PageProps = Omit<Props, "check" | "runtime"> & {
  enabled: boolean;
  runtime: Runtime;
};

function StandaloneUpdateSettings(props: PageProps) {
  const check = useUpdateCheck(props.enabled ? props.personId : null, props.runtime);
  return <UpdateSettingsPage {...props} check={check} />;
}

function UpdateSettingsPage({ enabled, onBegin, onNetwork, runtime, check }: PageProps &
  { check: ReturnType<typeof useUpdateCheck> }) {
  const [authorizing, setAuthorizing] = useState(false);
  const [removingBackup, setRemovingBackup] = useState(false);
  const [authorizationFailure, setAuthorizationFailure] = useState<{ code: string | null } | null>(null);
  const [activeAuthorization, setActiveAuthorization] = useState(false);
  const [authorizationObserved, setAuthorizationObserved] = useState(false);
  const [authorizationStale, setAuthorizationStale] = useState(false);
  const [deviceCode, setDeviceCode] = useState<string | null>(null);
  const [authorized, setAuthorized] = useState(false);
  const mounted = useRef(false);
  const authorizationRequest = useRef(false);
  const browserRequest = useRef(0);
  const { state, discard } = check;
  const pending = state?.status === "pending" ? state : null;
  const waitingForAuthorization = enabled && !authorizationObserved && state?.status === "checked"
    && state.result.release.status === "available";
  const checked = enabled && !activeAuthorization && !waitingForAuthorization && state?.status === "checked" ? state : null;
  const failure = authorizationFailure ?? (state?.status === "failed" ? state : null);
  const busy = authorizing ? "authorize" : pending?.operation ?? null;

  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let polling = busy === "authorize" || activeAuthorization || waitingForAuthorization;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function read() {
      try {
        const status = await runtime.authorizationStatus();
        if (!active || !mounted.current) return;
        polling = status.active || busy === "authorize";
        if (status.active) discard();
        setAuthorizationObserved(true);
        setAuthorizationStale(false);
        setActiveAuthorization(status.active);
        setDeviceCode(status.device_code);
        if (polling) timer = setTimeout(() => void read(), 800);
      } catch {
        if (active && mounted.current && polling) {
          setAuthorizationStale(true);
          setDeviceCode(null);
          timer = setTimeout(() => void read(), 1600);
        }
      }
    }
    void read();
    return () => { active = false; if (timer !== undefined) clearTimeout(timer); };
  }, [enabled, runtime, busy, activeAuthorization, waitingForAuthorization, discard]);

  async function run(operation: CheckOperation | "authorize") {
    if (!enabled || removingBackup || busy !== null || authorizationRequest.current || activeAuthorization || waitingForAuthorization) return;
    browserRequest.current++;
    setAuthorizationFailure(null);
    setAuthorized(false);
    if (operation !== "authorize") {
      await check.run(operation);
      return;
    }
    discard();
    authorizationRequest.current = true;
    setAuthorizing(true);
    try {
      await runtime.authorize();
      if (mounted.current) setAuthorized(true);
    } catch (error) {
      if (mounted.current) setAuthorizationFailure({ code: settingsDiagnosticCode(error) });
    } finally {
      browserRequest.current++;
      authorizationRequest.current = false;
      if (mounted.current) setAuthorizing(false);
    }
  }

  async function openAuthorizationPage() {
    const request = ++browserRequest.current;
    try {
      await runtime.openAuthorizationPage();
    } catch (error) {
      if (mounted.current && request === browserRequest.current) setAuthorizationFailure({ code: settingsDiagnosticCode(error) });
    }
  }

  const offer = checked?.result.release.status === "available" ? checked.result.release : null;
  const disabled = !enabled || removingBackup || busy !== null || activeAuthorization || waitingForAuthorization;
  const reviewUpgrade = offer !== null && checked?.operation === "check" && onBegin !== undefined;
  const reviewRepair = offer !== null && checked?.operation === "check_repair" && onBegin !== undefined;
  function begin(target: AvailableUpdate) {
    discard();
    onBegin?.(target);
  }
  const showAuthorization = activeAuthorization || busy === "authorize" || needsAuthorization(failure?.code ?? null);
  const networkError = networkFailure(failure?.code ?? null);
  return <div aria-busy={busy !== null || waitingForAuthorization || removingBackup} data-settings-pending={removingBackup}>
    <SettingsGroup title="更新与修复" actions={<div className="settings-actions">
      <button type="button" className="settings-button settings-button--primary" disabled={disabled}
        onClick={() => reviewUpgrade ? begin(offer) : void run("check")}><ArrowDownToLine size={16} aria-hidden="true" />{reviewUpgrade ? "退出并打开升级窗口" : "检查升级"}</button>
      <button type="button" className="settings-button" disabled={disabled}
        onClick={() => reviewRepair ? begin({ ...offer, repair_current: true }) : void run("check_repair")}><Wrench size={16} aria-hidden="true" />{reviewRepair ? "退出并打开修复窗口" : "检查能否修复当前版本"}</button>
    </div>}>
      {checked ? <p className="settings-status">当前版本：{checked.result.installed_version}</p> : null}
      {!enabled ? <p className="settings-status">请在本机登录后使用更新与修复。</p> : null}
      {pending === null ? null : <CheckProgress operation={pending.operation} startedAt={pending.startedAt} />}
      {checked?.result.release.status === "current" ? <p className="settings-status" role="status">没有可用的新版本。</p> : null}
      {checked?.result.release.status === "no_signed_successor" ? <p className="settings-status" role="status">
        本机版本比公开版本新，暂时没有可用的签名升级包。</p> : null}
      {checked?.result.release.status === "local_repair_only" ? <p className="settings-status" role="status">
        暂不支持在线修复。请使用安装当前版本时的同一套完整安装包，选择「修复此版本」。如果更新曾中断，请先确认更新结果。</p> : null}
      {failure ? <div role="alert" className="settings-status" data-tone="error">
        <p>{networkError ?? failureText(failure.code)}</p><SettingsDiagnostic code={failure.code} />
        {networkError && onNetwork ? <button type="button" className="settings-button" onClick={onNetwork}>
          <Globe size={16} aria-hidden="true" />网络设置</button> : null}
      </div> : null}
      {authorized ? <p className="settings-status" role="status">GitHub 授权完成。</p> : null}
      {waitingForAuthorization && !authorizationStale ? <p className="settings-status" role="status">正在读取授权状态。</p> : null}
      {(showAuthorization || waitingForAuthorization) && authorizationStale ? <p className="settings-status" role="status">暂时无法读取授权状态，正在重试。</p>
        : showAuthorization ? <div className="settings-actions">
        {deviceCode === null ? <button type="button" className="settings-button" disabled={!enabled || removingBackup || busy !== null || activeAuthorization}
          onClick={() => void run("authorize")}>{busy === "authorize" || activeAuthorization ? "正在获取授权码" : "授权 GitHub"}</button> : <>
          <span>设备授权码 <code>{deviceCode}</code></span>
          <button type="button" className="settings-button" onClick={() => void openAuthorizationPage()}><ExternalLink size={16} aria-hidden="true" />打开 GitHub 授权页</button>
        </>}
      </div> : null}
    </SettingsGroup>
    {offer === null ? null : <SettingsGroup title={`${checked?.operation === "check_repair" ? "当前版本" : "本次升级目标"} ${offer.version}`}>
      <p className="settings-status" role="status">{checked?.operation === "check_repair"
        ? "签名清单已核对。退出后会检查程序文件，需要修复时再确认。"
        : offer.download_bytes === null ? "签名清单已核对。将在独立窗口确认升级。"
        : `签名清单已核对。预计下载 ${new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 }).format(offer.download_bytes / 1024 ** 2)} MiB。将在独立窗口确认升级。`}</p>
      <p className="settings-status" style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{offer.notice}</p>
      {offer.known_risks.length === 0 ? null : <ul>{offer.known_risks.map((risk, index) => <li key={index}>{risk}</li>)}</ul>}
    </SettingsGroup>}
    {enabled && runtime.listBackups && runtime.deleteBackup
      ? <UpgradeBackups listBackups={runtime.listBackups} deleteBackup={runtime.deleteBackup}
          blocked={disabled} onRemoving={setRemovingBackup} />
      : null}
  </div>;
}
