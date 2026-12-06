import { useEffect, useRef, useState } from "react";
import { Archive, ChevronDown, ChevronLeft, Download, History, RefreshCw } from "lucide-react";
import { canDisplayQuestion } from "../question-state.js";
import type { ManagedReaderTaskEntry, ReaderTaskHistoryReference } from "../task-owner-state.js";
import type { ReaderTaskHistoryPage } from "../task-history.js";
import type { ReaderPageProps } from "../view.js";
import { ContentBlocks, StatusTag } from "./content.js";

const label = (entry: ManagedReaderTaskEntry) => entry.businessDelivery ? "交付已确认" : entry.releaseKind === "unused" ? "未提交"
  : entry.interruption !== null ? "已中断，交付未确认" : entry.consumption !== "pending" ? "交付待确认" : "任务处理中";

export function TaskHistoryPanel(props: ReaderPageProps) {
  const taskHistory = props.taskHistory;
  const [page, setPage] = useState<ReaderTaskHistoryPage | null>(null);
  const [pageReference, setPageReference] = useState<ReaderTaskHistoryReference | null>(null);
  const [pending, setPending] = useState(false), [notice, setNotice] = useState<string | null>(null);
  const [evidence, setEvidence] = useState<{ requestRef: string; id: string } | null>(null);
  const generation = useRef(0);
  useEffect(() => () => { generation.current += 1; }, []);
  if (!taskHistory) return null;
  const load = async (reference: ReaderTaskHistoryReference | null) => {
    const current = ++generation.current; setPending(true); setNotice(null);
    try { const loaded = await taskHistory.load(reference); if (generation.current === current) { setPage(loaded); setPageReference(reference); } }
    catch { if (generation.current === current) setNotice("历史记录未能读回，原任务材料未改变。"); }
    finally { if (generation.current === current) setPending(false); }
  };
  const archive = async () => {
    const current = ++generation.current; setPending(true); setNotice(null);
    try { const count = await taskHistory.archive(); if (generation.current === current) { setPage(null); setPageReference(null); setNotice(count ? `已归档 ${count} 条记录。` : "当前没有可归档记录。"); } }
    catch { if (generation.current === current) setNotice("归档尚未确认，原索引仍保留。请重试现场暂存。"); }
    finally { if (generation.current === current) setPending(false); }
  };
  const entries = page ? page.records.map(item => item.entry) : taskHistory.owner.entries;
  return <section className="rr-task-history" aria-label="任务与历史记录" aria-busy={pending}>
    <div className="rr-section-heading"><h2><History size={18} aria-hidden="true" />任务与历史记录</h2><div className="rr-button-row">
      <button type="button" className="rr-icon-button" title="归档可结清任务记录" aria-label="归档可结清任务记录" disabled={props.busy || pending || !taskHistory.owner.entries.length} onClick={() => { void archive(); }}><Archive size={17} aria-hidden="true" /></button>
      <button type="button" className="rr-icon-button" title="打开最新历史页" aria-label="打开最新历史页" disabled={pending || !taskHistory.owner.history} onClick={() => { void load(taskHistory.owner.history); }}><History size={17} aria-hidden="true" /></button>
      <button type="button" className="rr-icon-button" title="显示当前任务记录" aria-label="显示当前任务记录" disabled={pending || page === null} onClick={() => { generation.current += 1; setPage(null); setPageReference(null); setNotice(null); }}><RefreshCw size={17} aria-hidden="true" /></button>
    </div></div>
    <div className="rr-scope-pagination"><span className="rr-caption">{page ? `本实例历史页 ${page.sequence} · ${page.records.length} 条` : `本实例当前记录 · ${entries.length} 条`}</span>
      {page ? <button type="button" className="rr-icon-button" title="读取更早历史页" aria-label="读取更早历史页" disabled={pending || !page.previous} onClick={() => { void load(page.previous); }}><ChevronLeft size={17} aria-hidden="true" /></button> : null}
    </div>
    {notice ? <p role="status" className="rr-caption">{notice}</p> : null}
    {pending ? <p role="status" className="rr-caption">正在读取或保存历史记录</p> : null}
    {!entries.length ? <p className="rr-caption">暂无任务记录。</p> : <ol className="rr-task-history-list">{entries.map(entry => {
      const question = page?.records.find(item => item.entry.requestRef === entry.requestRef)?.question;
      const visible = question ? canDisplayQuestion(question, props.package, props.session) : false;
      const cite = evidence?.requestRef === entry.requestRef ? question?.answer?.newEvidenceRows.find(row => row.id === evidence.id)
        ?? (question?.context.packageRevision === props.package.meta.revision ? props.projection.evidence.find(row => row.id === evidence.id) : undefined) : undefined;
      const onEvidence = (id: string) => setEvidence({ requestRef: entry.requestRef, id });
      return <li key={entry.requestRef}><details className="rr-disclosure"><summary><span>{entry.kind === "reading" ? "研读生成" : "随读提问"}</span><StatusTag tone={entry.businessDelivery ? "success" : entry.interruption ? "warning" : "neutral"}>{label(entry)}</StatusTag><ChevronDown size={16} className="rr-disclosure-arrow" aria-hidden="true" /></summary>
        <dl className="rr-fact-list"><div><dt>请求</dt><dd>{entry.requestRef}</dd></div><div><dt>结果</dt><dd>{entry.consumption === "accepted" ? "已接纳" : entry.consumption === "quarantined" ? "已隔离" : "未确认接纳"}</dd></div><div><dt>运行释放</dt><dd>{entry.releaseKind !== null ? "已确认" : "未证实"}</dd></div>{entry.interruption ? <div><dt>中断</dt><dd>{entry.interruption === "application_restart" ? "应用重新启动" : "工作台异常换代"}</dd></div> : null}</dl>
        {question?.correctionReference && pageReference && taskHistory.exportCorrection ? <div className="rr-button-row"><button type="button" className="rr-icon-button" title="导出历史纠错候选包" aria-label="导出历史纠错候选包" disabled={pending || props.busy} onClick={() => { void taskHistory.exportCorrection!(pageReference, entry.requestRef); }}><Download size={17} aria-hidden="true" /></button></div> : null}
        {question && visible ? <div className="rr-history-answer"><h3>{question.question}</h3>{question.answer ? <>
          <ContentBlocks blocks={question.answer.answerBlocks} onEvidence={onEvidence} />
          {question.answer.assumptions.length ? <ul className="rr-plain-list">{question.answer.assumptions.map((text, index) => <li key={`${index}-${text}`}>{text}</li>)}</ul> : null}
          {question.answer.optionalSceneRows.map(scene => <details className="rr-disclosure" key={scene.id}><summary>{scene.title}</summary>{scene.beats.map(beat => <ContentBlocks key={beat.id} blocks={beat.body} onEvidence={onEvidence} />)}</details>)}
          {question.answer.optionalSlideRows.map(slide => <details className="rr-disclosure" key={slide.id}><summary>{slide.title}</summary><ContentBlocks blocks={slide.body} onEvidence={onEvidence} /></details>)}
          {evidence?.requestRef === entry.requestRef ? <div className="rr-answer-evidence" role="region" aria-label="历史回答证据">{cite ? <><h3>{cite.supportsWhat}</h3>{cite.shortQuote ? <blockquote>{cite.shortQuote}</blockquote> : null}<ul className="rr-plain-list">{cite.limitations.map((text, index) => <li key={`${index}-${text}`}>{text}</li>)}</ul></> : <p className="rr-caption">原证据不在此历史回答及其当前可核基线内。</p>}</div> : null}
          {question.answer.correctionCandidate || question.correctionReference ? <p className="rr-caption">纠错候选已保留，未从历史记录自动应用。</p> : null}
        </> : <p className="rr-caption">没有已确认的回答内容。</p>}</div> : question ? <p className="rr-caption">该历史问题不属于当前包、世界或披露范围。</p> : null}
      </details></li>;
    })}</ol>}
  </section>;
}
