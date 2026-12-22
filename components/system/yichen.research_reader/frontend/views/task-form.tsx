import { useState } from "react";
import { AlertCircle, ChevronLeft, ChevronRight, LockKeyhole, Plus, Sparkles, Trash2 } from "lucide-react";
import type { ReadingMode, SourceSnapshot } from "../domain/types.js";
import type { GenerateSpec, ResearchReaderViewProps } from "./contracts.js";
import { MODE_LABELS } from "./content.js";
import { changeTaskScope, taskScopeProblems, type ScopeKind } from "../task-draft.js";
import { presentReaderTaskSubmission } from "./task-submission.js";

export function ReadingTaskForm({ draft, onDraft, availability, busy, onGenerate, sources }: Pick<ResearchReaderViewProps, "availability" | "busy" | "onGenerate"> & { draft: GenerateSpec; sources: readonly SourceSnapshot[]; onDraft(draft: GenerateSpec): void }) {
  const [submissionError, setSubmissionError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const update = (patch: Partial<GenerateSpec>) => onDraft({ ...draft, ...patch });
  const modes: ReadingMode[] = ["academic", "textbook", "novel"];
  const problems = taskScopeProblems(draft, sources);
  return <form className="rr-task-form" onSubmit={event => {
    event.preventDefault();
    if (!availability.generation || busy || submitting || problems.length) return;
    setSubmitting(true);
    void presentReaderTaskSubmission(() => onGenerate(draft), setSubmissionError).finally(() => setSubmitting(false));
  }}>
    <fieldset className="rr-form-section" disabled={busy}><legend>读者与目标</legend>
    <div className="rr-form-grid"><label>材料类型<select value={draft.mode} onChange={event => update({ mode: event.target.value as ReadingMode, adaptation: false })}>{modes.map(mode => <option key={mode} value={mode}>{MODE_LABELS.get(mode)}</option>)}</select></label><label>读者层次<input value={draft.level} maxLength={2000} onChange={event => update({ level: event.target.value })} /></label><label>数学基础<input value={draft.mathLevel} maxLength={2000} onChange={event => update({ mathLevel: event.target.value })} /></label><label>语言<input value={draft.language} maxLength={2000} onChange={event => update({ language: event.target.value })} /></label></div>
    <div className="rr-prior-knowledge"><div className="rr-section-heading"><h3>已有知识与先修</h3><button type="button" className="rr-icon-button" title="添加已有知识" aria-label="添加已有知识" disabled={draft.priorKnowledge.length >= 32} onClick={() => update({ priorKnowledge: [...draft.priorKnowledge, ""] })}><Plus size={16} aria-hidden="true" /></button></div>{draft.priorKnowledge.length ? <ol>{draft.priorKnowledge.map((value, index) => <li key={index}><label><span className="rr-visually-hidden">已有知识 {index + 1}</span><input value={value} maxLength={200} onChange={event => update({ priorKnowledge: draft.priorKnowledge.map((item, ordinal) => ordinal === index ? event.target.value : item) })} /></label><button type="button" className="rr-icon-button" title={`移除已有知识 ${index + 1}`} aria-label={`移除已有知识 ${index + 1}`} onClick={() => update({ priorKnowledge: draft.priorKnowledge.filter((_, ordinal) => ordinal !== index) })}><Trash2 size={15} aria-hidden="true" /></button></li>)}</ol> : <p className="rr-caption">未填写已有知识。</p>}</div>
    <label>阅读目标<textarea value={draft.goal} rows={3} maxLength={2000} onChange={event => update({ goal: event.target.value })} /></label>
    <div className="rr-button-row"><label className="rr-checkbox"><input type="checkbox" checked={draft.externalResearch} onChange={event => update({ externalResearch: event.target.checked })} />请求外部文献检索</label>{draft.mode === "novel" ? <label className="rr-checkbox"><input type="checkbox" checked={draft.adaptation} onChange={event => update({ adaptation: event.target.checked })} />包含独立的假设改编路线</label> : null}</div>
    {draft.mode === "novel" ? <label>读者披露上限<input type="number" min={0} max={1_000_000} step={1} value={draft.revealBoundary} onChange={event => update({ revealBoundary: Math.max(0, Math.min(1_000_000, Math.trunc(Number(event.target.value) || 0))) })} /><span className="rr-caption">分析范围独立于披露级别；原文未标注章节披露时，不推断章节编号。</span></label> : null}
    </fieldset>
    <TaskScopeSelector draft={draft} onDraft={onDraft} sources={sources} disabled={busy} />
    {problems.length ? <ul className="rr-scope-problems" aria-label="范围待确认项">{problems.map(problem => <li key={problem}>{problem}</li>)}</ul> : <p className="rr-caption" role="status">范围已明确：总纲 {draft.scope.overviewBlockIds.length} 块、详细 {draft.scope.detailBlockIds.length} 块、允许缺口 {draft.scope.allowedGapBlockIds.length} 块。</p>}
    {submissionError ? <div className="rr-alert rr-error" role="alert"><AlertCircle size={17} aria-hidden="true" /><span>{submissionError}</span></div> : null}
    <div className="rr-form-footer"><p className="rr-capability-note"><LockKeyhole size={16} aria-hidden="true" />{availability.reason}</p><button type="submit" className="rr-button rr-primary" disabled={!availability.generation || busy || submitting || problems.length > 0}><Sparkles size={16} aria-hidden="true" />{submitting ? "正在提交" : "提交研究任务"}</button></div>
  </form>;
}

function TaskScopeSelector({ draft, onDraft, sources, disabled }: { draft: GenerateSpec; onDraft(draft: GenerateSpec): void; sources: readonly SourceSnapshot[]; disabled: boolean }) {
  const [sourceRef, setSourceRef] = useState("");
  const [sectionName, setSectionName] = useState<string | null>(null);
  const [page, setPage] = useState(0);
  const source = sources.find(entry => entry.id === sourceRef) ?? sources[0];
  const sections = [...new Set(source?.blocks.map(block => block.section) ?? [])];
  const section = sectionName !== null && sections.includes(sectionName) ? sectionName : sections[0] ?? "";
  const blocks = source?.blocks.filter(block => block.section === section) ?? [];
  const lastPage = Math.max(0, Math.ceil(blocks.length / 40) - 1);
  const currentPage = Math.min(page, lastPage);
  const visible = blocks.slice(currentPage * 40, (currentPage + 1) * 40);
  const checked = (kind: ScopeKind) => kind === "overview" ? draft.scope.overviewBlockIds : kind === "detail" ? draft.scope.detailBlockIds : draft.scope.allowedGapBlockIds;
  const change = (kind: ScopeKind, ids: readonly string[], selected: boolean) => onDraft(changeTaskScope(draft, sources, kind, ids, selected));
  return <fieldset className="rr-form-section rr-scope-selector" disabled={disabled}><legend>来源与研究范围</legend>
    {!source ? <p className="rr-caption">尚无可选择的原文来源。</p> : <>
      <div className="rr-form-grid"><label>来源<select value={source.id} onChange={event => { setSourceRef(event.target.value); setSectionName(null); setPage(0); }}>{sources.map(entry => <option key={entry.id} value={entry.id}>{entry.title}</option>)}</select></label><label>章节或提取节<select value={section} onChange={event => { setSectionName(event.target.value); setPage(0); }}>{sections.map(name => <option key={name} value={name}>{name || "未命名节"}</option>)}</select></label></div>
      <p className="rr-source-version rr-caption">来源版本：{source.version}</p>
      <div className="rr-scope-bulk" aria-label="当前章节批量选择">{([{ id: "overview", label: "总纲" }, { id: "detail", label: "详细" }, { id: "gap", label: "允许缺口" }] as const).map(option => {
        const eligible = option.id === "gap" ? blocks.filter(block => !block.required && draft.scope.detailBlockIds.includes(block.id)) : blocks;
        const count = eligible.filter(block => checked(option.id).includes(block.id)).length;
        return <label key={option.id} className="rr-checkbox"><input type="checkbox" checked={eligible.length > 0 && count === eligible.length} aria-checked={count > 0 && count < eligible.length ? "mixed" : undefined} disabled={!eligible.length} onChange={event => change(option.id, eligible.map(block => block.id), event.target.checked)} />{option.label}选中本节</label>;
      })}</div>
      <ol className="rr-scope-blocks" start={currentPage * 40 + 1}>{visible.map(block => <li key={block.id}><div className="rr-scope-block-copy"><strong>{block.id}{block.page !== null ? ` · 第 ${block.page} 页` : ""} · {block.required ? "必需块" : "可选块"}</strong><span>{Array.from(block.text).slice(0, 160).join("") || "无可读文字"}{Array.from(block.text).length > 160 ? "…" : ""}</span>{block.quality === "unreadable" ? <span className="rr-capability-note">不可读</span> : null}</div><div className="rr-scope-block-checks"><label className="rr-checkbox"><input type="checkbox" aria-label={`${block.id} 总纲`} checked={draft.scope.overviewBlockIds.includes(block.id)} onChange={event => change("overview", [block.id], event.target.checked)} />总纲</label><label className="rr-checkbox"><input type="checkbox" aria-label={`${block.id} 详细`} checked={draft.scope.detailBlockIds.includes(block.id)} onChange={event => change("detail", [block.id], event.target.checked)} />详细</label><label className="rr-checkbox"><input type="checkbox" aria-label={`${block.id} 允许缺口`} disabled={block.required || !draft.scope.detailBlockIds.includes(block.id)} checked={draft.scope.allowedGapBlockIds.includes(block.id)} onChange={event => change("gap", [block.id], event.target.checked)} />允许缺口</label></div></li>)}</ol>
      <div className="rr-scope-pagination"><span className="rr-caption">本节 {blocks.length} 块 · 第 {currentPage + 1} / {lastPage + 1} 页</span><button type="button" className="rr-icon-button" title="上一页范围" aria-label="上一页范围" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}><ChevronLeft size={16} /></button><button type="button" className="rr-icon-button" title="下一页范围" aria-label="下一页范围" disabled={currentPage >= lastPage} onClick={() => setPage(currentPage + 1)}><ChevronRight size={16} /></button></div>
      <p className="rr-caption">总纲 {draft.scope.overviewBlockIds.length} 块 · 详细 {draft.scope.detailBlockIds.length} 块 · 允许缺口 {draft.scope.allowedGapBlockIds.length} 块</p>
    </>}
  </fieldset>;
}
