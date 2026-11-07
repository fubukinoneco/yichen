import { CheckCircle2, FolderOpen, LoaderCircle, RefreshCw, RotateCcw, ShieldCheck } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { formatReleaseVersion } from "../../core/release-version.js";
import { maintenanceErrorMessage, versionMaintenance, type MaintenanceOperation,
  type MaintenanceStatus, type ReleaseSummary } from "../../platform/version-maintenance-runtime.js";
import "./version-maintenance.css";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";

export function VersionMaintenanceSettings({ onPrepareExit }: Readonly<{ onPrepareExit: () => Promise<void> }>) {
  const [status, setStatus] = useState<MaintenanceStatus | null>(null);
  const [candidate, setCandidate] = useState<Readonly<{ root: string; release: ReleaseSummary }> | null>(null);
  const [busy, setBusy] = useState<MaintenanceOperation | null>("status");
  const [error, setError] = useState<Readonly<{ message: string; code: string | null }> | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [accepted, setAccepted] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const inFlight = useRef(true);

  useEffect(() => {
    let active = true;
    void versionMaintenance<MaintenanceStatus>("status").then((next) => { if (active) setStatus(next); })
      .catch((cause: unknown) => { if (active) setError({ message: maintenanceErrorMessage(cause), code: settingsDiagnosticCode(cause) }); })
      .finally(() => { if (active) { inFlight.current = false; setBusy(null); } });
    return () => { active = false; };
  }, []);

  async function run(operation: MaintenanceOperation) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(operation); setError(null); setNotice(null);
    try {
      if (operation === "status") {
        setStatus(await versionMaintenance<MaintenanceStatus>("status"));
        return;
      }
      const result = await versionMaintenance<Readonly<{ release?: ReleaseSummary; cancelled?: boolean }>>(operation);
      if (result.cancelled) return;
      if (operation === "prepare" || operation === "rollback") {
        setWaiting(true);
        setNotice("更新助手正在等待正常退出。取消退出时，助手不会替换程序或数据。");
        await onPrepareExit();
      } else {
        const next = await versionMaintenance<MaintenanceStatus>("status");
        setStatus(next);
        if (operation === "select_package" || operation === "select_backup") setAccepted(false);
        if (operation === "select_package" && result.release && next.candidate_root) {
          setCandidate({ root: next.candidate_root, release: result.release });
        }
        if (operation === "validate") setNotice("正常身份登录和关键数据读取已验证，冷备份仍保留。 ");
      }
    } catch (cause: unknown) { setError({ message: maintenanceErrorMessage(cause), code: settingsDiagnosticCode(cause) }); }
    finally { inFlight.current = false; setBusy(null); }
  }

  const pending = status?.pending;
  const selected = Boolean(status?.candidate_root && status.backup_root);
  const selectedRelease = candidate?.root === status?.candidate_root ? candidate?.release : null;
  return <div className="settings-framework-section version-maintenance" aria-busy={busy !== null}>
    <header className="framework-settings-page-header">
      <div><h2>版本维护</h2><p>本机程序、数据备份与更新确认</p></div>
      <button type="button" className="maintenance-icon" title="刷新版本与更新状态" aria-label="刷新版本与更新状态"
        disabled={busy !== null} onClick={() => void run("status")}><RefreshCw size={17} /></button>
    </header>
    {busy !== null ? <p className="maintenance-progress" role="status"><LoaderCircle size={16} aria-hidden="true" />
      {busy === "status" ? "正在读取版本状态" : busy === "select_package" || busy === "select_backup" ? "正在等待目录选择" : "正在处理，请保留当前页面"}
      {status === null ? "" : "；已读取的信息保留显示。"}
    </p> : null}
    {error ? <div className="maintenance-error" role="alert"><strong>{error.message}</strong>
      <p>此次操作尚未确认完成。保留当前选择与备份，请先刷新状态核对，不要重复开始更新。</p>
      <SettingsDiagnostic code={error.code} />
    </div> : null}
    {notice ? <p className="maintenance-notice" role="status">{notice}</p> : null}
    <section className="maintenance-section" aria-label="当前安装">
      <h3>当前安装</h3>
      <dl className="maintenance-facts">
        <div><dt>当前版本</dt><dd>{status?.release ? formatReleaseVersion(status.release.version) : status === null ? "尚未读取" : "未识别版本"}</dd></div>
        <div><dt>构建</dt><dd>{status?.release?.build_id?.slice(0, 16) ?? (status === null ? "尚未读取" : "旧版未声明")}</dd></div>
        <div><dt>程序目录</dt><dd>{status?.program_root ?? "尚未读取"}</dd></div>
        <div><dt>数据目录</dt><dd>{status?.data_root ?? "尚未读取"}</dd></div>
      </dl>
    </section>
    {pending ? <section className="maintenance-pending" aria-label="待确认更新">
      <h3>更新待确认</h3>
      <dl className="maintenance-facts"><div><dt>阶段</dt><dd>{pending.phase}</dd></div>
        <div><dt>备份目录</dt><dd>{pending.request.backup_root}</dd></div></dl>
      {pending.error_code ? <div className="maintenance-error" role="alert"><p>{maintenanceErrorMessage(pending.error_code)}</p><SettingsDiagnostic code={pending.error_code} /></div> : null}
      <div className="maintenance-actions">
        <button type="button" disabled={busy !== null || waiting || pending.phase !== "awaiting_owner_validation"}
          onClick={() => void run("validate")}><ShieldCheck size={17} />验证关键数据</button>
        <button type="button" className="maintenance-danger" disabled={busy !== null || waiting}
          onClick={() => void run("rollback")}><RotateCcw size={17} />退出并完整回退</button>
      </div>
    </section> : <section className="maintenance-section" aria-label="准备本地更新">
      <h3>准备本地更新</h3>
      <div className="maintenance-source-row"><div><strong>完整本地更新包</strong>
        <span>{status?.candidate_root ?? "尚未选择"}</span>
        {selectedRelease ? <small>{formatReleaseVersion(selectedRelease.version)} · 构建 {selectedRelease.build_id?.slice(0, 16)}</small> : null}</div>
        <button type="button" title="选择完整本地更新包" disabled={status === null || busy !== null || waiting}
          onClick={() => void run("select_package")}><FolderOpen size={17} />选择目录</button></div>
      <div className="maintenance-source-row"><div><strong>冷备份存放目录</strong><span>{status?.backup_root ?? "尚未选择"}</span></div>
        <button type="button" title="选择独立的备份目录" disabled={status === null || busy !== null || waiting}
          onClick={() => void run("select_backup")}><FolderOpen size={17} />选择目录</button></div>
      {selectedRelease?.model_assets === "not-staged" ? <p className="maintenance-notice">该更新包未携带内置模型。旧程序内的发布模型会随旧程序冷备保留，不会混入新版；自选外部模型文件不在替换范围。</p> : null}
      <label className="maintenance-confirm"><input type="checkbox" checked={accepted} disabled={status === null || busy !== null || waiting}
        onChange={(event) => setAccepted(event.target.checked)} /><span>确认先正常停机，再完整备份旧程序和数据。目录回退不能撤销已发送消息或外部文件改动。</span></label>
      <div className="maintenance-actions"><button type="button" className="maintenance-primary" disabled={!selected || !accepted || busy !== null || waiting || error !== null}
        onClick={() => void run("prepare")}><CheckCircle2 size={17} />准备更新并正常退出</button></div>
    </section>}
  </div>;
}
