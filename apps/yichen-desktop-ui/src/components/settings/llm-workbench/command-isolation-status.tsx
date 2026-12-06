import { RefreshCw } from "lucide-react";
import { useEffect, useState } from "react";
import type { WorkbenchCommandStatus, WorkbenchCommandStatusRuntime } from "../../../platform/workbench-command-status.js";
import { SettingsGroup } from "../shared/settings-primitives.js";

const stateLabels: Readonly<Record<WorkbenchCommandStatus["state"], string>> = {
  not_installed: "尚未安装",
  authorization_required: "尚未获得安装授权",
  available: "已就绪",
  repair_required: "需要修复",
  failed: "检查失败",
};

export function CommandIsolationStatus({ runtime, refreshToken }: Readonly<{
  runtime: WorkbenchCommandStatusRuntime | undefined; refreshToken: number;
}>) {
  const [refresh, setRefresh] = useState(0);
  const [status, setStatus] = useState<WorkbenchCommandStatus | null>(null);
  const [loading, setLoading] = useState(runtime !== undefined);
  useEffect(() => {
    setStatus(null);
    setLoading(runtime !== undefined);
    if (runtime === undefined) return;
    let active = true;
    void runtime.read().then((next) => { if (active) setStatus(next); }, () => {})
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [runtime, refresh, refreshToken]);
  const label = loading ? "正在读取命令隔离状态" : status === null ? "未能读取命令隔离状态"
    : status.reason === "command_runtime_restart_required" ? "需要重新启动后核验"
      : status.reason === "unsupported_platform" ? "此平台不支持" : stateLabels[status.state];
  return <SettingsGroup title="命令隔离状态" actions={
    <button type="button" className="settings-icon-button" aria-label="刷新命令隔离状态" title="刷新命令隔离状态"
        disabled={loading || runtime === undefined} onClick={() => setRefresh((value) => value + 1)}>
        <RefreshCw size={16} aria-hidden="true" />
    </button>}>
    <p className="llm-settings__muted" role="status" aria-busy={loading}>
      {label}{!loading && status?.state !== "available" ? " · 命令不可用" : ""}
    </p>
  </SettingsGroup>;
}
