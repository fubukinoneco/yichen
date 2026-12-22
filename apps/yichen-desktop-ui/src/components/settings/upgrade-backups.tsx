import { LoaderCircle, RefreshCw, Trash2 } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { desktopUpdateRuntime, UpgradeBackup, UpgradeBackupCatalog } from "../../platform/desktop-update-runtime.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsGroup } from "./shared/settings-primitives.js";

export type UpgradeBackupRuntime = Pick<typeof desktopUpdateRuntime, "listBackups" | "deleteBackup">;
type Notice = Readonly<{ message: string; error?: boolean; code?: string | null }>;
const protection: Record<UpgradeBackup["protection"], string> = {
  deletable: "过期备份，可核验后删除",
  latest_recovery_point: "最近的恢复点，已保护",
  special_recovery_point: "专项恢复点，已保护",
  retained_warning: "维护或清理结果有异常，已保护",
  incomplete: "升级或恢复尚未确认完成，已保护",
  unrecognized: "无法核实备份信息，已保护",
  newer_recovery_unproved: "无法核实后续恢复点，已保护",
  already_removed: "已清理，仅保留记录",
};

function sizeText(bytes: number | null) {
  if (bytes === null || !Number.isSafeInteger(bytes) || bytes < 0) return "未知";
  if (bytes < 1024) return `${bytes} B`;
  const unit = bytes >= 1024 ** 3 ? 3 : bytes >= 1024 ** 2 ? 2 : 1;
  return `${(bytes / 1024 ** unit).toLocaleString("zh-CN", { maximumFractionDigits: 2 })} ${["B", "KiB", "MiB", "GiB"][unit]}`;
}

function dateText(time: number | null) {
  if (time === null || !Number.isFinite(new Date(time).valueOf())) return "未知";
  return new Date(time).toLocaleString("zh-CN", { hour12: false });
}

function failure(cause: unknown, deleting: boolean): Notice {
  const code = settingsDiagnosticCode(cause);
  const messages: Record<string, string> = {
    "maintenance.update.sealed_installation_required": "请在已安装的发行版中查看升级备份。",
    "maintenance.backup_survivor_pin_limit": "恢复点中的文件过多，目前无法安全核验，已保留备份。",
    "maintenance.backup_catalog_too_large": "备份记录过多，无法完整列出。本次未开放删除。",
    "maintenance.backup_delete_confirmation_expired": "这次选择已过期，请刷新后重新选择备份。",
    "maintenance.backup_delete_busy": "另一项维护操作正在进行，请稍后刷新。",
    "maintenance.backup_delete_protected": "这份备份目前需要保留，未执行删除。",
    "maintenance.backup_delete_evidence_changed": "无法核实备份或恢复点，已停止删除。请刷新列表。",
    "maintenance.backup_delete_incomplete": "未能确认全部文件已删除。请保留现场，刷新查看状态，不要手动清理目录。",
  };
  return { error: true, code, message: (code && messages[code]) || (deleting
    ? "还不能确认删除结果，请刷新列表核对，不要重复提交。"
    : "无法读取本机升级备份，请稍后刷新。") };
}

function Status({ notice }: { notice: Notice }) {
  return <div className="settings-status" role={notice.error ? "alert" : "status"} data-tone={notice.error ? "error" : undefined}>
    {notice.message}<SettingsDiagnostic code={notice.code} />
  </div>;
}

export function UpgradeBackups({ listBackups, deleteBackup, blocked, onRemoving }: UpgradeBackupRuntime & {
  blocked: boolean;
  onRemoving: (busy: boolean) => void;
}) {
  const group = useId();
  const [catalog, setCatalog] = useState<UpgradeBackupCatalog | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [activity, setActivity] = useState<"loading" | "removing" | null>("loading");
  const [readError, setReadError] = useState<Notice | null>(null);
  const [result, setResult] = useState<Notice | null>(null);
  const generation = useRef(0);
  const removing = useRef(false);

  const load = useCallback(async () => {
    const request = ++generation.current;
    setActivity("loading");
    setReadError(null);
    setCatalog(null);
    setSelected(null);
    try {
      const fresh = await listBackups();
      if (request === generation.current) setCatalog(fresh);
    } catch (cause) {
      if (request === generation.current) setReadError(failure(cause, false));
    } finally {
      if (request === generation.current) setActivity(null);
    }
  }, [listBackups]);

  useEffect(() => {
    const session = ++generation.current;
    void Promise.resolve().then(() => { if (generation.current === session) void load(); });
    return () => { generation.current++; };
  }, [load]);

  const choice = catalog?.rows.find((row) => row.protection === "deletable" && row.backup_id !== null && row.backup_id === selected);
  async function remove() {
    if (blocked || activity || removing.current || !catalog || !choice?.backup_id) return;
    const request = ++generation.current;
    removing.current = true;
    setActivity("removing");
    onRemoving(true);
    setResult(null);
    try {
      const outcome = await deleteBackup(catalog.listing_id, choice.backup_id);
      if (generation.current !== request) return;
      if (outcome.status === "cancelled") setResult({ message: "已取消，备份未删除。" });
      else if (outcome.status === "deleted" && outcome.receipt.backup_id === choice.backup_id) {
        setResult({ message: `已删除 ${sizeText(outcome.receipt.removed_size_bytes)} 的备份数据，保留了操作记录。` });
      } else setResult(failure(null, true));
    } catch (cause) {
      if (generation.current === request) setResult(failure(cause, true));
    } finally {
      removing.current = false;
      if (generation.current === request) {
        onRemoving(false);
        // Cancelled, completed and uncertain operations all invalidate the native list.
        void load();
      }
    }
  }

  return <SettingsGroup title="数据备份" actions={<div className="settings-actions">
    <button className="settings-icon-button" type="button" disabled={activity !== null}
      title="刷新备份列表" aria-label="刷新备份列表" onClick={() => { setResult(null); void load(); }}>
      {activity === "loading" ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
    </button>
    <button className="settings-button upgrade-backups-delete" type="button" disabled={blocked || activity !== null || !choice}
      onClick={() => void remove()}><Trash2 size={16} aria-hidden="true" />删除所选备份</button>
  </div>}>
    <p className="settings-status">这里列出这份安装的自动升级备份，大小只统计数据文件。删除会影响这份安装下的所有本机账号，无法撤销。</p>
    {result && <Status notice={result} />}
    {readError && <Status notice={readError} />}
    {activity && <p role="status" className="settings-status update-check-progress">
      <LoaderCircle size={16} className="spin" aria-hidden="true" />
      {activity === "loading" ? "正在读取本机升级备份…" : "正在核对备份和恢复点。只有在本机确认后才会删除。"}
    </p>}
    {catalog && (catalog.rows.length === 0 ? <p className="settings-status" role="status">本机还没有自动升级备份。</p> :
      <div className="settings-table-scroll upgrade-backups" tabIndex={0}>
        <table aria-label="本机升级备份">
          <thead><tr><th scope="col">选择</th><th scope="col">原版本</th><th scope="col">备份时间</th><th scope="col">备份大小</th><th scope="col">状态</th></tr></thead>
          <tbody>{catalog.rows.map((row, index) => {
            const date = dateText(row.created_at_ms);
            const version = row.version ?? "未知";
            const available = row.protection === "deletable" && row.backup_id !== null;
            const checked = available && selected === row.backup_id;
            return <tr key={row.backup_id ?? index} data-selected={checked}>
              <td><input type="radio" name={group} aria-label={`选择第 ${index + 1} 份备份，${version}，${date}`}
                checked={checked} disabled={!available || blocked || activity !== null} onChange={() => setSelected(row.backup_id)} /></td>
              <th scope="row">{version}</th><td>{date}</td><td>{sizeText(row.size_bytes)}</td>
              <td>{protection[row.protection] ?? protection.unrecognized}</td>
            </tr>;
          })}</tbody>
        </table>
      </div>)}
  </SettingsGroup>;
}
