import { Bot, ChevronsDownUp, Clock3, ExternalLink, ShieldCheck, Wrench } from "lucide-react";
import { useMemo, useState } from "react";
import type { InteractiveTimingSegment } from "../../platform/interactive-timing.js";
import { usageStepKey, type InteractiveUsage } from "../../platform/interactive-usage.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { interactiveTimelineRounds } from "./interactive-timeline-data.js";
import { interactiveToolLabel } from "./interactive-tool-label.js";
import { interactiveToolKey, interactiveTurnKey, isInteractiveTurnActive } from "./interactive-transcript.js";
import { interactiveAgentToolRef as agentTool } from "./interactive-agents.js";

const segmentsPerPage = 32;
const labels = {
  queue: ["排队等待", Clock3], approval: ["审批等待", ShieldCheck], model: ["模型请求", Bot],
  tool: ["工具执行", Wrench], compaction: ["上下文压缩", ChevronsDownUp],
} as const;
const outcomes: Record<NonNullable<InteractiveTimingSegment["outcome"]>, string> = {
  succeeded: "已完成", failed: "失败", unknown: "结果未确认", cancelled: "已取消", approved: "已批准", denied: "已拒绝",
  expired: "已过期", invalidated: "已失效", escalated: "已转人工", activated: "已调度", removed: "已移除", not_executed: "未执行",
};
const seconds = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 3 });
const date = new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "medium" });
const timeText = (ms: number | null) => ms === null ? "未记录" : seconds.format(ms / 1000) + " 秒";
const stamp = (ms: number | null) => ms === null || ms > 8_640_000_000_000_000 ? "未记录" : date.format(ms);

function requestLabel(kind: InteractiveUsage["kind"]) {
  return kind === "approval_review" ? "审批模型" : kind === "compaction" ? "压缩模型" : "模型请求";
}

function segmentLabel(segment: InteractiveTimingSegment, usage: InteractiveUsage | undefined) {
  if (segment.kind === "model") {
    if (segment.approval_id !== undefined) return "审批模型";
    if (usage !== undefined) return requestLabel(usage.kind);
  }
  return labels[segment.kind][0];
}

function phaseOf(segment: InteractiveTimingSegment, usage: InteractiveUsage | undefined, toolRef: string | undefined) {
  if (segment.kind === "tool" && toolRef === agentTool) return "agent";
  if (segment.kind === "model" && (segment.approval_id !== undefined || usage?.kind === "approval_review")) return "approval_model";
  if (segment.kind === "model" && usage?.kind === "compaction") return "compaction";
  return segment.kind;
}

function segmentStatus(segment: InteractiveTimingSegment, projection: InteractiveInspectorProjection) {
  if (segment.state !== "open") {
    return segment.outcome === undefined
      ? (segment.state === "completed" ? "已结束" : segment.state === "interrupted" ? "已中断" : "结果未确认")
      : outcomes[segment.outcome];
  }
  const turn = projection.turns.get(interactiveTurnKey(segment));
  if (turn !== undefined && turn.state !== "queued" && !isInteractiveTurnActive(turn)) return "未完结";
  if (segment.start_offset_ms === null) return "执行未确认";
  return segment.kind === "queue" ? "排队中" : segment.kind === "approval" ? "等待决定" : "进行中";
}

export function InteractiveTimeline({ projection, onToolOpened }: Readonly<{
  projection: InteractiveInspectorProjection | null; onToolOpened: () => void;
}>) {
  const rounds = useMemo(() => projection === null ? [] : interactiveTimelineRounds(projection),
    [projection?.timing, projection?.turns, projection?.usage]);
  const [chosen, setChosen] = useState("");
  const [focused, setFocused] = useState("");
  const [olderRounds, setOlderRounds] = useState(40);
  const [slice, setSlice] = useState({ key: "", count: segmentsPerPage });
  const round = rounds.find((item) => item.key === chosen) ?? rounds.slice().reverse().find((item) => item.segments.length + item.legacy.length > 0) ?? rounds.at(-1);
  const entries = round?.segments;
  const active = entries?.find((segment) => segment.segment_id === focused);
  const links = projection?.toolNames;
  const activeToolKey = active?.tool_effect_id === undefined ? null : interactiveToolKey(active, active.tool_effect_id);
  const activeToolRef = activeToolKey === null ? undefined : links?.get(activeToolKey);
  const activeUsage = active?.model_step_id === undefined ? undefined :
    projection?.usage.get(interactiveTurnKey(active) + "/" + active.model_step_id);

  if (projection?.coverage === "unavailable") return <p role="status">会话时间线不可用</p>;
  if (round === undefined || projection === null) return <p role="status">
    {projection === null || projection.coverage === "loading" ? "正在读取会话记录" : projection.coverage === "partial" ? "尚未读完会话记录"
      : projection.inspectorIncomplete ? "部分历史信息缺失，无可显示的时间段。" : "此会话未记录时间线"}
  </p>;
  const availableRounds = rounds.slice(-olderRounds);
  const count = slice.key === round.key ? slice.count : segmentsPerPage;
  const show = round.segments.slice(-count);
  // Host offsets share a process clock, not a turn start. Keep the origin stable across pagination.
  const origins = new Map<string, number>();
  for (const { clock_epoch, start_offset_ms } of round.segments) {
    if (start_offset_ms !== null) origins.set(clock_epoch, Math.min(origins.get(clock_epoch) ?? start_offset_ms, start_offset_ms));
  }
  const groups = new Map<string, InteractiveTimingSegment[]>();
  for (const segment of show) {
    const group = groups.get(segment.clock_epoch);
    if (group === undefined) groups.set(segment.clock_epoch, [segment]); else group.push(segment);
  }
  return <section className="interactive-inspector__timeline" aria-label="会话时间线">
    <div className="interactive-inspector__heading">
      <label>轮次 <select aria-label="时间线轮次" value={chosen === "" ? "" : round.key} onChange={(event) => {
        setChosen(event.target.value); setFocused("");
      }}>
        <option value="">最近记录</option>
        {availableRounds.reverse().map((item) => <option key={item.key} value={item.key}>第 {item.number} 轮</option>)}
      </select></label>
      {availableRounds.length < rounds.length ? <button type="button" className="interactive-session__control"
        onClick={() => setOlderRounds((previous) => previous + 40)}>较早轮次</button> : null}
    </div>
    {projection.coverage === "partial" ? <p role="status">会话记录未读完，仅显示已知时间段。</p>
      : projection.inspectorIncomplete ? <p role="status">部分历史信息缺失，仅显示已记录内容。</p> : null}
    {active === undefined ? null : <section className="interactive-timeline__detail" aria-label="时间段详情">
      <h3>{activeToolRef === agentTool ? "智能体协调" : segmentLabel(active, activeUsage)}</h3>
      <dl>
        <dt>轮次</dt><dd>第 {round.number} 轮</dd>
        {activeToolRef === undefined ? null : <><dt>工具</dt><dd>{interactiveToolLabel(activeToolRef)}</dd></>}
        <dt>开始</dt><dd>{stamp(active.start_unix_ms)}</dd>
        <dt>耗时</dt><dd>{timeText(active.duration_ms)}</dd>
        <dt>结果</dt><dd>{segmentStatus(active, projection)}</dd>
      </dl>
      {activeToolKey === null || activeToolRef === undefined || activeToolRef === agentTool ? null : <button type="button" className="interactive-session__control"
        onClick={() => { if (projection.openRecord(activeToolKey)) onToolOpened(); }}>
        <ExternalLink size={14} aria-hidden="true" />查看工具记录
      </button>}
    </section>}
    {groups.size === 0 && round.legacy.length === 0 ? <p>此轮未记录时间段</p> : null}
    {round.segments.length > count ? <button type="button" className="interactive-session__control"
      onClick={() => setSlice({ key: round.key, count: count + segmentsPerPage })}>较早时间段</button> : null}
    {[...groups].map(([epoch, group], index) => <section key={epoch} className="interactive-timeline__group" aria-label={"时钟记录 " + (index + 1)}>
      {groups.size > 1 ? <h3>时钟记录 {index + 1}</h3> : null}
      <ol className="interactive-timeline__axis">
        {group.map((segment) => {
          const toolRef = segment.tool_effect_id === undefined ? undefined : links?.get(interactiveToolKey(segment, segment.tool_effect_id));
          const usage = segment.model_step_id === undefined ? undefined : projection.usage.get(interactiveTurnKey(segment) + "/" + segment.model_step_id);
          const phase = phaseOf(segment, usage, toolRef);
          const Icon = phase === "agent" ? Bot : labels[segment.kind][1];
          const label = phase === "agent" ? "智能体协调" : segmentLabel(segment, usage);
          const origin = origins.get(epoch);
          return <li key={segment.segment_id}><button type="button" className="interactive-timeline__item"
            data-kind={phase} aria-pressed={segment.segment_id === focused} onClick={() => setFocused(segment.segment_id)}>
            <Icon className="interactive-timeline__marker" size={14} aria-hidden="true" />
            <span>{label}{toolRef === undefined || phase === "agent" ? null : <small>{interactiveToolLabel(toolRef)}</small>}
              {segment.start_offset_ms === null || origin === undefined ? null :
                <small data-time-offset="true" title="距本轮同一时钟的最早记录">+{timeText(segment.start_offset_ms - origin)}</small>}</span>
            <span className="interactive-timeline__state">{segment.duration_ms === null ? segmentStatus(segment, projection) : timeText(segment.duration_ms)}</span>
          </button></li>;
        })}
      </ol>
    </section>)}
    {round.legacy.length > 0 ? <section className="interactive-timeline__legacy" aria-label="仅记录单次耗时">
      <h3>未记录时间位置</h3>
      <ol start={Math.max(1, round.legacy.length - count + 1)}>
        {round.legacy.slice(-count).map((record) => <li key={usageStepKey(record)} data-kind={record.kind === "approval_review" ? "approval_model" : record.kind}>
          <Bot className="interactive-timeline__marker" size={14} aria-hidden="true" />
          <span>{requestLabel(record.kind)}</span><span>{timeText(record.elapsed_ms)}</span>
        </li>)}
      </ol>
      {round.legacy.length > count && round.segments.length <= count ? <button type="button" className="interactive-session__control"
        onClick={() => setSlice({ key: round.key, count: count + segmentsPerPage })}>较早请求</button> : null}
    </section> : null}
  </section>;
}
