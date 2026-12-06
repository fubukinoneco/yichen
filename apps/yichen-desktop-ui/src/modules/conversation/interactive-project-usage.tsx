import { RefreshCw } from "lucide-react";
import { useEffect, useState } from "react";
import { projectUsageTokenFields, type InteractiveInspectorRuntime, type InteractiveProjectUsage } from "../../platform/interactive-inspector-runtime.js";

const number = new Intl.NumberFormat("zh-CN");
const labels: Record<(typeof projectUsageTokenFields)[number], string> = {
  input_tokens: "输入 tokens", output_tokens: "输出 tokens", total_tokens: "总 tokens",
  cached_input_tokens: "缓存输入 tokens", reasoning_output_tokens: "推理输出 tokens",
};

export function InteractiveProjectUsagePanel({ runtime, projectId }: Readonly<{
  runtime: InteractiveInspectorRuntime; projectId: string;
}>) {
  const [epoch, setEpoch] = useState(0);
  const [value, setValue] = useState<InteractiveProjectUsage | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "unavailable">("loading");
  useEffect(() => {
    let live = true;
    setStatus("loading");
    setValue(null);
    void runtime.projectUsage(projectId).then((result) => {
      if (!live) return;
      setValue(result);
      setStatus("ready");
    }, () => { if (live) setStatus("unavailable"); });
    return () => { live = false; };
  }, [runtime, projectId, epoch]);

  return <section className="interactive-inspector__section" aria-label="项目累计">
    <header className="interactive-inspector__heading"><h3>项目累计</h3>
      <button type="button" className="interactive-session__control" disabled={status === "loading"} aria-label="刷新项目累计" title="刷新项目累计"
        onClick={() => setEpoch((current) => current + 1)}><RefreshCw size={14} aria-hidden="true" /></button>
    </header>
    {value === null ? <p role="status">{status === "loading" ? "正在读取项目累计" : "项目累计不可用"}</p> : <>
      <p>授权范围内{value.partial ? " · 部分记录" : ""}{value.sources.incomplete > 0 ? " · " + number.format(value.sources.incomplete) + " 个来源不完整" : ""}</p>
      {value.requests.total === 0 ? <p>尚无已记录请求</p> : <>
        <dl className="interactive-usage__values">
          {projectUsageTokenFields.map((field) => {
            const amount = value.totals[field];
            return <div key={field}><dt>{labels[field]}</dt><dd>{amount === null
              ? value.coverage[field] === 0 ? "未报告" : "总量不可用"
              : number.format(amount) + (value.coverage[field] === value.requests.total ? "" : "（" + number.format(value.coverage[field]) + " 次已报告）")}</dd></div>;
          })}
        </dl>
        <p>{number.format(value.requests.total)} 次已记录（模型 {number.format(value.requests.model)}，压缩 {number.format(value.requests.compaction)}，
          审批 {number.format(value.requests.approval_review)}）</p>
        {value.requests.unreported + value.requests.unknown > 0 ? <p>未报告 {number.format(value.requests.unreported)} 次，
          结果未确认 {number.format(value.requests.unknown)} 次</p> : null}
      </>}
    </>}
  </section>;
}
