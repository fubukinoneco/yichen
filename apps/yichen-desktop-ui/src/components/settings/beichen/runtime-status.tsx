import { LoaderCircle, Power, RotateCw } from "lucide-react";
import { effectAttributes } from "../../../design/effects.js";
import type { BeichenRuntimeStatus } from "../../../platform/beichen-runtime.js";
import { BeichenRepairModeControl } from "./repair-panel.js";
import { beichenRuntimePhaseLabel } from "./runtime-labels.js";

export function BeichenLoadingStatus({
  status,
  label,
}: Readonly<{ status: BeichenRuntimeStatus; label?: string }>) {
  return (
    <div
      className="beichen-settings-status beichen-settings-status--detail"
      role="status"
    >
      <LoaderCircle size={20} className="spin" aria-hidden="true" />
      <strong>{label ?? beichenRuntimePhaseLabel(status.phase)}</strong>
      <span>框架阶段：{status.phase}</span>
      {status.bootstrap_stage === null ||
      status.bootstrap_stage === undefined ? null : (
        <span>加载阶段：{status.bootstrap_stage}</span>
      )}
      {status.bootstrap_component === null ||
      status.bootstrap_component === undefined ? null : (
        <span>当前组件：{status.bootstrap_component}</span>
      )}
      {status.bootstrap_progress_sequence === null ||
      status.bootstrap_progress_sequence === undefined ? null : (
        <span>进度序列：{status.bootstrap_progress_sequence}</span>
      )}
      {status.diagnostic_code === null ? null : (
        <span>错误码：{status.diagnostic_code}</span>
      )}
    </div>
  );
}

export function BeichenUnavailableStatus({
  message,
  stage,
  diagnosticCode,
  restartState,
  restartErrorCode,
  disabled = false,
  onRetry,
  onRestart,
  onRepair,
}: Readonly<{
  message: string;
  stage: string;
  diagnosticCode: string;
  restartState: "idle" | "restarting" | "completed" | "failed";
  restartErrorCode: string | null;
  disabled?: boolean;
  onRetry: () => void;
  onRestart: () => void;
  onRepair: () => Promise<void>;
}>) {
  return (
    <div
      className="beichen-settings-status beichen-settings-status--detail"
      role="alert"
    >
      <strong>{message}</strong>
      <span>阶段：{stage}</span>
      <span>错误码：{diagnosticCode}</span>
      {restartState === "failed" ? (
        <span>重启错误码：{restartErrorCode ?? "beichen.restart_failed"}</span>
      ) : null}
      <div className="beichen-settings-actions">
        <button
          type="button"
          disabled={disabled}
          onClick={onRetry}
          {...effectAttributes("press_feedback")}
        >
          {restartState === "restarting" ? (
            <LoaderCircle size={16} className="spin" aria-hidden="true" />
          ) : (
            <RotateCw size={16} aria-hidden="true" />
          )}
          重试
        </button>
        <button
          type="button"
          disabled={disabled}
          onClick={onRestart}
          {...effectAttributes("press_feedback")}
        >
          <Power size={16} aria-hidden="true" />
          重新启动
        </button>
        <BeichenRepairModeControl
          disabled={disabled}
          onRequestRepair={onRepair}
          onCompleted={onRetry}
        />
      </div>
    </div>
  );
}
