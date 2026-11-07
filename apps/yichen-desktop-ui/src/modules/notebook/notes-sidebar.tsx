import {
  useEffect,
  useId,
  useMemo,
  useRef,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  AlertCircle,
  Check,
  CheckCheck,
  FileText,
  Highlighter,
  Link2,
  LocateFixed,
  MessageSquareText,
  NotebookPen,
  Pencil,
  Plus,
  Send,
  Trash2,
  Undo2,
  X,
  type LucideIcon,
} from "lucide-react";
import "./notes-sidebar.css";
import {
  useNotebookViewState,
  type NotebookViewStateOwner,
} from "./view-state.js";

export type NotesSidebarKind = "journal" | "comment" | "annotation";

export interface NotesSidebarEntry {
  id: string;
  kind: NotesSidebarKind;
  text: string;
  createdAt: string;
  updatedAt: string;
  flowId: string;
  anchor?: { id: string; quote: string };
  resolved?: boolean;
}

export interface NotesSidebarProps {
  viewStateOwner: NotebookViewStateOwner;
  viewStateKey: string;
  entries: NotesSidebarEntry[];
  currentFlowTitle: string;
  flowTitle: (id: string) => string;
  anchorState: (
    entry: NotesSidebarEntry,
  ) => "located" | "missing" | "ambiguous";
  canEdit: boolean;
  reason: string;
  selectionText: string;
  composeRequest?: number;
  leafPanel?: ReactNode;
  leafCount?: number;
  onCreate: (
    kind: NotesSidebarKind,
    text: string,
    bindSelection: boolean,
  ) => boolean;
  onBindSelection: () => string | null;
  onUpdate: (id: string, text: string) => void;
  onResolve: (id: string, resolved: boolean) => void;
  onDelete: (id: string) => void;
  onLocate: (id: string) => void;
  onClose: () => void;
}

const kinds: readonly NotesSidebarKind[] = ["journal", "comment", "annotation"];
const kindDetails: Record<
  NotesSidebarKind,
  { label: string; icon: LucideIcon }
> = {
  journal: { label: "日志", icon: NotebookPen },
  comment: { label: "评论", icon: MessageSquareText },
  annotation: { label: "注释", icon: Highlighter },
};
const filters = ["all", ...kinds] as const;
type NoteFilter = (typeof filters)[number];
const dateFormatter = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
const fullDateFormatter = new Intl.DateTimeFormat(undefined, {
  dateStyle: "full",
  timeStyle: "medium",
});

function timestamp(value: string, full = false): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "时间不可用";
  return (full ? fullDateFormatter : dateFormatter).format(date);
}

function NotesIconButton({
  icon: Icon,
  label,
  onClick,
  disabled = false,
  className = "",
}: {
  icon: LucideIcon;
  label: string;
  onClick: () => void;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <button
      type="button"
      className={`notes-icon-button ${className}`}
      title={label}
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
    >
      <Icon size={14} strokeWidth={1.8} aria-hidden="true" />
    </button>
  );
}

export function NotesSidebar({
  entries,
  currentFlowTitle,
  flowTitle,
  anchorState,
  canEdit,
  reason,
  selectionText,
  composeRequest = 0,
  leafPanel,
  leafCount = 0,
  viewStateOwner,
  viewStateKey,
  onCreate,
  onBindSelection,
  onUpdate,
  onResolve,
  onDelete,
  onLocate,
  onClose,
}: NotesSidebarProps) {
  const id = useId();
  const hasLeafPanel = leafPanel !== undefined;
  const availableFilters: readonly NoteFilter[] = hasLeafPanel
    ? ["annotation", "journal", "comment"]
    : filters;
  const [filter, setFilter] = useNotebookViewState<NoteFilter>(
    viewStateOwner,
    `${viewStateKey}:filter`,
    hasLeafPanel ? "annotation" : "all",
  );
  const [kind, setKind] = useNotebookViewState<NotesSidebarKind>(
    viewStateOwner,
    `${viewStateKey}:kind`,
    "journal",
  );
  const [draft, setDraft] = useNotebookViewState(
    viewStateOwner,
    `${viewStateKey}:draft`,
    "",
  );
  const [boundQuote, setBoundQuote] = useNotebookViewState<string | null>(
    viewStateOwner,
    `${viewStateKey}:boundQuote`,
    null,
  );
  const [composerError, setComposerError] = useNotebookViewState(
    viewStateOwner,
    `${viewStateKey}:error`,
    "",
  );
  const [editingId, setEditingId] = useNotebookViewState<string | null>(
    viewStateOwner,
    `${viewStateKey}:editingId`,
    null,
  );
  const [editText, setEditText] = useNotebookViewState(
    viewStateOwner,
    `${viewStateKey}:editText`,
    "",
  );
  const [deletingId, setDeletingId] = useNotebookViewState<string | null>(
    viewStateOwner,
    `${viewStateKey}:deletingId`,
    null,
  );
  const draftRef = useRef<HTMLTextAreaElement>(null);
  const editRef = useRef<HTMLTextAreaElement>(null);
  const editFocusRequested = useRef(false);
  const streamRef = useRef<HTMLDivElement>(null);
  const lastComposeRequest = useRef(composeRequest);
  const previousLeafPanel = useRef(hasLeafPanel);
  const readOnlyReason = !canEdit ? reason || "当前文档只读" : undefined;
  const recordCount = entries.filter(
    (entry) => !hasLeafPanel || entry.kind !== "annotation",
  ).length;
  const showingLeaves = hasLeafPanel && filter === "annotation";
  const labelForFilter = (value: NoteFilter) =>
    value === "all"
      ? "全部"
      : value === "annotation" && hasLeafPanel
        ? "活页本"
        : kindDetails[value].label;

  const visibleEntries = useMemo(
    () =>
      entries
        .filter((entry) => !hasLeafPanel || entry.kind !== "annotation")
        .filter((entry) => filter === "all" || entry.kind === filter)
        .map((entry, index) => ({ entry, index }))
        .sort((a, b) => {
          const first = new Date(a.entry.createdAt).getTime();
          const second = new Date(b.entry.createdAt).getTime();
          return Number.isFinite(first) && Number.isFinite(second)
            ? second - first || a.index - b.index
            : a.index - b.index;
        })
        .map(({ entry }) => entry),
    [entries, filter, hasLeafPanel],
  );

  useEffect(() => {
    if (previousLeafPanel.current === hasLeafPanel) return;
    previousLeafPanel.current = hasLeafPanel;
    setFilter(hasLeafPanel ? "annotation" : "all");
    if (hasLeafPanel) {
      setKind("journal");
      setBoundQuote(null);
      setEditingId(null);
      setDeletingId(null);
    }
  }, [
    hasLeafPanel,
    setBoundQuote,
    setDeletingId,
    setEditingId,
    setFilter,
    setKind,
  ]);

  useEffect(() => {
    if (editingId && !entries.some((entry) => entry.id === editingId))
      setEditingId(null);
    if (deletingId && !entries.some((entry) => entry.id === deletingId))
      setDeletingId(null);
  }, [entries, editingId, deletingId, setDeletingId, setEditingId]);

  useEffect(() => {
    if (!editingId || !editFocusRequested.current) return;
    editFocusRequested.current = false;
    editRef.current?.focus({ preventScroll: true });
  }, [editingId]);

  useEffect(() => {
    if (composeRequest === lastComposeRequest.current) return;
    const previous = lastComposeRequest.current;
    lastComposeRequest.current = composeRequest;
    if (composeRequest <= 0 || composeRequest <= previous) return;
    if (hasLeafPanel) {
      setFilter("annotation");
      return;
    }
    setKind("annotation");
    setComposerError("");
    if (!canEdit) return;
    setBoundQuote(onBindSelection());
    draftRef.current?.focus({ preventScroll: true });
  }, [
    composeRequest,
    canEdit,
    onBindSelection,
    hasLeafPanel,
    setBoundQuote,
    setComposerError,
    setFilter,
    setKind,
  ]);

  function chooseKind(next: NotesSidebarKind) {
    if (!canEdit || (hasLeafPanel && next === "annotation")) return;
    setKind(next);
    setComposerError("");
    if (next === "annotation" && !boundQuote) setBoundQuote(onBindSelection());
  }

  function bindSelection() {
    if (!canEdit) return;
    const quote = onBindSelection();
    setBoundQuote(quote);
    setComposerError(quote ? "" : "请先在正文中选择文字，再绑定。");
  }

  function submitDraft() {
    if (!canEdit || !draft.trim() || (hasLeafPanel && kind === "annotation"))
      return;
    if (kind === "annotation" && !boundQuote) {
      setComposerError("请先绑定所选文字。");
      return;
    }
    if (!onCreate(kind, draft.trim(), kind === "annotation")) {
      setComposerError("未能添加，草稿已保留。");
      return;
    }
    setDraft("");
    setBoundQuote(null);
    setComposerError("");
    setFilter(hasLeafPanel ? kind : "all");
    streamRef.current?.scrollTo({ top: 0 });
    draftRef.current?.focus({ preventScroll: true });
  }

  function saveEdit(entryId: string) {
    if (!canEdit || !editText.trim()) return;
    onUpdate(entryId, editText.trim());
    setEditingId(null);
  }

  function changeFilterWithKey(event: KeyboardEvent<HTMLButtonElement>) {
    const current = availableFilters.indexOf(filter);
    let next = current;
    if (event.key === "ArrowRight")
      next = (current + 1) % availableFilters.length;
    else if (event.key === "ArrowLeft")
      next = (current - 1 + availableFilters.length) % availableFilters.length;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = availableFilters.length - 1;
    else return;
    event.preventDefault();
    const nextFilter = availableFilters[next];
    if (nextFilter === undefined) return;
    setFilter(nextFilter);
    event.currentTarget.parentElement
      ?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
      [next]?.focus();
  }

  const emptyKind = filter === "all" ? "journal" : filter;
  const EmptyIcon = filter === "all" ? NotebookPen : kindDetails[filter].icon;
  const selectedQuote = selectionText.trim();

  return (
    <aside
      className={`notes-sidebar ${hasLeafPanel ? "notes-with-leaf-books" : ""}`}
      aria-labelledby={`${id}-heading`}
    >
      <header className="notes-heading">
        <div className="notes-heading-title">
          <NotebookPen size={17} strokeWidth={1.7} aria-hidden="true" />
          <h2 id={`${id}-heading`}>
            {hasLeafPanel ? "活页本与记录" : "日志与注释"}
          </h2>
          <output
            className="notes-total"
            aria-label={
              hasLeafPanel
                ? `${leafCount} 本活页本，${recordCount} 条记录`
                : `${recordCount} 条记录`
            }
          >
            {hasLeafPanel ? leafCount + recordCount : recordCount}
          </output>
        </div>
        <NotesIconButton
          icon={X}
          label={hasLeafPanel ? "关闭活页本与记录" : "关闭日志与注释"}
          onClick={onClose}
        />
        <p className="notes-current-flow" title={currentFlowTitle}>
          {currentFlowTitle}
        </p>
      </header>

      <div className="notes-filters" role="tablist" aria-label="记录筛选">
        {availableFilters.map((value) => (
          <button
            key={value}
            type="button"
            role="tab"
            id={`${id}-filter-${value}`}
            aria-selected={filter === value}
            aria-controls={`${id}-stream`}
            tabIndex={filter === value ? 0 : -1}
            className={filter === value ? "is-active" : ""}
            onClick={() => setFilter(value)}
            onKeyDown={changeFilterWithKey}
          >
            {labelForFilter(value)}
          </button>
        ))}
      </div>

      <div
        className={`notes-stream ${showingLeaves ? "notes-leaf-stream" : ""}`}
        id={`${id}-stream`}
        role="tabpanel"
        aria-labelledby={`${id}-filter-${filter}`}
        ref={streamRef}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: The scrollable tabpanel must remain keyboard reachable when its records have no controls.
        tabIndex={0}
      >
        {showingLeaves ? (
          leafPanel
        ) : visibleEntries.length ? (
          <ol className="notes-list">
            {visibleEntries.map((entry) => {
              const details = kindDetails[entry.kind];
              const KindIcon = details.icon;
              const location = entry.anchor
                ? anchorState(entry)
                : entry.kind === "annotation"
                  ? "missing"
                  : null;
              const anchorLabel =
                location === "missing"
                  ? "原文位置已失效"
                  : location === "ambiguous"
                    ? "原文位置不唯一"
                    : "定位原文";
              const flow = flowTitle(entry.flowId);
              const edited = entry.updatedAt !== entry.createdAt;
              const isEditing = editingId === entry.id;
              return (
                <li
                  key={entry.id}
                  className={`notes-entry ${entry.resolved ? "is-resolved" : ""}`}
                >
                  <article aria-label={details.label}>
                    <header className="notes-entry-header">
                      <span className={`notes-entry-kind is-${entry.kind}`}>
                        <KindIcon
                          size={13}
                          strokeWidth={1.8}
                          aria-hidden="true"
                        />
                        {details.label}
                      </span>
                      <time
                        dateTime={entry.createdAt}
                        title={timestamp(entry.createdAt, true)}
                      >
                        {timestamp(entry.createdAt)}
                      </time>
                    </header>

                    {entry.anchor && (
                      <div className={`notes-anchor is-${location}`}>
                        <button
                          type="button"
                          className="notes-anchor-quote"
                          title={`${anchorLabel}：${entry.anchor.quote}`}
                          aria-label={`${anchorLabel}：${entry.anchor.quote}`}
                          disabled={location !== "located"}
                          onClick={() => onLocate(entry.id)}
                        >
                          <Link2
                            size={13}
                            strokeWidth={1.8}
                            aria-hidden="true"
                          />
                          <span>{entry.anchor.quote}</span>
                          <LocateFixed
                            size={13}
                            strokeWidth={1.8}
                            aria-hidden="true"
                          />
                        </button>
                        {location !== "located" && (
                          <span className="notes-anchor-status">
                            <AlertCircle size={12} aria-hidden="true" />
                            {anchorLabel}
                          </span>
                        )}
                      </div>
                    )}
                    {entry.kind === "annotation" && !entry.anchor && (
                      <span className="notes-anchor-status notes-anchor-unbound">
                        <AlertCircle size={12} aria-hidden="true" />
                        未绑定原文
                      </span>
                    )}

                    {isEditing ? (
                      <div className="notes-inline-editor">
                        <textarea
                          ref={editRef}
                          aria-label={`编辑${details.label}`}
                          value={editText}
                          disabled={!canEdit}
                          rows={4}
                          maxLength={20000}
                          onChange={(event) => setEditText(event.target.value)}
                          onKeyDown={(event) => {
                            if (event.key === "Escape") {
                              event.preventDefault();
                              setEditingId(null);
                            } else if (
                              event.key === "Enter" &&
                              (event.ctrlKey || event.metaKey)
                            ) {
                              event.preventDefault();
                              saveEdit(entry.id);
                            }
                          }}
                        />
                        <div className="notes-edit-actions">
                          <button
                            type="button"
                            className="notes-text-button"
                            onClick={() => setEditingId(null)}
                          >
                            <X size={13} aria-hidden="true" />
                            取消
                          </button>
                          <button
                            type="button"
                            className="notes-small-primary"
                            disabled={!canEdit || !editText.trim()}
                            title={readOnlyReason}
                            onClick={() => saveEdit(entry.id)}
                          >
                            <Check size={13} aria-hidden="true" />
                            保存
                          </button>
                        </div>
                      </div>
                    ) : (
                      <p className="notes-entry-text">{entry.text}</p>
                    )}

                    <footer className="notes-entry-footer">
                      <span className="notes-entry-flow" title={flow}>
                        <FileText
                          size={11}
                          strokeWidth={1.7}
                          aria-hidden="true"
                        />
                        <span>{flow}</span>
                      </span>
                      {!isEditing && (
                        <div className="notes-entry-actions">
                          <NotesIconButton
                            icon={Pencil}
                            label={readOnlyReason || `编辑${details.label}`}
                            disabled={!canEdit}
                            onClick={() => {
                              editFocusRequested.current = true;
                              setEditingId(entry.id);
                              setEditText(entry.text);
                              setDeletingId(null);
                            }}
                          />
                          {entry.kind !== "journal" && (
                            <NotesIconButton
                              icon={entry.resolved ? Undo2 : Check}
                              disabled={!canEdit}
                              label={
                                readOnlyReason ||
                                (entry.resolved ? "重新打开" : "标记为已解决")
                              }
                              onClick={() =>
                                onResolve(entry.id, !entry.resolved)
                              }
                              className={entry.resolved ? "is-resolved" : ""}
                            />
                          )}
                          <NotesIconButton
                            icon={Trash2}
                            label={readOnlyReason || `删除${details.label}`}
                            disabled={!canEdit}
                            onClick={() =>
                              setDeletingId(
                                deletingId === entry.id ? null : entry.id,
                              )
                            }
                            className="notes-delete-button"
                          />
                        </div>
                      )}
                    </footer>
                    {(entry.resolved || edited) && (
                      <div className="notes-entry-status">
                        {entry.resolved && (
                          <span>
                            <CheckCheck
                              size={12}
                              strokeWidth={1.8}
                              aria-hidden="true"
                            />
                            已解决
                          </span>
                        )}
                        {edited && (
                          <span
                            title={`编辑于 ${timestamp(entry.updatedAt, true)}`}
                          >
                            已编辑
                          </span>
                        )}
                      </div>
                    )}
                    {deletingId === entry.id && (
                      <fieldset
                        className="notes-delete-confirm"
                        aria-label={`确认删除${details.label}`}
                      >
                        <span>删除这条{details.label}？</span>
                        <button
                          type="button"
                          onClick={() => setDeletingId(null)}
                          className="notes-text-button"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          className="notes-confirm-delete"
                          disabled={!canEdit}
                          title={readOnlyReason}
                          onClick={() => {
                            if (canEdit) {
                              onDelete(entry.id);
                              setDeletingId(null);
                            }
                          }}
                        >
                          <Trash2 size={12} aria-hidden="true" />
                          删除
                        </button>
                      </fieldset>
                    )}
                  </article>
                </li>
              );
            })}
          </ol>
        ) : (
          <div className="notes-empty">
            <EmptyIcon size={24} strokeWidth={1.4} aria-hidden="true" />
            <p>
              {filter === "all"
                ? "暂无记录"
                : `暂无${kindDetails[filter].label}`}
            </p>
            {canEdit && (
              <button
                type="button"
                className="notes-text-button"
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => {
                  chooseKind(emptyKind);
                  draftRef.current?.focus({ preventScroll: true });
                }}
              >
                <Plus size={13} aria-hidden="true" />
                添加{kindDetails[emptyKind].label}
              </button>
            )}
          </div>
        )}
      </div>

      {!showingLeaves && (
        <fieldset className="notes-composer" aria-label="新增记录">
          {!canEdit && (
            <p className="notes-readonly" title={readOnlyReason}>
              <AlertCircle size={12} aria-hidden="true" />
              <span>{readOnlyReason}</span>
            </p>
          )}
          <fieldset className="notes-kind-control" aria-label="记录类型">
            {kinds
              .filter((value) => !hasLeafPanel || value !== "annotation")
              .map((value) => {
                const KindIcon = kindDetails[value].icon;
                return (
                  <button
                    key={value}
                    type="button"
                    aria-pressed={kind === value}
                    className={kind === value ? "is-active" : ""}
                    disabled={!canEdit}
                    title={readOnlyReason}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => chooseKind(value)}
                  >
                    <KindIcon size={13} strokeWidth={1.8} aria-hidden="true" />
                    {kindDetails[value].label}
                  </button>
                );
              })}
          </fieldset>

          {kind === "annotation" && (
            <div className="notes-composer-anchor">
              <button
                type="button"
                className={`notes-attach-button ${selectedQuote ? "is-ready" : ""}`}
                disabled={!canEdit}
                title={
                  readOnlyReason ||
                  (selectedQuote
                    ? `绑定所选文字：${selectedQuote.slice(0, 100)}`
                    : "绑定所选文字")
                }
                onMouseDown={(event) => event.preventDefault()}
                onClick={bindSelection}
              >
                <Link2 size={13} strokeWidth={1.8} aria-hidden="true" />
                绑定所选文字
              </button>
              {boundQuote && (
                <div className="notes-bound-quote">
                  <span title={boundQuote}>{boundQuote}</span>
                  <NotesIconButton
                    icon={X}
                    label="取消文字绑定"
                    disabled={!canEdit}
                    onClick={() => {
                      setBoundQuote(null);
                      setComposerError("");
                    }}
                  />
                </div>
              )}
            </div>
          )}

          <label className="sr-only" htmlFor={`${id}-draft`}>
            新增{kindDetails[kind].label}
          </label>
          <textarea
            id={`${id}-draft`}
            ref={draftRef}
            className="notes-draft"
            value={draft}
            disabled={!canEdit}
            placeholder={`写一条${kindDetails[kind].label}…`}
            rows={3}
            maxLength={20000}
            aria-describedby={composerError ? `${id}-error` : undefined}
            onChange={(event) => {
              setDraft(event.target.value);
              setComposerError("");
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
                event.preventDefault();
                submitDraft();
              }
            }}
          />
          {composerError && (
            <p id={`${id}-error`} className="notes-composer-error" role="alert">
              <AlertCircle size={12} aria-hidden="true" />
              <span>{composerError}</span>
            </p>
          )}
          <div className="notes-composer-footer">
            <span className="notes-composer-flow" title={currentFlowTitle}>
              <FileText size={12} strokeWidth={1.7} aria-hidden="true" />
              <span>{currentFlowTitle}</span>
            </span>
            <button
              type="button"
              className="notes-submit"
              onClick={submitDraft}
              aria-label={`添加${kindDetails[kind].label}`}
              title={
                readOnlyReason ||
                (kind === "annotation" && !boundQuote
                  ? "请先绑定所选文字"
                  : `添加${kindDetails[kind].label}`)
              }
              disabled={
                !canEdit ||
                !draft.trim() ||
                (kind === "annotation" && !boundQuote)
              }
            >
              <Send size={13} strokeWidth={1.8} aria-hidden="true" />
              添加
            </button>
          </div>
        </fieldset>
      )}
    </aside>
  );
}
