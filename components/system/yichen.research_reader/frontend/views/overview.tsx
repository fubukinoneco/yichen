import { ArrowRight, BookOpen, Check, ChevronDown, FileText, GraduationCap, Play, Sparkles } from "lucide-react";
import type { CoverageResult, ReadingMode } from "../domain/types.js";
import type { ReaderPageProps } from "../view.js";
import type { GenerateSpec } from "./contracts.js";
import { MODE_LABELS, StatusTag } from "./content.js";
import { ReadingTaskForm } from "./task-form.js";

const COMPLETION_LABELS = new Map(Object.entries({ complete: "结构覆盖完整", usable_with_gaps: "可读，存在已登记缺口", incomplete: "内容尚不完整" }));

export function OverviewPage({ projection: p, session, coverage, draft, onDraft, ...props }: ReaderPageProps & { coverage: CoverageResult; draft: GenerateSpec; onDraft(draft: GenerateSpec): void }) {
  const overview = p.meta.overview;
  const modes: ReadingMode[] = ["academic", "textbook", "novel"];
  return <div className="rr-page-flow">
    <div className="rr-page-heading"><div><h1>{p.meta.title}</h1><p>{p.meta.description}</p></div><StatusTag tone={p.meta.completionLevel === "complete" ? "success" : "warning"}>{COMPLETION_LABELS.get(p.meta.completionLevel)}</StatusTag></div>
    <div className="rr-overview-open">
      <section className="rr-main-question" aria-labelledby="rr-central-question"><h2 id="rr-central-question">{overview.centralQuestion}</h2><p className="rr-reading-text">{overview.centralAnswer}</p><div className="rr-button-row"><button type="button" className="rr-button rr-primary" onClick={() => props.onNavigate("visual_novel")}><Play size={16} aria-hidden="true" />继续阅读</button><button type="button" className="rr-button" onClick={() => props.onNavigate("courseware")}><GraduationCap size={17} aria-hidden="true" />打开课件</button><button type="button" className="rr-button rr-quiet" onClick={() => props.onNavigate("source")}><FileText size={17} aria-hidden="true" />回查原文</button></div></section>
      <section className="rr-overview-scope" aria-labelledby="rr-scope-title"><h2 id="rr-scope-title">研究范围</h2><p>{overview.coverageStatement}</p><dl className="rr-fact-list"><div><dt>逐段研究</dt><dd>{coverage.analysed} / {coverage.total} 个正文块</dd></div><div><dt>缺口与排除</dt><dd>{coverage.excluded + coverage.unreadable + coverage.needsReview + coverage.unaccountedBlockIds.length} 个正文块</dd></div><div><dt>已有呈现</dt><dd>{p.scenes.length} 个可见场景 · {p.slides.length} 页课件</dd></div></dl></section>
    </div>
    <section aria-labelledby="rr-route-title"><div className="rr-section-heading"><h2 id="rr-route-title">阅读路线</h2><span className="rr-caption">{p.units.length} 个当前可见单元</span></div><ol className="rr-unit-list">{p.units.slice().sort((a, b) => a.order - b.order).map((unit, index) => <li key={unit.id} data-active={session.unitId === unit.id}><span className="rr-unit-order">{index + 1}</span><div><h3>{unit.title}{unit.required ? <StatusTag>主线</StatusTag> : <StatusTag tone="accent">旁支</StatusTag>}</h3><p>{unit.summary}</p><span className="rr-caption">目标：{unit.objective}</span></div><button type="button" className="rr-icon-button" title={`从「${unit.title}」开始`} aria-label={`从「${unit.title}」开始`} onClick={() => { props.onAction({ type: "start_unit", unitId: unit.id }); props.onNavigate("visual_novel"); }}><ArrowRight size={18} aria-hidden="true" /></button></li>)}</ol></section>
    <div className="rr-two-column"><section><h2>本次阅读目标</h2><ul className="rr-check-list">{overview.objectives.map((objective) => <li key={objective.id}><Check size={16} aria-hidden="true" /><span>{objective.text}</span></li>)}</ul></section><section><h2>仍需追问</h2>{overview.openQuestions.length ? <ul className="rr-plain-list">{overview.openQuestions.map((question) => <li key={question}>{question}</li>)}</ul> : <p className="rr-caption">当前披露范围没有登记的开放问题。</p>}</section></div>
    <section className="rr-demo-row"><div><BookOpen size={20} aria-hidden="true" /><h2>合成示例材料</h2></div><div className="rr-segmented" aria-label="切换示例分析模式">{modes.map((mode) => <button type="button" key={mode} aria-pressed={p.meta.mode === mode && p.meta.synthetic} onClick={() => props.onDemo(mode)}>{MODE_LABELS.get(mode)}</button>)}</div><p className="rr-caption">人工编写的合成材料，未调用模型。</p></section>
    <details className="rr-disclosure"><summary><Sparkles size={18} aria-hidden="true" /><span>研究任务草稿</span><ChevronDown className="rr-disclosure-arrow" size={16} aria-hidden="true" /></summary><ReadingTaskForm draft={draft} onDraft={onDraft} sources={props.preparedSource ? [props.preparedSource.source] : p.sources} availability={props.availability} busy={props.busy} onGenerate={props.onGenerate} /></details>
  </div>;
}
