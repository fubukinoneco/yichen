import { Download } from "lucide-react";
import { useRef, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import { identityRuntime } from "../../platform/identity-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";

function exportError(cause: unknown): string {
  const code = cause instanceof DesktopRuntimeError ? cause.code : null;
  switch (code) {
    case "identity.authentication_required":
    case "remote.request_context_changed":
      return "当前身份已变更或未登录，未导出身份凭证。";
    case "identity.package_target_exists":
      return "目标文件已存在。请选择一个新文件名，易辰不会覆盖原文件。";
    case "identity.export_target_invalid":
      return "请选择易辰身份目录之外的本地 .yid 保存位置。";
    case "identity.package_invalid":
    case "identity.package_identity_mismatch":
    case "identity.package_storage_unavailable":
      return "本机身份凭证已变化或不可读取，未导出副本。";
    case "identity.export_picker_busy":
      return "已有身份凭证导出正在处理。";
    case "identity.export_write_failed":
      return "无法写入所选位置，未导出身份凭证。";
    case "identity.export_local_owner_required":
      return "只能在本机易辰主窗口导出身份凭证。";
    default:
      return "未确认导出结果，请先检查所选保存位置。";
  }
}

export function IdentityCredentialExport({ authenticated }: Readonly<{ authenticated: boolean }>) {
  const inFlight = useRef(false);
  const [pending, setPending] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function exportCredential() {
    if (!authenticated || inFlight.current) return;
    inFlight.current = true;
    setPending(true);
    setSaved(false);
    setError(null);
    try {
      setSaved(await identityRuntime.exportCredential() === "saved");
    } catch (cause) {
      setError(exportError(cause));
    } finally {
      inFlight.current = false;
      setPending(false);
    }
  }

  return <>
    <div className="settings-actions">
      <button type="button" className="settings-button" disabled={!authenticated || pending}
        onClick={() => void exportCredential()} {...effectAttributes("press_feedback")}>
        <Download size={16} aria-hidden="true" />
        {pending ? "正在导出" : "导出身份凭证"}
      </button>
    </div>
    {saved ? <p className="settings-status" data-tone="success" role="status">已导出身份凭证。请妥善保管这份文件。</p> : null}
    {error === null ? null : <p className="settings-status" data-tone="error" role="alert">{error}</p>}
  </>;
}
