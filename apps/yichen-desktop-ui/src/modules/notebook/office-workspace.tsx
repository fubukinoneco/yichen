import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AlertCircle, Copy, Download, FileText, Pencil, Presentation, Save, Settings2, Sheet, X } from "lucide-react";
import type { NotebookViewProps } from "./NotebookView.js";
import type { useNotebook } from "./use-notebook.js";
import type { NativeOfficeDocument, OfficeDocumentKind, OfficeExportResult, OfficeImportedSource, OfficeImportResult, OfficeTextImportResult } from "../../tools/office/index.js";
import type { OfficePagedImportResult } from "../../tools/office/exchange/index.js";
import { encodeNativeOfficeDocument } from "../../tools/office/index.js";
import type { SafeRichDocument } from "../../tools/document-io/index.js";
import { requireStandardTextEditorTool } from "../../tools/standard-tools/text-editor.js";
import { sourceExtension } from "../../tools/document-capabilities/document-capabilities.js";
import { suggestedExportTarget } from "../../tools/document-io/suggested-export-name.js";
import { LibrarySurface } from "./workspace-chrome.js";
import { IconButton, Modal } from "./ui-controls.js";
import { OfficeRecoveryList } from "./office-recovery.js";
import { NotebookFileBar } from "./file-workspace.js";
import "./office-workspace.css";

const ExchangePanel = lazy(async () => {
  const exchange = await requireStandardTextEditorTool().loadOfficeExchange();
  return { default: (await exchange.loadExchangePanel()).ExchangePanel };
});
type ImportResult = OfficeImportResult | OfficeTextImportResult;

export function NotebookOfficeWorkspace({ book, presentation, onTitleChange, onImportFile }: NotebookViewProps & {
  book: ReturnType<typeof useNotebook>;
  onImportFile?: (() => void) | undefined;
}) {
  const office = book.office;
  const host = useRef<HTMLDivElement>(null);
  const [busy, setBusy] = useState(false), [notice, setNotice] = useState("");
  const [panel, setPanel] = useState<"document" | "exchange">("document");
  const [exchangeDocument, setExchangeDocument] = useState<NativeOfficeDocument | null>(null);
  const [dialog, setDialog] = useState<"new" | "rename" | "copy" | "properties" | null>(null);
  const [pendingPaged, setPendingPaged] = useState<{ value: OfficePagedImportResult; original: OfficeTextImportResult } | null>(null);
  const [acceptedPagedLosses, setAcceptedPagedLosses] = useState<string[]>([]);
  const [newKind, setNewKind] = useState<OfficeDocumentKind>("workbook"), [title, setTitle] = useState("");
  const [acceptedSourceLosses, setAcceptedSourceLosses] = useState<string[]>([]);
  const full = presentation === "full", readOnly = presentation === "read";
  const library = full && book.currentBinding.kind === "library";
  const retained = book.controller.retainResource("office:import-delivery", () => ({
    targets: new WeakMap<ImportResult, string>(), last: null as { id: string; source: OfficeImportedSource } | null,
  }));
  const run = async (action: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true); setNotice("");
    try { await action(); } catch (error) { setNotice(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(false); }
  };
  useLayoutEffect(() => {
    if (library || !office || !host.current || !book.projectionLease?.isCurrent()) return;
    try { return book.controller.mountOfficeView(host.current, presentation, book.projectionLease); }
    catch (error) { setNotice(String(error)); }
  }, [book.controller, office?.sessionId, book.projectionLease, presentation, library]);
  useEffect(() => { if (office) onTitleChange?.(office.title); }, [office?.title, onTitleChange]);
  if (!office) return null;
  const source = office.source, sourceCanEdit = !source || (full && source.capabilities.actions.edit.enabled);
  const saveLabel = office.preparing ? "正在核验原文件写回" : office.saveStatus === "uncertain" ? "保存结果待确认" : book.saveState === "saving" ? "正在保存"
    : book.saveState === "conflict" ? "保存冲突" : book.saveState === "error" ? "保存未完成" : office.dirty ? "有未保存编辑" : source ? "原文件无待保存编辑" : "已保存";
  const canSave = !readOnly && !busy && !book.transitioning && !office.preparing && office.saveStatus !== "conflict" && office.saveStatus !== "saving"
    && (!source || source.capabilities.actions.save.enabled || !!office.pendingOperationId)
    && (office.dirty || !!office.pendingOperationId);
  const openNew = (kind: OfficeDocumentKind) => { setNewKind(kind); setTitle(kind === "workbook" ? "新工作簿" : "新演示文稿"); setDialog("new"); };
  const nativeImport = () => void run(async () => {
    const selected = await book.chooseNativeImport();
    if (selected) { await book.importNativeCopy(selected.bytes, selected.displayName); book.restoreCurrentBinding(); }
  });
  const exportNative = () => void run(async () => {
    const document = await book.readOfficeSnapshot();
    const name = suggestedExportTarget(document.title, "ycoffice").suggested_name;
    const result = await book.exportBytes(encodeNativeOfficeDocument(document), name, "application/vnd.yichen.office+json", "ycoffice");
    setNotice(result === "saved" ? "原生副本已保存。" : "已取消导出，当前文档未改变。");
  });
  const exportOffice = async (result: OfficeExportResult) => {
    const saved = await book.exportBytes(result.bytes, result.suggestedName, result.mime, result.profile.format);
    setNotice(saved === "saved" ? "格式副本已保存，原文件未被自动覆盖。" : "已取消导出，当前文档未改变。");
  };
  const imported = async (document: NativeOfficeDocument | SafeRichDocument, result: ImportResult) => {
    if (!("kind" in document)) {
      const exchange = await requireStandardTextEditorTool().loadOfficeExchange();
      const value = await exchange.createPagedDocumentFromOfficeText(result as OfficeTextImportResult);
      setPendingPaged({ value, original: result as OfficeTextImportResult }); setAcceptedPagedLosses([]);
      return;
    }
    const prior = retained.targets.get(result);
    if (prior) { await book.select(prior); await book.flush(); }
    else {
      const before = book.controller.getSnapshot().office?.sessionId;
      try { await book.importOffice(document); }
      finally {
        const accepted = book.controller.getSnapshot().office;
        if (accepted && accepted.sessionId !== before) {
          retained.targets.set(result, accepted.documentId); retained.last = { id: accepted.documentId, source: result.source };
        }
      }
    }
    book.restoreCurrentBinding(); setPanel("document");
  };
  const newPaged = (templateId?: string) => void run(async () => {
    if (templateId === "official.infinite-canvas") await book.add("无限画布", undefined, undefined, undefined, "canvas");
    else {
      const template = templateId ? book.templates.find((value) => value.id === templateId) : undefined;
      await book.add("未命名文档", template?.content, template?.page, template);
    }
  });
  return <div className={`app office-workspace notebook-office-workspace notebook-${presentation}`} data-office-kind={office.kind}
    data-office-dirty={office.dirty} data-office-composing={office.composing} aria-busy={busy || book.transitioning}>
    {full && <NotebookFileBar title={library ? "笔记本" : office.title} kind={office.kind === "workbook" ? "workbook" : "presentation"}
      home={library} onLibrary={book.showLibrary} onImportFile={onImportFile} actions={[
        { icon: FileText, label: "返回当前文档", onClick: () => { book.restoreCurrentBinding(); setPanel("document"); } },
        { icon: Download, label: "文件交换", onClick: () => void run(async () => {
          setExchangeDocument(await book.readOfficeSnapshot()); book.restoreCurrentBinding(); setPanel("exchange");
        }) },
        { icon: Pencil, label: "重命名 Office 文档", disabled: busy || book.transitioning || !sourceCanEdit || (!!source && source.format !== "native_office"), onClick: () => { setTitle(office.title); setDialog("rename"); } },
        { icon: Copy, label: "保存为库内新副本", disabled: busy || book.transitioning, onClick: () => { setTitle(`${office.title} 副本`); setAcceptedSourceLosses([]); setDialog("copy"); } },
        { icon: Download, label: "导出 Office 原生副本", disabled: busy || book.transitioning, onClick: exportNative },
        { icon: Settings2, label: "Office 文档属性", onClick: () => setDialog("properties") },
      ]}>
        <span className={`save-indicator ${book.saveState}`} role="status">{saveLabel}</span>
        <IconButton icon={Save} label={office.pendingOperationId ? "确认 Office 保存结果" : "保存 Office 文档"} disabled={!canSave} onClick={() => void run(book.flush)} />
    </NotebookFileBar>}
    <main className="workspace notebook-office-main">
      {library ? <LibrarySurface docs={book.docs} officeDocs={book.officeDocs} activeId={source ? "" : office.documentId}
        officeRecovery={<OfficeRecoveryList drafts={book.officeRecoveryDrafts} disabled={busy || book.transitioning} onRecover={book.recoverDraft} />}
        templates={book.templates} templateWarnings={book.templateWarnings} templatesLoading={book.templatesLoading}
        onRetryTemplates={() => void run(book.refreshTemplates)} onOpenDoc={(id) => void run(async () => { await book.select(id); book.restoreCurrentBinding(); })}
        onNew={newPaged} onNewOffice={openNew} onImportFile={onImportFile} onOpenSnapshot={nativeImport} onSettings={() => setDialog("properties")} settingsLabel="文档属性"
        onOpenOriginalSource={() => void run(book.openOriginalSource)} openingOriginalSource={busy || book.openingOriginalSource}
        onDeleteTemplate={(id) => void run(() => book.deleteTemplate(id))}
        canSaveTemplate={false} onReturn={book.restoreCurrentBinding} currentDocument={{ title: office.title }}
        currentSourceLabel={source ? `原文件：${source.displayName}` : "当前身份文档库"} currentFlowTitle={office.kind === "workbook" ? "工作簿" : "演示文稿"} saveLabel={saveLabel}
        onProperties={() => setDialog("properties")} onExport={exportNative} onSave={() => void run(book.flush)} canSave={canSave} />
        : <section className="notebook-office-editor" aria-label="Office 文档工作区">
          {!full && <header className="notebook-office-heading"><div>{office.kind === "workbook" ? <Sheet size={18} /> : <Presentation size={18} />}
            <strong title={office.title}>{office.title}</strong><span>{office.kind === "workbook" ? "工作簿" : "演示文稿"}</span></div>
            <div className="notebook-office-commands" role="toolbar" aria-label="文档命令">
              {!readOnly && <IconButton icon={Save} label={office.pendingOperationId ? "确认 Office 保存结果" : "保存 Office 文档"} disabled={!canSave} onClick={() => void run(book.flush)} />}
              <IconButton icon={Download} label="导出 Office 原生副本" disabled={busy || book.transitioning} onClick={exportNative} />
            </div>
          </header>}
          {(notice || book.error) && <div className="notebook-office-notice" role="status"><AlertCircle size={16} /><span>{notice || book.error}</span>
            {notice && <IconButton icon={X} label="关闭 Office 提示" onClick={() => setNotice("")} />}</div>}
          {source && <div className="notebook-office-source-state"><span>{source.displayName} · {sourceCanEdit && !readOnly ? "原文件编辑" : "只读"}</span>
            {full && source.format === "xlsx" && source.writeAuthorized && !source.capabilities.actions.edit.enabled && <button type="button" disabled={busy || office.preparing || book.transitioning || !!office.pendingOperationId}
              onClick={() => void run(book.enableOfficeSourceWriteBack)}><Pencil size={14} />核验原处编辑</button>}
            {(office.dirty || office.pendingOperationId) && <strong role="status">源草稿未持久化，重启后无法恢复未保存编辑。</strong>}
            {source.losses.length > 0 && <details><summary>格式查看差异（{source.losses.length}）</summary>{source.losses.map((loss, index) => <p key={index}>{loss.message}<small>{loss.location}</small></p>)}</details>}
            {source.warnings.length > 0 && <details><summary>原处写回范围</summary>{source.warnings.map((warning, index) => <p key={index}>{warning}</p>)}</details>}
          </div>}
          {full && <OfficeRecoveryList drafts={book.officeRecoveryDrafts} disabled={busy || book.transitioning} onRecover={book.recoverDraft} />}
          {panel === "exchange" && full && <div className="notebook-office-exchange"><Suspense fallback={<p role="status">正在打开文件交换…</p>}>
            <ExchangePanel document={exchangeDocument} title={office.title} beforeExport={book.readOfficeSnapshot} onImported={imported} onExport={exportOffice} />
          </Suspense></div>}
          <div className="notebook-office-surface" ref={host} aria-busy={office.preparing} />
          <footer className="notebook-office-footer">{!full && <span role="status">{saveLabel}</span>}<span>{source ? "原文件 · 本会话草稿" : `当前身份文档库${office.revision ? ` · r${office.revision}` : ""}`}</span>
            {retained.last?.id === office.documentId && <button type="button" disabled={busy} onClick={() => void run(async () => {
              const source = retained.last!.source;
              const saved = await book.exportBytes(source.bytes, source.name, source.mime, sourceExtension(source.name) || "bin");
              setNotice(saved === "saved" ? "原始文件副本已保存。" : "已取消另存原始文件。");
            })}>另存原始文件副本</button>}</footer>
        </section>}
    </main>
    {dialog && <Modal title={dialog === "new" ? "新建 Office 文档" : dialog === "rename" ? "重命名文档" : dialog === "copy" ? "保存库内副本" : "文档属性"} onClose={() => setDialog(null)}>
      {dialog === "properties" ? <div className="dialog-body"><dl className="property-list"><dt>名称</dt><dd>{office.title}</dd><dt>类型</dt><dd>{office.kind === "workbook" ? "工作簿" : "演示文稿"}</dd>
        <dt>原生格式</dt><dd>.ycoffice · yichen.office v1</dd><dt>保存目标</dt><dd>{source ? source.displayName : "当前身份文档库"}</dd><dt>版本</dt><dd>{office.revision ?? "尚未确认首次保存"}</dd><dt>保存状态</dt><dd>{saveLabel}</dd>
        <dt>外部原文件</dt><dd>{source ? source.capabilities.actions.save.enabled ? "原授权文件，保存仍校验文件版本。" : "当前仅查看；可以明确保存为库内新副本。" : "此文档无自动原处覆盖关联。"}</dd>
        <dt>草稿恢复</dt><dd>{source ? "未保存的源草稿仅本次会话保留，关闭视图不丢失；不支持重启后恢复未保存源草稿。" : "当前身份文档库的持久检查点。"}</dd></dl></div>
        : <form className="dialog-body" onSubmit={(event) => { event.preventDefault(); void run(async () => {
          if (!title.trim()) throw new Error("请输入文档名称。");
          if (dialog === "copy" && source?.losses.some((loss) => !acceptedSourceLosses.includes(loss.code))) throw new Error("请逐项确认格式差异。");
          if (dialog === "new") await book.addOffice(newKind, title);
          else if (dialog === "rename") await book.renameOffice(title);
          else await book.copyOffice(title);
          setDialog(null); book.restoreCurrentBinding();
        }); }}>
          {dialog === "new" && <label className="field-label">文档类型<select aria-label="新建 Office 类型" value={newKind} onChange={(event) => setNewKind(event.target.value as OfficeDocumentKind)}><option value="workbook">工作簿</option><option value="deck">演示文稿</option></select></label>}
          <label className="field-label">文档名称<input data-initial-focus aria-label="Office 文档名称" value={title} maxLength={256} disabled={busy} onChange={(event) => setTitle(event.target.value)} /></label>
          {dialog === "copy" && source && <div className="notebook-paged-import-losses">{[...new Set(source.losses.map((loss) => loss.code))].map((code) => <label key={code}>
            <input type="checkbox" disabled={busy} checked={acceptedSourceLosses.includes(code)} onChange={(event) => setAcceptedSourceLosses((values) => event.target.checked ? [...values, code] : values.filter((value) => value !== code))} />
            <span>{source.losses.filter((loss) => loss.code === code).map((loss, index) => <span key={index}>{loss.message}<small>{loss.location}</small></span>)}</span></label>)}</div>}
          {notice && <p role="alert">{notice}</p>}<div className="dialog-actions"><button type="button" onClick={() => setDialog(null)} disabled={busy}>取消</button><button type="submit" disabled={busy || !title.trim() || (dialog === "copy" && !!source && source.losses.some((loss) => !acceptedSourceLosses.includes(loss.code)))}>{dialog === "new" ? "创建" : "保存"}</button></div>
        </form>}
    </Modal>}
    {pendingPaged && <Modal title="正文转换确认" wide onClose={() => { if (!busy) setPendingPaged(null); }}>
      <div className="dialog-body notebook-paged-import-review"><strong>{pendingPaged.value.document.title}</strong>
        <div className="notebook-paged-import-losses">{[...new Set(pendingPaged.value.losses.map((item) => item.code))].map((code) => {
          const items = pendingPaged.value.losses.filter((item) => item.code === code);
          return <label key={code}><input type="checkbox" checked={acceptedPagedLosses.includes(code)} disabled={busy}
            onChange={(event) => setAcceptedPagedLosses((current) => event.target.checked ? [...current, code] : current.filter((value) => value !== code))} />
            <span>{items.map((item, index) => <span key={index}>{item.message}<small>{item.location}</small></span>)}</span></label>;
        })}</div>{notice && <p role="alert">{notice}</p>}
        <div className="dialog-actions"><button type="button" disabled={busy} onClick={() => setPendingPaged(null)}>取消</button>
          <button type="button" disabled={busy || pendingPaged.value.losses.some((item) => !acceptedPagedLosses.includes(item.code))} onClick={() => void run(async () => {
            const before = book.controller.getSnapshot().doc?.id;
            const old = retained.targets.get(pendingPaged.original);
            try {
              if (old) { await book.select(old); await book.flush(); }
              else await book.addCopy(pendingPaged.value.document, pendingPaged.value.document.title);
            } finally {
              const accepted = book.controller.getSnapshot().doc;
              if (accepted && accepted.id !== before) {
                retained.targets.set(pendingPaged.original, accepted.id); retained.last = { id: accepted.id, source: pendingPaged.value.source };
              }
            }
            setPendingPaged(null); book.restoreCurrentBinding();
          })}>保存为正文副本</button></div>
      </div>
    </Modal>}
  </div>;
}
