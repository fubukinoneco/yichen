import { Clipboard, LoaderCircle } from "lucide-react";
import { useState } from "react";
import { exportConnectionDebug } from "../../platform/workspace-interconnect-runtime.js";

export function connectionDebugError(cause: unknown): string {
  const code =
    typeof cause === "string" ? cause : "interconnect.debug_export_failed";
  switch (code) {
    case "identity.authentication_required":
      return "请先登录后复制连接诊断";
    case "interconnect.debug_busy":
      return "连接诊断正在写入，请稍后重试";
    case "interconnect.debug_export_timeout":
      return "读取连接诊断超时，请稍后重试";
    case "interconnect.debug_clipboard_unavailable":
      return "剪贴板不可用，可从 logs 目录取得 connection-debug-v1.jsonl";
    case "interconnect.debug_unavailable":
      return "连接诊断尚未启动，请重启应用后重试";
    default:
      return "无法复制连接诊断（interconnect.debug_export_failed）";
  }
}

export function ConnectionDebugExport({
  exportDebug = exportConnectionDebug,
}: Readonly<{ exportDebug?: () => Promise<string> }>) {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  async function copy() {
    if (busy) return;
    setBusy(true);
    setNotice(null);
    try {
      const content = await exportDebug();
      if (!globalThis.navigator.clipboard?.writeText) {
        throw "interconnect.debug_clipboard_unavailable";
      }
      try {
        await globalThis.navigator.clipboard.writeText(content);
      } catch {
        throw "interconnect.debug_clipboard_unavailable";
      }
      setNotice("连接诊断已复制（含网络地址和端口）");
    } catch (cause) {
      setNotice(connectionDebugError(cause));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="connection-debug-export">
      <button
        type="button"
        className="icon-command"
        disabled={busy}
        aria-label="复制连接诊断"
        title="复制连接诊断（包含网络地址和端口）"
        onClick={() => void copy()}
      >
        {busy ? (
          <LoaderCircle size={17} className="spin" aria-hidden="true" />
        ) : (
          <Clipboard size={17} aria-hidden="true" />
        )}
      </button>
      {notice ? <small role="status">{notice}</small> : null}
    </div>
  );
}
