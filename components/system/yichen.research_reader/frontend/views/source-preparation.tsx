import { useState } from "react";
import { AlertCircle, BookOpenCheck, ChevronLeft, ChevronRight, FileSearch, FolderOpen, Save, X } from "lucide-react";
import type { ReadingMode } from "../domain/types.js";
import type { PreparedReadingSource } from "../source-reader.js";
import { AI_UNAVAILABLE, type ReaderSnapshot, type ResearchReaderController } from "../controller.js";
import { ReadingTaskForm } from "./task-form.js";

export function PreparedSourcePanel({ source, onClear }: { source: PreparedReadingSource | null; onClear(): void }) {
  const [selected, setSelected] = useState(0);
  if (!source) return null;
  const index = Math.min(selected, source.source.blocks.length - 1);
  const block = source.source.blocks.at(index);
  return <section className="rr-source-preparation" aria-label="待研读原文">
    <header className="rr-section-heading"><div><h2>{source.source.title}</h2><p className="rr-caption">待研读原文 · {source.format.toUpperCase()} · {source.pageCount} 页或节</p></div><button type="button" className="rr-icon-button" title="移除待研读原文" aria-label="移除待研读原文" onClick={onClear}><X size={16} /></button></header>
    <p className="rr-capability-note">尚未生成研究、对白或课件。</p>
    {source.warnings.length ? <details className="rr-disclosure"><summary>提取诊断 · {source.warnings.length}</summary><ul className="rr-plain-list">{source.warnings.map((warning, ordinal) => <li key={`${ordinal}-${warning.slice(0, 40)}`}>{warning}</li>)}</ul></details> : null}
    <div className="rr-source-position"><button type="button" className="rr-icon-button" title="上一文本块" aria-label="上一文本块" disabled={index === 0} onClick={() => setSelected(index - 1)}><ChevronLeft size={16} /></button><label>文本块 <input type="number" min={1} max={source.source.blocks.length} value={index + 1} onChange={(event) => setSelected(Math.max(0, Math.min(source.source.blocks.length - 1, Math.trunc(Number(event.target.value) || 1) - 1)))} /></label><span>/ {source.source.blocks.length}</span><button type="button" className="rr-icon-button" title="下一文本块" aria-label="下一文本块" disabled={index + 1 >= source.source.blocks.length} onClick={() => setSelected(index + 1)}><ChevronRight size={16} /></button><span className="rr-caption">{block?.section}</span></div>
    <pre className="rr-prepared-text rr-reading-text">{block?.text || "此处没有可提取文字，未执行 OCR。"}</pre>
  </section>;
}

export function EmptyReadingWorkspace({ state, controller }: { state: ReaderSnapshot; controller: ResearchReaderController }) {
  const modes: { id: ReadingMode; title: string }[] = [{ id: "academic", title: "学术文章" }, { id: "textbook", title: "教科书" }, { id: "novel", title: "小说" }];
  return <div className="research-reader-component"><header className="rr-app-header"><div className="rr-brand"><BookOpenCheck size={23} /><strong>研读剧场</strong></div></header><main className="rr-main rr-start-workspace">
    <div className="rr-page-heading"><h1>{state.preparedSource ? "待研读原文" : "阅读材料"}</h1></div>
    {state.error ? <div className="rr-alert rr-error" role="alert"><AlertCircle size={17} /><span>{state.error}</span></div> : null}
    <div className="rr-start-actions"><button type="button" className="rr-button rr-primary" disabled={state.busy} onClick={() => { void controller.importPackage(); }}><FolderOpen size={17} />导入阅读包</button><button type="button" className="rr-button" disabled={state.busy} onClick={() => { void controller.prepareSource(); }}><FileSearch size={17} />选择研读原文</button><label className="rr-demo-selector">合成示例<select aria-label="打开合成示例" value="" disabled={state.busy} onChange={(event) => { const mode = modes.find((entry) => entry.id === event.target.value); if (mode) controller.useDemo(mode.id); }}><option value="">选择示例</option>{modes.map((mode) => <option key={mode.id} value={mode.id}>{mode.title}</option>)}</select></label></div>
    {state.busy ? <div className="rr-busy" role="status">{state.sourceProgress ? `正在预读 · ${state.sourceProgress.phase}` : "正在处理文件操作"}<button type="button" className="rr-icon-button" title="取消原文预读" aria-label="取消原文预读" onClick={controller.cancelSource}><X size={16} /></button></div> : null}
    <PreparedSourcePanel source={state.preparedSource} onClear={controller.clearPreparedSource} />
    {state.preparedSource ? <section className="rr-start-task" aria-label="研究任务草稿"><h2>研究任务</h2><ReadingTaskForm draft={state.taskDraft} onDraft={controller.setTaskDraft} sources={[state.preparedSource.source]} availability={controller.aiAvailability()} busy={state.busy} onGenerate={controller.generate} /></section> : <p className="rr-capability-note">{AI_UNAVAILABLE}</p>}
    {state.storageState === "failed" ? <button type="button" className="rr-button" onClick={() => { void controller.retrySave().catch(() => undefined); }}><Save size={16} />重试现场暂存</button> : null}
  </main><footer className="rr-app-footer"><span>{state.storageState === "saved" ? "实例现场已暂存" : state.storageState === "pending" ? "实例现场待暂存" : "实例暂存未确认"}</span></footer></div>;
}
