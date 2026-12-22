import { FolderOpen } from "lucide-react";
import { useRef, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import { invokeDesktopCommand } from "../../platform/ipc-client.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";

type FolderStatus =
  | "open_requested"
  | "not_found"
  | "unsafe_path"
  | "unavailable"
  | "write_failed"
  | "open_failed"
  | "scope_changed";

type CopyStatus =
  | "copied"
  | "not_found"
  | "incomplete"
  | "unsafe_path"
  | "unavailable"
  | "write_failed"
  | "scope_changed"
  | "not_attempted";

type OpenSupportLogsResult = Readonly<{
  date: string;
  folder: FolderStatus;
  yichen: CopyStatus;
  beichen: CopyStatus;
  workbench: CopyStatus;
  yichen_warning_code: string | null;
  workbench_warning_code: string | null;
}>;

const folderStatusText: Record<FolderStatus, string> = {
  open_requested: "已请求打开",
  not_found: "日志根目录不存在",
  unsafe_path: "目录不符合安全要求",
  unavailable: "目录不可用",
  write_failed: "未能保存诊断副本，文件夹也没有打开",
  open_failed: "未能打开目录",
  scope_changed: "当前身份或窗口已变更",
};

const copyStatusText: Record<CopyStatus, string> = {
  copied: "已导出",
  not_found: "未找到当日日志（空文件）",
  incomplete: "已导出有效部分（不完整）",
  unsafe_path: "来源不符合安全要求",
  unavailable: "来源不可用",
  write_failed: "写入失败",
  scope_changed: "当前身份或窗口已变更",
  not_attempted: "未执行",
};

export function SupportLogsControl({ authenticated }: Readonly<{ authenticated: boolean }>) {
  const inFlight = useRef(false);
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState<OpenSupportLogsResult | null>(null);
  const [failure, setFailure] = useState<{ code: string | null } | null>(null);

  async function exportLogs() {
    if (!authenticated || inFlight.current) return;
    inFlight.current = true;
    setPending(true);
    setResult(null);
    setFailure(null);
    try {
      setResult(await invokeDesktopCommand<Record<string, never>, OpenSupportLogsResult>(
        "yichen_support_logs_open", "yichen.support_logs_open", {},
      ));
    } catch (error) {
      setFailure({ code: settingsDiagnosticCode(error) });
    } finally {
      inFlight.current = false;
      setPending(false);
    }
  }

  return <>
    <div className="settings-actions">
      <button
        type="button"
        className="settings-button support-logs-open"
        disabled={!authenticated || pending}
        onClick={() => void exportLogs()}
        {...effectAttributes("press_feedback")}
      >
        <FolderOpen size={16} aria-hidden="true" />
        {pending ? "正在导出" : "导出诊断日志"}
      </button>
    </div>
    {result === null ? null : <div className="settings-status" role="status">
      <p>本地日期：{result.date}；诊断文件夹：{folderStatusText[result.folder]}。</p>
      <p>易辰框架：{copyStatusText[result.yichen]}；北辰中枢：{copyStatusText[result.beichen]}；对话工作台：{copyStatusText[result.workbench]}。</p>
      {result.yichen_warning_code === null ? null : <>
        <p>易辰框架日志可能不完整。</p>
        <SettingsDiagnostic code={result.yichen_warning_code} />
      </>}
      {result.workbench_warning_code === null ? null : <>
        <p>对话工作台日志可能不完整。</p>
        <SettingsDiagnostic code={result.workbench_warning_code} />
      </>}
    </div>}
    {failure === null ? null : <div className="settings-status" data-tone="error" role="alert">
      <p>未能导出诊断日志。</p>
      <SettingsDiagnostic code={failure.code} />
    </div>}
  </>;
}
