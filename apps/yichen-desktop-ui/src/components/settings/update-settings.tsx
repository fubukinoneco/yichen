import { isTauri } from "@tauri-apps/api/core";
import { ArrowDownToLine, ExternalLink, LoaderCircle, Wrench } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { desktopUpdateRuntime, type AvailableUpdate, type DesktopUpdateCheck } from "../../platform/desktop-update-runtime.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsGroup } from "./shared/settings-primitives.js";

type Runtime = Pick<typeof desktopUpdateRuntime, "check" | "checkRepair" | "authorize" | "authorizationStatus" | "openAuthorizationPage">;
type CheckOperation = "check" | "check_repair";

function failureText(code: string | null) {
  if (code === "maintenance.update.sealed_installation_required" || code === "maintenance.managed.sealed_release_required") return "此快测版未封存，不能在线升级。请使用已安装的发行版。";
  if (code?.startsWith("maintenance.github.authorization") || code === "maintenance.github.refresh_result_unknown_reauthorize") return "访问私有发行仓库需要 GitHub 授权。";
  if (code === "maintenance.update.source_not_supported") return "未找到适用于本机构建的升级路径。";
  if (code === "maintenance.update.release_history_timeout") return "查找中间版本时超时，请重新检查。";
  if (code === "maintenance.update.release_history_limit") return "未能查找完整发行记录，请联系发布方确认适用的中间版本。";
  if (code === "maintenance.update.release_history_changed" || code === "maintenance.update.release_history_invalid") return "发行记录暂时无法确认，请稍后重新检查。";
  if (code === "maintenance.update.delta_metadata_incomplete") return "发行方的差分清单不完整，不能开始安装。";
  if (code === "maintenance.owner_migration_requires_supported_validator" || code === "maintenance.startup_protocol_transition_not_approved") return "本机更新器无法验证这次数据迁移，请使用发行方指定的中间版本或安装包。";
  if (code === "maintenance.update.offer_changed") return "发行版或本机版本已变化，请重新检查。";
  if (code === "maintenance.update.delta_not_published") return "此版本未提供在线差分文件，请使用对应版本的安装包。";
  if (code === "maintenance.update.release_not_configured") return "此安装未配置在线发行源，请使用对应版本的安装包。";
  if (code === "maintenance.repair.exact_installed_release_required") return "发行清单不匹配当前构建，未开始修复。";
  if (code === "maintenance.repair.use_same_build_installer") return "本机缺少可验证的修复程序，请使用当前构建对应的安装包修复。";
  if (code === "maintenance.managed.operation_busy") return "已有维护操作正在处理。";
  return "本次操作未完成，未开始安装。";
}

export function UpdateSettings({ personId, onBegin, runtime = desktopUpdateRuntime }: Readonly<{
  personId: string | null;
  onBegin?: (offer: AvailableUpdate) => void;
  runtime?: Runtime;
}>) {
  const [checked, setChecked] = useState<{ operation: CheckOperation; result: DesktopUpdateCheck } | null>(null);
  const [busy, setBusy] = useState<CheckOperation | "authorize" | null>(null);
  const [failure, setFailure] = useState<{ code: string | null } | null>(null);
  const [activeAuthorization, setActiveAuthorization] = useState(false);
  const [deviceCode, setDeviceCode] = useState<string | null>(null);
  const [authorized, setAuthorized] = useState(false);
  const active = useRef(false);
  const request = useRef(false);
  const enabled = personId !== null && (runtime !== desktopUpdateRuntime || isTauri());

  useEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function read() {
      try {
        const status = await runtime.authorizationStatus();
        if (!active) return;
        setActiveAuthorization(status.active);
        setDeviceCode(status.device_code);
        if (status.active || busy === "authorize") timer = setTimeout(() => void read(), 800);
      } catch {
        if (active && busy === "authorize") timer = setTimeout(() => void read(), 1600);
      }
    }
    void read();
    return () => { active = false; if (timer !== undefined) clearTimeout(timer); };
  }, [enabled, runtime, busy]);

  async function run(operation: CheckOperation | "authorize") {
    if (!enabled || request.current || activeAuthorization) return;
    request.current = true;
    setBusy(operation); setFailure(null); setAuthorized(false); setChecked(null);
    try {
      if (operation === "authorize") {
        await runtime.authorize();
        if (active.current) setAuthorized(true);
      } else {
        const result = await (operation === "check" ? runtime.check() : runtime.checkRepair());
        if (active.current) setChecked({ operation, result });
      }
    } catch (error) {
      if (active.current) setFailure({ code: settingsDiagnosticCode(error) });
    } finally {
      request.current = false;
      if (active.current) setBusy(null);
    }
  }

  const offer = checked?.result.release.status === "available" ? checked.result.release : null;
  const disabled = !enabled || busy !== null || activeAuthorization;
  const reviewUpgrade = offer !== null && checked?.operation === "check" && onBegin !== undefined;
  const reviewRepair = offer !== null && checked?.operation === "check_repair" && onBegin !== undefined;
  function begin(target: AvailableUpdate) {
    setChecked(null);
    onBegin?.(target);
  }
  const showAuthorization = activeAuthorization || busy === "authorize" ||
    (failure?.code?.startsWith("maintenance.github.") ?? false);
  return <div aria-busy={busy !== null}>
    <SettingsGroup title="版本管理" actions={<div className="settings-actions">
      <button type="button" className="settings-button settings-button--primary" disabled={disabled}
        onClick={() => reviewUpgrade ? begin(offer) : void run("check")}><ArrowDownToLine size={16} aria-hidden="true" />{reviewUpgrade ? "退出并打开升级窗口" : "检查升级"}</button>
      <button type="button" className="settings-button" disabled={disabled}
        onClick={() => reviewRepair ? begin({ ...offer, repair_current: true }) : void run("check_repair")}><Wrench size={16} aria-hidden="true" />{reviewRepair ? "退出并打开修复窗口" : "检查当前版本修复"}</button>
    </div>}>
      {checked ? <p className="settings-status">当前版本：{checked.result.installed_version}</p> : null}
      {!enabled ? <p className="settings-status">版本管理仅对已登录的本机用户开放。</p> : null}
      {busy === "check" || busy === "check_repair" ? <p className="settings-status" role="status"><LoaderCircle size={16} aria-hidden="true" />
        {busy === "check" ? "正在核对可用的升级路径" : "正在核对当前版本的发行清单"}</p> : null}
      {checked?.result.release.status === "current" ? <p className="settings-status" role="status">没有可用的新版本。</p> : null}
      {failure ? <div role="alert" className="settings-status" data-tone="error"><p>{failureText(failure.code)}</p><SettingsDiagnostic code={failure.code} /></div> : null}
      {authorized ? <p className="settings-status" role="status">GitHub 授权完成。</p> : null}
      {showAuthorization ? <div className="settings-actions">
        {deviceCode === null ? <button type="button" className="settings-button" disabled={!enabled || busy !== null || activeAuthorization}
          onClick={() => void run("authorize")}>{busy === "authorize" || activeAuthorization ? "正在获取授权码" : "授权 GitHub"}</button> : <>
          <span>设备授权码 <code>{deviceCode}</code></span>
          <button type="button" className="settings-button" onClick={() => void runtime.openAuthorizationPage().catch((error: unknown) => {
            if (active.current) setFailure({ code: settingsDiagnosticCode(error) });
          })}><ExternalLink size={16} aria-hidden="true" />打开 GitHub 授权页</button>
        </>}
      </div> : null}
    </SettingsGroup>
    {offer === null ? null : <SettingsGroup title={`${checked?.operation === "check_repair" ? "当前版本" : "本次升级目标"} ${offer.version}`}>
      <p className="settings-status" role="status">{checked?.operation === "check_repair"
        ? "签名清单已核对。退出后会检查程序文件，需要修复时再确认。"
        : offer.download_bytes === null ? "签名清单已核对。将在独立窗口确认升级。"
        : `签名清单已核对。预计下载 ${new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 }).format(offer.download_bytes / 1024 ** 2)} MB。将在独立窗口确认升级。`}</p>
      <p className="settings-status" style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{offer.notice}</p>
      {offer.known_risks.length === 0 ? null : <ul>{offer.known_risks.map((risk, index) => <li key={index}>{risk}</li>)}</ul>}
    </SettingsGroup>}
  </div>;
}
