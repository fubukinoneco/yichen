import { TriangleAlert } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { contextTokenAmount, type InteractiveContextMetrics } from "./interactive-context-metrics.js";

export type ConversationChannelCapacity = Readonly<{ modelRef: string; channel: number | null; conversation: number; source: string }>;

export function InteractiveContextIndicator({ value, capacity }: Readonly<{
  value: InteractiveContextMetrics | undefined; capacity?: ConversationChannelCapacity;
}>) {
  const id = useId();
  const root = useRef<HTMLSpanElement>(null);
  const [dismissed, setDismissed] = useState(false);
  const [acknowledged, setAcknowledged] = useState<string | null>(null);
  const warningKey = capacity && capacity.channel !== null && capacity.channel < capacity.conversation
    ? `${capacity.modelRef}/${capacity.channel}/${capacity.conversation}/${capacity.source}` : null;
  const warningOpen = warningKey !== null && acknowledged !== warningKey;
  useEffect(() => {
    const indicator = root.current;
    if (!warningOpen || indicator === null) return;
    const dismiss = (event: PointerEvent) => {
      if (!indicator.contains(event.target as Node)) setAcknowledged(warningKey);
    };
    indicator.ownerDocument.addEventListener("pointerdown", dismiss);
    return () => indicator.ownerDocument.removeEventListener("pointerdown", dismiss);
  }, [warningKey, warningOpen]);
  const total = value?.window ?? null;
  const available = value?.remaining ?? null;
  const percent = value?.usedPercent ?? null;
  return <span ref={root} className="interactive-context-indicator" data-dismissed={dismissed && !warningOpen}
    data-warning-open={warningOpen} data-warning={warningKey !== null}
    onPointerEnter={() => setDismissed(false)} onFocus={() => setDismissed(false)}
    onKeyDown={(event) => {
      if (event.key !== "Escape") return;
      setDismissed(true);
      setAcknowledged(warningKey);
    }}>
    <button type="button" aria-label="上下文窗口" aria-describedby={id} onClick={() => {
      if (warningKey === null) return;
      setAcknowledged(warningOpen ? warningKey : null);
      setDismissed(warningOpen);
    }}>
      {warningKey !== null ? <TriangleAlert width={17} height={17} aria-hidden="true" />
        : <svg width="17" height="17" viewBox="0 0 20 20" aria-hidden="true" fill="none" strokeWidth="2.5">
        <circle className="interactive-context-indicator__track" cx="10" cy="10" r="7.5" />
        {percent === null ? null : <circle className="interactive-context-indicator__used" cx="10" cy="10" r="7.5"
          pathLength="100" strokeDasharray={percent + " 100"} transform="rotate(-90 10 10)" />}
      </svg>}
    </button>
    <span className="interactive-context-indicator__tooltip" id={id} role="tooltip">
      {warningKey !== null ? <span className="interactive-context-indicator__warning" role="status">
        {capacity?.source === "configured_context_window" ? "当前模型渠道上下文设置低于对话窗口上下文" : "当前模型渠道上下文上限低于对话窗口上下文"}</span> : null}
      <span className="interactive-context-indicator__details">
        <strong>{value?.context === undefined && capacity ? "上下文窗口" : "最近一次上下文窗口"}</strong>
        {capacity ? <span>当前对话窗口：{contextTokenAmount(capacity.conversation)}</span> : null}
        {capacity?.channel != null ? <span>当前渠道上限：{contextTokenAmount(capacity.channel)}</span> : null}
        {percent === null ? null : <span>已用 {percent}% · 剩余 {100 - percent}%</span>}
        {value ? <>
          <span>{value.inputLabel}：{value.inputDisplay}</span>
          <span>剩余 {available === null ? "未知" : "约 " + contextTokenAmount(available)} · {total === null ? "该轮窗口大小未确认" : "该轮窗口 " + contextTokenAmount(total)}</span>
        </> : <span>尚无装配记录</span>}
        {value?.remainingInput != null ? <span>该轮剩余输入预算：约 {contextTokenAmount(value.remainingInput)}</span> : null}
      </span>
    </span>
  </span>;
}
