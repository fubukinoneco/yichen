import { useEffect, useState } from "react";
import { type StartupProgressRow, summarizeStartup } from "../app/startup-progress.js";
import { effectAttributes } from "../design/effects.js";

const startupStatusCopy = {
  pending: "等待",
  loading: "正在加载",
  ready: "已完成",
  configuration_only: "仅配置模式",
  repair: "修复模式",
  failed: "加载失败",
  unavailable: "未就绪",
  unknown: "状态待确认",
  not_applicable: "不适用",
} as const;

export function StartupProgress({
  observed = true,
  rows,
  label,
}: Readonly<{ observed?: boolean; rows: ReadonlyArray<StartupProgressRow>; label: string }>) {
  const { applicable, planned, ready, remaining } = summarizeStartup(rows);
  const configurationPending = applicable.filter(({ status }) => status === "configuration_only").length;
  return (
    <div className="startup-progress">
      {observed && planned > 0 ? (
        <>
          <p className="startup-progress-summary" aria-live="polite">
            {configurationPending > 0
              ? `已就绪 ${ready} / ${planned} 项 · ${configurationPending} 项待配置`
              : `已完成 ${ready} / ${planned} 项 · 剩余约 ${remaining}%`}
          </p>
          <progress aria-label={label} value={ready} max={planned} />
        </>
      ) : null}
      <ul className="startup-progress-steps" aria-label={label}>
        {applicable.map(({ id, label, status, orderNote }) => (
          <li key={id} data-status={status}>
            <span>
              {label}
              {orderNote === undefined ? null : <small>{orderNote}</small>}
            </span>
            <span>{startupStatusCopy[status]}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

export function SystemLoadingPage({
  title,
  detail,
  progress,
}: Readonly<{ title: string; detail: string; progress: ReadonlyArray<StartupProgressRow> }>) {
  const statusKey = title + ":" + progress.map(({ status }) => status).join(",");
  const [slowStatus, setSlowStatus] = useState<string | null>(null);
  useEffect(() => {
    const timer = setTimeout(() => setSlowStatus(statusKey), 8_000);
    return () => clearTimeout(timer);
  }, [statusKey]);
  return (
    <section className="system-state-page">
      <span className="system-progress" aria-hidden="true" />
      <h1>{title}</h1>
      <p>{slowStatus === statusKey ? "部分启动项仍在等待响应" : detail}</p>
      <StartupProgress rows={progress} label="桌面启动进度" />
    </section>
  );
}

export function SystemErrorPage({
  message,
  onRetry,
  progress,
}: Readonly<{ message: string; onRetry: () => void; progress: ReadonlyArray<StartupProgressRow> }>) {
  return (
    <section className="system-state-page" role="alert">
      <h1>易辰暂时无法继续</h1>
      <p>{message}</p>
      <StartupProgress rows={progress} label="桌面启动进度" />
      <button
        type="button"
        onClick={onRetry}
        {...effectAttributes("press_feedback")}
      >
        重新连接
      </button>
    </section>
  );
}
