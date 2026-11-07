import { LoaderCircle, RotateCw, Wrench } from "lucide-react";
import { effectAttributes } from "../../../design/effects.js";
import { BeichenRepairModeControl } from "./repair-panel.js";

export function BeichenSettingsToolbar({
  restartState,
  restartErrorCode,
  busy,
  onRestart,
  onRepair,
  onRepairCompleted,
}: Readonly<{
  restartState: "idle" | "restarting" | "completed" | "failed";
  restartErrorCode: string | null;
  busy: boolean;
  onRestart: () => void;
  onRepair: () => Promise<void>;
  onRepairCompleted: () => void;
}>) {
  const failed = restartState === "failed";
  const pending = restartState === "restarting";
  const detail = failed
    ? `重新加载失败（错误码：${restartErrorCode ?? "beichen.restart_failed"}）`
    : pending
      ? "正在热重载北辰中枢"
      : restartState === "completed"
        ? "北辰中枢已重新加载"
        : "运行正常";
  return (
    <div className="beichen-settings-toolbar">
      <span
        className="beichen-settings-badge"
        data-tone={failed ? "negative" : pending ? "pending" : "positive"}
        role="status"
        aria-label={detail}
        title={detail}
      >
        <span className="beichen-settings-status-dot" aria-hidden="true" />
        <span>
          {failed
            ? "重载失败"
            : pending
              ? "正在重载"
              : restartState === "completed"
                ? "已重新加载"
                : "运行正常"}
        </span>
      </span>
      <details className="beichen-maintenance-menu">
        <summary title="运行控制" aria-label="运行控制">
          <Wrench size={16} aria-hidden="true" />
        </summary>
        <div className="beichen-settings-actions">
          {failed ? <p role="alert">{detail}</p> : null}
          <button
            type="button"
            disabled={busy}
            onClick={onRestart}
            {...effectAttributes("press_feedback")}
          >
            {pending ? (
              <LoaderCircle size={16} className="spin" aria-hidden="true" />
            ) : (
              <RotateCw size={16} aria-hidden="true" />
            )}
            热重载
          </button>
          <BeichenRepairModeControl
            disabled={busy}
            onRequestRepair={onRepair}
            onCompleted={onRepairCompleted}
          />
        </div>
      </details>
    </div>
  );
}
