import { BookOpen, BookOpenCheck, Check, CircleHelp, FileText, FolderOpen, GraduationCap, LayoutDashboard, Library, Settings2, Sparkles, Download, AlertCircle, FileSearch, Save, X } from "lucide-react";
import { getCoverage, getPlayerView, getSlideView, projectReadingPackage } from "./domain/index.js";
import type { ReaderPage, ReadingProjection } from "./domain/types.js";
import type { ResearchReaderViewProps } from "./views/contracts.js";
import { MODE_LABELS, StatusTag } from "./views/content.js";
import { OverviewPage } from "./views/overview.js";
import { CoursewarePage, VisualNovelPage } from "./views/reader.js";
import { ReferencesPage, ResearchPage, SourcePage } from "./views/research.js";
import { SettingsPage } from "./views/workspace.js";
import { QuestionsPage } from "./views/questions.js";
import { PreparedSourcePanel } from "./views/source-preparation.js";
import { ChatSidebar } from "./views/chat-sidebar.js";

const PAGES = [
  { id: "overview", label: "阅读总览", icon: LayoutDashboard },
  { id: "visual_novel", label: "视觉小说", icon: BookOpen },
  { id: "courseware", label: "课堂课件", icon: GraduationCap },
  { id: "source", label: "原文回查", icon: FileText },
  { id: "research", label: "研究脉络", icon: Sparkles },
  { id: "references", label: "相关文献", icon: Library },
  { id: "settings", label: "阅读设置", icon: Settings2 },
] as const;

export interface ReaderPageProps extends ResearchReaderViewProps {
  projection: ReadingProjection;
  onEvidence(id: string): void;
}

export function ResearchReaderView(props: ResearchReaderViewProps) {
  const { package: pkg, session, page, busy, error } = props;
  const projection = projectReadingPackage(pkg, session);
  const coverage = getCoverage(pkg);
  const player = getPlayerView(pkg, session);
  const slide = getSlideView(pkg, session);
  const { selectedEvidence, questionDraft, taskDraft } = props;
  const onEvidence = (id: string) => { props.onSelectEvidence(id); props.onNavigate("source"); };
  const shared: ReaderPageProps = { ...props, projection, onEvidence };
  const activeUnit = projection.units.find((unit) => unit.id === (page === "courseware" ? slide.slide?.unitId : session.unitId));
  const settings = session.settings;
  const activePage = PAGES.find((entry) => entry.id === page) ?? PAGES[0];
  let content;
  switch (page) {
    case "overview": content = <OverviewPage {...shared} coverage={coverage} draft={taskDraft} onDraft={props.onTaskDraft} />; break;
    case "visual_novel": content = <VisualNovelPage {...shared} player={player} />; break;
    case "courseware": content = <CoursewarePage {...shared} slideView={slide} />; break;
    case "source": content = <><PreparedSourcePanel source={props.preparedSource} onClear={props.onClearSource} /><SourcePage {...shared} evidenceId={selectedEvidence} onSelectEvidence={props.onSelectEvidence} /></>; break;
    case "research": content = <ResearchPage {...shared} />; break;
    case "references": content = <ReferencesPage {...shared} />; break;
    case "questions": content = props.ordinaryChat ? <ChatSidebar {...props.ordinaryChat} /> : <QuestionsPage {...shared} draft={questionDraft} onDraft={props.onQuestionDraft} />; break;
    case "settings": content = <SettingsPage {...shared} />; break;
  }

  return <div className="research-reader-component" data-contrast={settings.highContrast ? "high" : "normal"} data-motion={settings.reducedMotion ? "reduced" : "normal"} data-font={settings.fontSize} data-leading={settings.lineHeight}>
    <header className="rr-app-header">
      <div className="rr-brand"><BookOpenCheck size={23} aria-hidden="true" /><div><strong>研究阅读</strong><span>{MODE_LABELS.get(projection.meta.mode)}</span></div></div>
      <div className="rr-header-document"><span title={projection.meta.title}>{projection.meta.title}</span>{projection.meta.synthetic ? <StatusTag tone="warning">合成示例</StatusTag> : <StatusTag>版本 {projection.meta.revision}</StatusTag>}</div>
      <div className="rr-header-actions"><button type="button" className="rr-icon-button" title="选择研读原文" aria-label="选择研读原文" onClick={() => { void props.onPrepareSource(); }} disabled={busy}><FileSearch size={18} aria-hidden="true" /></button><button type="button" className="rr-icon-button" title="导入阅读包 JSON" aria-label="导入阅读包 JSON" onClick={() => { void props.onImport(); }} disabled={busy}><FolderOpen size={18} aria-hidden="true" /></button><button type="button" className="rr-icon-button" title="导出阅读包与进度 JSON" aria-label="导出阅读包与进度 JSON" onClick={() => { void props.onExport(); }} disabled={busy}><Download size={18} aria-hidden="true" /></button>{props.storageState === "failed" ? <button type="button" className="rr-icon-button" title="重试现场暂存" aria-label="重试现场暂存" disabled={busy} onClick={() => { void props.onRetrySave().catch(() => undefined); }}><Save size={18} aria-hidden="true" /></button> : null}</div>
    </header>
    <div className="rr-app-body">
      <nav className="rr-navigation" aria-label="研究阅读视图">{PAGES.map(({ id, label, icon: Icon }) => <button type="button" key={id} aria-current={page === id ? "page" : undefined} onClick={() => props.onNavigate(id as ReaderPage)} title={label}><Icon size={18} aria-hidden="true" /><span>{label}</span></button>)}</nav>
      <main className={`rr-main rr-page-${page}`} aria-label={activePage.label}>
        {error ? <div className="rr-alert rr-error" role="alert"><AlertCircle size={17} aria-hidden="true" /><span>{error}</span></div> : null}
        {props.lastExportPath ? <p className="rr-export-location" role="status"><Check size={17} aria-hidden="true" /><span>最近导出：{props.lastExportPath}</span></p> : null}
        {busy ? <div className="rr-busy" role="status">{props.sourceProgress ? `正在预读 · ${props.sourceProgress.phase}` : "正在处理文件操作"}<button type="button" className="rr-icon-button" title="取消原文预读" aria-label="取消原文预读" onClick={props.onCancelSource}><X size={16} /></button></div> : null}
        {content}
      </main>
      {props.ordinaryChat && page !== "questions" ? <ChatSidebar {...props.ordinaryChat} /> : null}
    </div>
    <footer className="rr-app-footer"><span>{activeUnit?.title ?? "尚未选定学习单元"}</span><span>{props.storageState === "saved" ? "实例现场已暂存" : props.storageState === "pending" ? "实例现场待暂存" : "实例暂存未确认"}<span className="rr-footer-divider">·</span>{projection.meta.synthetic ? "人工编写的合成材料 · 不代表真实研究" : `来源快照 ${projection.meta.sourceVersions.length} 份`}<span className="rr-footer-divider">·</span>{session.bookmarks.length} 个书签</span></footer>
  </div>;
}
