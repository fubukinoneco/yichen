import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
} from "react";
import {
  AlertCircle,
  ClipboardCheck,
  Download,
  FileText,
  Save,
  Settings2,
  X,
  CircleHelp,
} from "lucide-react";
import { OriginalDocumentView } from "../../tools/document-capabilities/index.js";
import type { OriginalDocumentSnapshot } from "../../tools/document-capabilities/index.js";
import type { NotebookViewProps } from "./NotebookView.js";
import type { useNotebook } from "./use-notebook.js";
import {
  useNotebookViewState,
  type NotebookViewStateOwner,
} from "./view-state.js";
import type { ReactNode } from "react";
import { decodeNative } from "../../tools/document-core/document-model.js";
import { LibrarySurface } from "./workspace-chrome.js";
import { NotebookFileBar } from "./file-workspace.js";
import { documentCapabilityReasonLabels } from "../../tools/document-capabilities/original-document-view.js";
import type { DocumentCapabilityReason } from "../../tools/document-capabilities/document-capabilities.js";

function capabilityReasonLabel(reason: DocumentCapabilityReason | null): string {
  return reason && Object.hasOwn(documentCapabilityReasonLabels, reason)
    ? documentCapabilityReasonLabels[reason]
    : reason ?? "";
}

const actionLabels = {
  read: "阅读",
  edit: "编辑",
  save: "原位保存",
  quick: "快捷编写",
  full: "完整呈现",
  nativeObjects: "原生对象",
  annotations: "原格式批注",
  pageOperations: "纸张操作",
  executeMacros: "运行宏",
};

export function SourceCapabilityStatus({
  snapshot,
}: {
  snapshot: OriginalDocumentSnapshot;
}) {
  return (
    <article className="review-surface" aria-label="当前文件状态">
      <header className="review-heading">
        <h1>当前文件能力</h1>
        <p>
          {snapshot.displayName} · {snapshot.format.toUpperCase()}
        </p>
      </header>
      <div className="audit-table">
        <table>
          <thead>
            <tr>
              <th>能力</th>
              <th>实际状态</th>
              <th>原因</th>
            </tr>
          </thead>
          <tbody>
            {Object.entries(actionLabels).map(([key, label]) => {
              const action =
                snapshot.capabilities.actions[
                  key as keyof typeof snapshot.capabilities.actions
                ];
              return (
                <tr key={key}>
                  <th scope="row">{label}</th>
                  <td>{action.enabled ? "可用" : "不可用"}</td>
                  <td>{action.reason ? <details className="notebook-capability-reason">
                    <summary>{capabilityReasonLabel(action.reason)}</summary>
                    <code>{action.reason}</code>
                  </details> : "已通过当前格式与来源权限检查"}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <section className="review-section">
        <h2>来源与保存</h2>
        <dl className="property-list">
          <dt>实际格式</dt>
          <dd>{snapshot.format}</dd>
          <dt>源基线</dt>
          <dd>{snapshot.baselineId}</dd>
          <dt>编码</dt>
          <dd>{snapshot.sourceEncoding || "由原格式引擎保留"}</dd>
          <dt>修订</dt>
          <dd>{snapshot.revision}</dd>
          <dt>保存状态</dt>
          <dd>
            {snapshot.saving
              ? "正在写回原文件"
              : snapshot.saveResultPending
                ? "保存结果待确认"
              : snapshot.dirty
                ? "草稿未写回"
                : "与已确认基线一致"}
          </dd>
        </dl>
      </section>
    </article>
  );
}

export function OriginalSourceWorkspace({
  presentation,
  onTitleChange,
  book,
  onImportFile,
  renderDesignReview,
}: NotebookViewProps & {
  book: ReturnType<typeof useNotebook>;
  onImportFile?: (() => void) | undefined;
  renderDesignReview: (
    current: ReactNode,
    viewOwner: NotebookViewStateOwner,
  ) => ReactNode;
}) {
  const session = book.sourceSession;
  if (!session) throw new Error("notebook.source_session_required");
  const { controller, projectionLease, flush } = book;
  const snapshot = useSyncExternalStore(
    session.subscribe,
    session.getSnapshot,
    session.getSnapshot,
  );
  const viewOwner = useMemo(
    () => ({
      getViewState: <T,>() => book.controller.getViewState<T>(),
      setViewState: (value: unknown) =>
        book.controller.setViewState(value, book.projectionLease ?? undefined),
    }),
    [book.controller, book.projectionLease],
  );
  const [surface, setSurface] = useNotebookViewState<
    "editor" | "library" | "status" | "review"
  >(viewOwner, "source:surface", "editor");
  const [properties, setProperties] = useNotebookViewState(
    viewOwner,
    "source:properties",
    false,
  );
  const [error, setError] = useState("");
  const [copying, setCopying] = useState(false);
  const operations = book.controller.retainResource<Set<Promise<unknown>>>(
    "ui:sourceExportOperations",
    () => new Set(),
  );
  const full = presentation === "full";
  const canSave =
    presentation !== "read" &&
    snapshot.capabilities.actions.save.enabled &&
    !snapshot.saving;
  const saveLabel = snapshot.saving
    ? "保存中"
    : snapshot.saveResultPending
      ? "保存结果待确认"
    : snapshot.error
      ? "保存失败"
      : snapshot.dirty
        ? "未保存"
        : "与来源基线一致";
  const sourceLabel =
    book.source?.kind === "original_file"
      ? "原文件会话"
      : book.source?.kind === "artifact"
        ? "提取文本工件"
        : "字段来源";
  const save = useCallback(async () => {
    if (!canSave) return;
    try {
      await flush();
      setError("");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, [canSave, flush]);
  const copyDraft = () => {
    if (copying) return;
    const pending = (async () => {
      setCopying(true);
      try {
        const output = await session.exportDraftBytes();
        const status = await book.exportBytes(
          output.bytes,
          output.displayName,
          output.mimeType,
          output.fileExtension,
        );
        setError(
          status === "cancelled" ? "已取消另存，来源和当前草稿未改变。" : "",
        );
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
      } finally {
        setCopying(false);
      }
    })();
    operations.add(pending);
    void pending.finally(() => operations.delete(pending));
  };
  const prepareNativeView = () =>
    book.controller.setViewState(
      {
        ...book.controller.getViewState<Record<string, unknown>>(),
        surface: "editor",
        flowId: "main",
      },
      book.projectionLease ?? undefined,
    );
  const selectNative = async (id?: string) => {
    try {
      prepareNativeView();
      if (id) await book.select(id);
      else await book.add("未命名文档");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const libraryAction = async (action: () => Promise<unknown>) => {
    try { setError(""); await action(); }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
  };
  const importNative = async () => {
    try {
      const selected = await book.chooseNativeImport();
      if (!selected) return;
      if (selected.bytes.byteLength > 32 * 1024 * 1024)
        throw new Error("原生文档导入上限为 32 MiB。");
      const document = decodeNative(
        new TextDecoder("utf-8", { fatal: true }).decode(selected.bytes),
      );
      prepareNativeView();
      await book.addCopy(document, `${document.title}（导入副本）`);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const openOriginal = async () => {
    try {
      setError("");
      await book.openOriginalSource();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  useEffect(
    () =>
      book.controller.registerHandoffGuard(
        "notebook:source-export",
        async () => {
          await Promise.allSettled([...operations]);
          await session.waitForComposition();
        },
      ),
    [book.controller, operations, session],
  );
  useEffect(() => {
    onTitleChange?.(snapshot.displayName);
  }, [snapshot.displayName, onTitleChange]);
  useEffect(() => {
    if (full && book.currentBinding.kind === "library")
      setSurface((current) => current === "review" ? current : "library");
  }, [book.currentBinding.kind, full, setSurface]);
  useEffect(() => {
    if (!full && projectionLease?.isCurrent()) {
      setSurface("editor");
      controller.restoreCurrentBinding(projectionLease);
    }
  }, [controller, full, projectionLease, setSurface]);
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (
        !(event.target instanceof Element) ||
        event.target
          .closest("[data-notebook-instance]")
          ?.getAttribute("data-notebook-instance") !==
          book.controller.instanceId
      )
        return;
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
        event.preventDefault();
        void save();
      }
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [book.controller.instanceId, save]);
  const saving = (
    <div className="notebook-save-controls">
      <button
        type="button"
        className="command-button primary"
        aria-label={snapshot.saveResultPending ? "确认原文件保存结果" : "保存回原文件"}
        title={
          canSave
            ? snapshot.saveResultPending ? "确认原文件保存结果" : "保存回原文件"
            : capabilityReasonLabel(snapshot.capabilities.actions.save.reason) || "当前呈现只读"
        }
        disabled={!canSave}
        onClick={() => void save()}
      >
        <Save size={16} />
        <span>保存</span>
      </button>
      <span
        role="status"
        className={`save-indicator ${snapshot.error ? "error" : snapshot.dirty ? "dirty" : "saved"}`}
      >
        {saveLabel}
      </span>
    </div>
  );
  return (
    <div
      className={`app office-workspace notebook-source-workspace notebook-${presentation}`}
    >
      {full && (
        <NotebookFileBar title={surface === "library" ? "笔记本" : snapshot.displayName} kind="file" home={surface === "library"}
          onLibrary={() => { book.showLibrary(); setSurface("library"); }} onImportFile={onImportFile} actions={[
            { icon: FileText, label: "返回当前文档", onClick: () => { book.restoreCurrentBinding(); setSurface("editor"); } },
            { icon: ClipboardCheck, label: "文件状态", onClick: () => setSurface("status") },
            { icon: Download, label: "导出当前草稿副本", disabled: copying, onClick: copyDraft },
            { icon: Settings2, label: "来源属性", onClick: () => setProperties((value) => !value) },
            { icon: CircleHelp, label: "设计审查", onClick: () => setSurface("review") },
          ]}>{saving}</NotebookFileBar>
      )}
      <main className="workspace">
        {(!full || surface === "editor") && (
          <section className="original-source-editor" aria-label="原文件内容">
            {presentation === "quick" && (
              <div className="notebook-quick-save">{saving}</div>
            )}
            {presentation !== "read" && (error || snapshot.error) && (
              <section className="notebook-recovery" role="alert">
                <header>
                  <AlertCircle size={18} />
                  <strong>未覆盖当前草稿</strong>
                </header>
                <p>{error || snapshot.error}</p>
                <div className="notebook-conflict-columns">
                  <section>
                    <h3>当前草稿</h3>
                    <pre>
                      {snapshot.sourceText ?? "原格式内容由对应引擎保留。"}
                    </pre>
                  </section>
                  <section>
                    <h3>源文件</h3>
                    <p>基线 {snapshot.baselineId}</p>
                    <p>源文件未被重新载入，不会用新的空白内容替换当前草稿。</p>
                  </section>
                </div>
                <button
                  type="button"
                  className="command-button"
                  disabled={!canSave}
                  onClick={() => void save()}
                >
                  <Save size={16} />
                  {snapshot.saveResultPending ? "确认保存结果" : "重试保存"}
                </button>
                <button
                  type="button"
                  className="command-button"
                  disabled={copying}
                  onClick={copyDraft}
                >
                  <Download size={16} />
                  另存当前草稿副本
                </button>
                {full && !snapshot.saveResultPending && book.source?.kind === "original_file" &&
                  ["source_changed", "reference_expired", "permission_denied"].includes(snapshot.capabilities.actions.save.reason ?? "") && (
                    <button type="button" className="command-button" disabled={book.openingOriginalSource} onClick={() => void openOriginal()}>
                      <FileText size={16} /> 重新打开原文件
                    </button>
                  )}
              </section>
            )}
            <OriginalDocumentView
              session={session}
              presentation={presentation}
              label={snapshot.displayName}
              onError={(cause) =>
                setError(cause instanceof Error ? cause.message : String(cause))
              }
            />
          </section>
        )}
        {full && surface === "library" && (
          <LibrarySurface docs={book.docs} officeDocs={book.officeDocs}
            templates={book.templates} templateWarnings={book.templateWarnings} templatesLoading={book.templatesLoading}
            notice={error && <p role="alert">{error}</p>} canSaveTemplate={false}
            onRetryTemplates={() => void libraryAction(book.refreshTemplates)} onOpenDoc={(id) => void selectNative(id)}
            onNew={(templateId) => void libraryAction(async () => {
              prepareNativeView();
              if (templateId === "official.infinite-canvas") await book.add("无限画布", undefined, undefined, undefined, "canvas");
              else {
                const template = book.templates.find((item) => item.id === templateId);
                await book.add("未命名文档", template?.content, template?.page, template);
              }
            })}
            {...(book.officeAvailable ? { onNewOffice: (kind: "workbook" | "deck") => void libraryAction(async () => {
              prepareNativeView(); await book.addOffice(kind, kind === "workbook" ? "新工作簿" : "新演示文稿");
            }) } : {})}
            onImportFile={onImportFile} onOpenSnapshot={() => void importNative()} onOpenOriginalSource={() => void openOriginal()} openingOriginalSource={book.openingOriginalSource}
            onSettings={() => setProperties(true)} settingsLabel="来源属性"
            onReviewFormats={() => setSurface("review")} reviewLabel="设计审查"
            onReturn={() => { book.restoreCurrentBinding(); setSurface("editor"); }}
            currentDocument={{ title: snapshot.displayName }} currentSourceLabel={sourceLabel} currentFlowTitle={snapshot.format} saveLabel={saveLabel}
            onProperties={() => setProperties(true)} onExport={copyDraft} onSave={() => void save()} canSave={canSave} />
        )}
        {full && surface === "status" && (
          <SourceCapabilityStatus snapshot={snapshot} />
        )}
        {full && surface === "review" &&
          renderDesignReview(
            <SourceCapabilityStatus snapshot={snapshot} />,
            viewOwner,
          )}
        {full && properties && (
          <aside className="notebook-source-properties" aria-label="来源属性">
            <header>
              <h2>来源属性</h2>
              <button
                type="button"
                className="icon-button"
                title="关闭属性"
                aria-label="关闭属性"
                onClick={() => setProperties(false)}
              >
                <X size={17} />
              </button>
            </header>
            <dl className="property-list">
              <dt>来源类型</dt>
              <dd>{sourceLabel}</dd>
              <dt>格式</dt>
              <dd>{snapshot.format}</dd>
              <dt>保存目标</dt>
              <dd>
                {book.source?.kind === "original_file"
                  ? "已授权的同一原文件"
                  : "当前来源能力限定的目标"}
              </dd>
              <dt>基线</dt>
              <dd>{snapshot.baselineId}</dd>
              <dt>写权限</dt>
              <dd>
                {snapshot.capabilities.actions.edit.enabled
                  ? "可以编辑"
                  : capabilityReasonLabel(snapshot.capabilities.actions.edit.reason)}
              </dd>
              <dt>快速编辑</dt>
              <dd>
                {snapshot.capabilities.actions.quick.enabled
                  ? "可用"
                  : capabilityReasonLabel(snapshot.capabilities.actions.quick.reason)}
              </dd>
            </dl>
          </aside>
        )}
      </main>
    </div>
  );
}
