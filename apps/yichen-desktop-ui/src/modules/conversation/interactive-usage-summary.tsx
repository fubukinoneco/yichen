import { ChevronsDownUp } from "lucide-react";
import { useMemo, useState } from "react";
import type { InteractiveContext } from "../../platform/interactive-context.js";
import { summarizeInteractiveUsage } from "../../platform/interactive-usage.js";
import type { InteractiveInspectorProjection } from "./interactive-inspector-projection.js";
import { interactiveTurnKey } from "./interactive-transcript.js";
import { contextTokenAmount as amount, type InteractiveContextMetrics } from "./interactive-context-metrics.js";

const number = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 1 });
const integer = new Intl.NumberFormat("zh-CN");
const duration = new Intl.NumberFormat("zh-CN", { maximumFractionDigits: 3 });
const count = (item: { value: number | null; missing: number }) => item.value === null ? "未报告"
  : integer.format(item.value) + (item.missing === 0 ? "" : "（" + item.missing + " 次未报告）");
const time = (ms: number | null) => ms === null ? "未报告" : duration.format(ms / 1000) + " 秒";
const windowSources: Readonly<Record<string, string>> = {
  local_llama_runtime: "本地运行参数",
  official_openai_snapshot: "已验证的模型规格",
  official_openai_model_spec: "OpenAI 官方模型规格",
  official_deepseek_model_spec: "DeepSeek 官方模型规格",
  configured_context_window: "本地配置的规划上限",
};

function ContextStats({ context, metrics }: Readonly<{ context: InteractiveContext; metrics?: InteractiveContextMetrics | undefined }>) {
  const input = metrics?.inputDisplay ?? (context.input_tokens === null ? "未知" : "约 " + amount(context.input_tokens));
  const capacity = context.capacity;
  const window = context.window_tokens === null ? "未知（渠道未验证）"
    : amount(context.window_tokens) + "（" + (windowSources[context.window_source] ?? "工作台有效窗口") + "）";
  const channel = capacity?.channel_window_tokens == null ? "未确认（按对话窗口规划）"
    : amount(capacity.channel_window_tokens) + "（" + (windowSources[capacity.channel_window_source] ?? "已知渠道上限") + "）";
  return <dl className="interactive-usage__values">
    <div><dt>{metrics?.inputLabel ?? "最近装配输入"}</dt><dd>{input}</dd></div>
    {capacity ? <>
      <div><dt>对话上下文窗口</dt><dd>{amount(capacity.conversation_window_tokens)}</dd></div>
      <div><dt>模型渠道上下文上限</dt><dd>{channel}</dd></div>
    </> : <div><dt>该轮有效上下文窗口</dt><dd>{window}</dd></div>}
    <div><dt>{capacity === undefined && context.window_tokens === null ? "保守输入预算" : "该轮输入预算"}</dt><dd>{amount(context.input_limit_tokens)}</dd></div>
    <div><dt>输出预留</dt><dd>{amount(context.output_reserve_tokens)}</dd></div>
    <div><dt>自动压缩阈值</dt><dd>{amount(context.soft_limit_tokens)}</dd></div>
    <div><dt>媒体估算</dt><dd>{context.media_tokens === null ? "未知" : "约 " + amount(context.media_tokens)}</dd></div>
  </dl>;
}

export function InteractiveUsageSummary({ projection }: Readonly<{ projection: InteractiveInspectorProjection | null }>) {
  const [roundOnly, setRoundOnly] = useState(false);
  const { usage, turns, context, compact, contextMetrics, requestDurations } = projection ?? {};
  const latestTurn = [...(turns?.keys() ?? [])].at(-1);
  const value = useMemo(() => {
    const records = usage?.values() ?? [];
    if (!roundOnly) return summarizeInteractiveUsage(records, requestDurations);
    const rows = [...records];
    const last = rows.at(-1);
    const key = latestTurn ?? (last === undefined ? "" : interactiveTurnKey(last));
    return summarizeInteractiveUsage(rows.filter((item) => interactiveTurnKey(item) === key), requestDurations);
  }, [roundOnly, latestTurn, usage, requestDurations]);
  if (projection?.coverage === "unavailable") return <p role="status">会话信息不可用</p>;
  if (projection === null || projection.coverage === "loading") return <p role="status">正在读取会话信息</p>;
  const partial = projection.coverage === "partial";
  return <>
    <section className="interactive-inspector__section" aria-label="上下文">
      <header className="interactive-inspector__heading"><h3>上下文</h3>
        {compact === undefined ? null : <button type="button" className="interactive-session__control" disabled={!compact.allowed}
          onClick={compact.invoke}><ChevronsDownUp size={14} aria-hidden="true" />压缩上下文</button>}
      </header>
      {context === undefined ? <p>尚无装配记录</p> : <ContextStats context={context} metrics={contextMetrics} />}
    </section>
    <section className="interactive-inspector__section" aria-label="会话用量">
      <header className="interactive-inspector__heading"><h3>用量</h3>
        <div className="interactive-inspector__switch" aria-label="用量范围">
          <button type="button" aria-pressed={!roundOnly} onClick={() => setRoundOnly(false)}>本会话</button>
          <button type="button" aria-pressed={roundOnly} onClick={() => setRoundOnly(true)}>最近一轮</button>
        </div>
      </header>
      {partial ? <p role="status">会话记录未读完，仅显示已知用量。</p>
        : projection.inspectorIncomplete ? <p role="status">部分历史信息缺失，仅显示已记录内容。</p> : null}
      {value.requests === 0 ? <p>模型用量未记录</p> : <dl className="interactive-usage__values">
        <div><dt>累计输入 tokens</dt><dd>{count(value.input)}</dd></div>
        <div><dt>累计输出 tokens</dt><dd>{count(value.output)}</dd></div>
        <div><dt>累计 tokens</dt><dd>{count(value.total)}</dd></div>
        <div><dt>缓存输入 tokens</dt><dd>{count(value.cachedInput)}</dd></div>
        <div><dt>推理输出 tokens</dt><dd>{count(value.reasoningOutput)}</dd></div>
        <div><dt>已记录请求</dt><dd>{value.requests} 次（压缩 {value.compactions}，审批 {value.reviews}）</dd></div>
        <div><dt>请求耗时合计</dt><dd>{time(value.totalElapsedMs)}{value.totalElapsedMs !== null && value.missingElapsed > 0
          ? "（" + value.missingElapsed + " 次未报告）" : ""}</dd></div>
        <div><dt>最近请求耗时</dt><dd>{time(value.elapsedMs)}{value.latestKind === "compaction" ? "（压缩）" : value.latestKind === "approval_review" ? "（审批）" : ""}</dd></div>
        <div><dt>最近请求首片耗时</dt><dd>{time(value.firstTokenMs)}</dd></div>
        <div><dt>{value.earlierSpeed ? "上次可计算的生成速度" : "最近生成速度"}</dt><dd>{value.tokensPerSecond === null ? "未报告" : number.format(value.tokensPerSecond) + " tokens/秒" +
          (value.speedSource === "end_to_end" ? "（端到端估算）" : "")}</dd></div>
        {value.latestStatus === "unknown" ? <div><dt>最近请求用量</dt><dd>结果未确认</dd></div> : null}
      </dl>}
    </section>
  </>;
}
