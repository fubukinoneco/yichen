import { useState } from "react";
import { AlertCircle, ChevronLeft, ChevronRight, CircleHelp, FileText, LockKeyhole, MessageSquare, Send, Trash2 } from "lucide-react";
import { canDisplayQuestion, compatibleQuestion, QUESTION_OUTPUTS, type QuestionOptions } from "../question-state.js";
import type { ReaderPageProps } from "../view.js";
import { EmptyState, StatusTag } from "./content.js";
import { ReadingAnswerView } from "./reading-answer.js";
import { TaskHistoryPanel } from "./task-history.js";
import { presentReaderTaskSubmission } from "./task-submission.js";

const STATUS_LABELS = new Map(Object.entries({ draft: "草稿", blocked: "未提交", submitted: "已提交工作台", answered: "已有回答", failed: "处理失败" }));

export function QuestionsPage({ draft, onDraft, ...props }: ReaderPageProps & { draft: string; onDraft(text: string): void }) {
  const [submissionError, setSubmissionError] = useState<string | null>(null);
  const p = props.projection;
  const options = props.questionOptions;
  const update = (patch: Partial<QuestionOptions>) => props.onQuestionOptions({ ...options, ...patch });
  const unit = p.units.find(entry => entry.id === props.session.unitId);
  const scene = p.scenes.find(entry => entry.id === props.session.sceneId);
  const slide = p.slides.find(entry => entry.id === props.session.slideId);
  const prior = props.questions.filter(entry => entry.answer && compatibleQuestion(entry, props.package) && canDisplayQuestion(entry, props.package, props.session));
  const selected = props.questions.find(entry => entry.id === props.selectedQuestionId) ?? props.questions.at(-1);
  const canAsk = props.availability.questions && !props.busy && !!draft.trim();
  return <div className="rr-page-flow">
    <div className="rr-page-heading"><div><h1>随读提问</h1><p>阅读包修订 {p.meta.revision} · 披露上限 {props.session.revealBoundary}</p></div><CircleHelp size={25} aria-hidden="true" /></div>
    <div className="rr-question-layout"><section className="rr-question-composer"><h2>本窗口问题草稿</h2><form onSubmit={event => { event.preventDefault(); if (canAsk) void presentReaderTaskSubmission(() => props.onAsk(draft.trim()), setSubmissionError); }}>
      <label>问题<textarea value={draft} rows={5} maxLength={6000} placeholder="这个结论在哪些条件下不成立？" onChange={event => onDraft(event.target.value)} /></label>
      <div className="rr-draft-count"><span>{Array.from(draft).length} / 6000</span><button type="button" className="rr-icon-button" title="清空问题草稿" aria-label="清空问题草稿" disabled={!draft || props.busy} onClick={() => onDraft("")}><Trash2 size={16} aria-hidden="true" /></button></div>
      <fieldset className="rr-form-section" disabled={props.busy}><legend>回答要求</legend>
        <div className="rr-form-grid"><label>解释深度<select value={options.depth} onChange={event => update({ depth: event.target.value as QuestionOptions["depth"] })}><option value="intuitive">直观</option><option value="standard">标准</option><option value="rigorous">严格</option></select></label><label>关联呈现位置<select value={options.presentation} disabled={!options.includeCurrentContext} onChange={event => update({ presentation: event.target.value as QuestionOptions["presentation"] })}><option value="visual_novel">视觉小说</option><option value="courseware">课堂课件</option><option value="source">原文回查</option><option value="research">研究脉络</option></select></label></div>
        <label className="rr-checkbox"><input type="checkbox" checked={options.includeCurrentContext} onChange={event => update({ includeCurrentContext: event.target.checked })} />附带当前位置、选择与练习记录</label>
        <div className="rr-question-outputs" role="group" aria-label="问题输出目标">{QUESTION_OUTPUTS.map(output => <label key={output.id} className="rr-checkbox"><input type="checkbox" checked={options.outputTargets.includes(output.id)} disabled={options.outputTargets.length === 1 && options.outputTargets.includes(output.id)} onChange={event => update({ outputTargets: event.target.checked ? [...options.outputTargets, output.id] : options.outputTargets.filter(id => id !== output.id) })} />{output.label}</label>)}</div>
      </fieldset>
      <QuestionSpanSelection {...props} />
      {prior.length ? <fieldset className="rr-form-section" disabled={props.busy}><legend>附带既有回答</legend><div className="rr-question-prior">{prior.map(entry => <label className="rr-checkbox" key={entry.id}><input type="checkbox" checked={options.selectedPriorAnswerRefs.includes(entry.answer!.id)} onChange={event => update({ selectedPriorAnswerRefs: event.target.checked ? [...options.selectedPriorAnswerRefs, entry.answer!.id] : options.selectedPriorAnswerRefs.filter(id => id !== entry.answer!.id) })} /><span>{entry.question}</span></label>)}</div></fieldset> : null}
      <div className="rr-question-context"><h3><FileText size={16} aria-hidden="true" />发送范围预览</h3><dl className="rr-fact-list">
        <div><dt>阅读包</dt><dd>{p.meta.title} · 修订 {p.meta.revision}</dd></div><div><dt>当前位置</dt><dd>{options.includeCurrentContext ? `${unit?.title ?? "未选定"} · ${options.presentation === "courseware" ? slide?.title ?? "未选定课件" : options.presentation === "visual_novel" ? scene?.title ?? "未选定场景" : options.presentation === "source" ? "原文回查" : "研究脉络"}` : "不附带位置、路线历史或练习尝试"}</dd></div>
        <div><dt>来源</dt><dd>{p.sources.length} 份 · {p.sources.reduce((count, source) => count + source.blocks.length, 0)} 个已披露块</dd></div><div><dt>明确选区</dt><dd>{options.selectedSpanRefs.length} 个原文片段</dd></div><div><dt>既有回答</dt><dd>{options.selectedPriorAnswerRefs.length} 条明确选择</dd></div><div><dt>读者画像</dt><dd>{props.taskDraft.level || "未填写"} · {props.taskDraft.language || "未填写"} · 已有知识 {props.taskDraft.priorKnowledge.filter(value => value.trim()).length} 项</dd></div><div><dt>披露上限</dt><dd>{props.session.revealBoundary} · 仅本包，不附加待研读原文或其他材料</dd></div>
      </dl></div>
      {submissionError ? <div className="rr-alert rr-error" role="alert"><AlertCircle size={17} aria-hidden="true" /><span>{submissionError}</span></div> : null}
      <div className="rr-form-footer"><p className="rr-capability-note"><LockKeyhole size={16} aria-hidden="true" />{props.availability.reason}</p><button type="submit" className="rr-button rr-primary" disabled={!canAsk}><Send size={16} aria-hidden="true" />提交问题</button></div>
    </form></section>
    <aside className="rr-question-records"><h2><MessageSquare size={18} aria-hidden="true" />问题记录</h2>{props.questions.length ? <ol>{props.questions.map(entry => {
      const visible = canDisplayQuestion(entry, props.package, props.session);
      return <li key={entry.id}><StatusTag tone={entry.status === "failed" || entry.status === "blocked" || !compatibleQuestion(entry, props.package) ? "warning" : entry.status === "answered" ? "success" : "neutral"}>{compatibleQuestion(entry, props.package) ? STATUS_LABELS.get(entry.status) : "旧版本回答"}</StatusTag><button type="button" className="rr-question-record-button" aria-pressed={selected?.id === entry.id} onClick={() => props.onSelectQuestion(entry.id)}>{visible ? entry.question : "当前包、世界或披露上限不适用的历史问题"}</button><p className="rr-caption">修订 {entry.context.packageRevision} · {entry.context.outputTargets.map(target => QUESTION_OUTPUTS.find(output => output.id === target)?.label).join("、")}</p></li>;
    })}</ol> : <EmptyState title="尚无已提交问题">当前草稿尚未提交。</EmptyState>}</aside></div>
    {selected ? <ReadingAnswerView key={selected.id} {...props} entry={selected} /> : null}
    <TaskHistoryPanel {...props} />
  </div>;
}

function QuestionSpanSelection(props: ReaderPageProps) {
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(0);
  const spans = props.projection.sources.flatMap(source => source.spans.map(span => ({ ...span, sourceTitle: source.title })));
  const filtered = spans.filter(span => `${span.sourceTitle}\n${span.exactQuote}`.toLocaleLowerCase().includes(query.toLocaleLowerCase()));
  const lastPage = Math.max(0, Math.ceil(filtered.length / 30) - 1);
  const currentPage = Math.min(page, lastPage);
  return <details className="rr-disclosure rr-question-spans"><summary>原文选区 · 已选 {props.questionOptions.selectedSpanRefs.length}</summary>{spans.length ? <>
    <label className="rr-field-label">查找原文片段<input type="search" value={query} maxLength={200} onChange={event => { setQuery(event.target.value); setPage(0); }} /></label>
    <div className="rr-span-options">{filtered.slice(currentPage * 30, (currentPage + 1) * 30).map(span => <label key={span.id} className="rr-checkbox"><input type="checkbox" disabled={props.busy} checked={props.questionOptions.selectedSpanRefs.includes(span.id)} onChange={event => props.onQuestionOptions({ ...props.questionOptions, selectedSpanRefs: event.target.checked ? [...props.questionOptions.selectedSpanRefs, span.id] : props.questionOptions.selectedSpanRefs.filter(id => id !== span.id) })} /><span><strong>{span.sourceTitle} · {span.blockId}</strong><span>{span.exactQuote}</span></span></label>)}</div>
    <div className="rr-scope-pagination"><span className="rr-caption">{filtered.length} 个片段 · 第 {currentPage + 1} / {lastPage + 1} 页</span><button type="button" className="rr-icon-button" title="上一页片段" aria-label="上一页片段" disabled={!currentPage} onClick={() => setPage(currentPage - 1)}><ChevronLeft size={16} /></button><button type="button" className="rr-icon-button" title="下一页片段" aria-label="下一页片段" disabled={currentPage >= lastPage} onClick={() => setPage(currentPage + 1)}><ChevronRight size={16} /></button></div>
  </> : <p className="rr-caption">当前阅读包没有可选择的已披露原文片段。</p>}</details>;
}
