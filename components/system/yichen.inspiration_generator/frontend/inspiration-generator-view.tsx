import {
  ArrowRight,
  Copy,
  FileOutput,
  FilePlus2,
  Layers,
  RefreshCw,
  Save,
  SlidersHorizontal,
  Square,
  Table2,
  Trash2,
} from "lucide-react";
import {
  Fragment,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { compileTemplateCombination } from "./combination-parser.js";
import {
  getCombinationExporter,
  type CombinationExportDestination,
} from "./combination-export.js";
import { InspirationGeneratorController } from "./controller.js";
import {
  type ComponentHostPorts,
  type InspirationGeneratorProps,
  type PromptImageAttachment,
  releasePromptImagePreviews,
} from "./host-ports.js";
import {
  InspirationTemplateEditor,
  type InspirationSetupSection,
} from "./inspiration-template-editor.js";
import { EntryDisclosure, InspirationPagination } from "./inspiration-view-parts.js";
import {
  type ComponentSnapshot,
  cloneRichDocument,
  cloneTemplate,
  emptyRichDocument,
  type GeneratedRow,
  inspirationContentFingerprint,
  type InspirationViewStage,
  type InspirationInstanceStatePort,
  localIdFactory,
  type RichDocument,
  type RoundState,
  recordValue,
  sharedInspirationDraft,
  sortFields,
  type TemplateDefinition,
} from "./model.js";
import {
  BUILT_IN_TEMPLATES,
  createEmptyTemplate,
  DEFAULT_INSPIRATION_TEMPLATE,
  validateTemplate,
} from "./template-model.js";

const RESULT_PAGE_SIZE = 50;
const ROUND_STATUS_PAGE_SIZE = 50;
const TEMPLATE_LIBRARY_CACHE_LIMIT_BYTES = 2 * 1024 * 1024;

function templateLibraryFitsCache(templates: TemplateDefinition[]): boolean {
  return (
    new TextEncoder().encode(JSON.stringify(templates)).byteLength <=
    TEMPLATE_LIBRARY_CACHE_LIMIT_BYTES
  );
}

function useController(
  host: ComponentHostPorts,
  template: TemplateDefinition,
  providedController?: InspirationGeneratorController,
) {
  const controllerRef = useRef<InspirationGeneratorController | null>(null);
  if (!controllerRef.current) {
    controllerRef.current =
      providedController ??
      new InspirationGeneratorController({
        template,
        workbench: host.workbench,
        createRequestId: host.createRequestId,
        wait: host.wait,
      });
  }
  const controller = controllerRef.current;
  const [snapshot, setSnapshot] = useState<ComponentSnapshot>(() =>
    controller.getSnapshot(),
  );
  useEffect(() => controller.subscribe(setSnapshot), [controller]);
  return { controller, snapshot };
}

function StatusPill({ status }: { status: string }) {
  const labels = new Map<string, string>([
    ["setup", "设置中"],
    ["planned", "排队中"],
    ["generating", "生成中"],
    ["running", "生成中"],
    ["stopping", "正在停止"],
    ["accepted", "已通过"],
    ["rejected", "已否决"],
    ["validation_failed", "校验失败"],
    ["failed", "工作台失败"],
    ["stopped", "已停止"],
    ["valid", "有效"],
    ["pending", "等待中"],
    ["results", "结果就绪"],
    ["combine", "组合中"],
    ["completed", "已完成"],
    ["completed_with_failures", "已结束，有失败"],
  ]);
  return (
    <span className={`ig-status-pill status-${status}`}>
      {labels.get(status) ?? "未知状态"}
    </span>
  );
}

interface DisplayResultRow {
  key: string;
  round: RoundState;
  row: GeneratedRow;
  historyLabel?: string;
  canRegenerate: boolean;
}

function collectDisplayRows(rounds: RoundState[]): DisplayResultRow[] {
  const displayRows: DisplayResultRow[] = [];
  const rejectedKeys = new Set<string>();
  for (const round of rounds) {
    const addRejected = (row: GeneratedRow, historyLabel: string) => {
      const key = `history:${round.round_id}:${row.row_entry_id}:${row.candidate_revision}`;
      if (rejectedKeys.has(key)) return;
      rejectedKeys.add(key);
      displayRows.push({ key, round, row: { ...row, status: "rejected" }, historyLabel, canRegenerate: false });
    };
    for (const row of round.rows) {
      if (row.status === "rejected") continue;
      displayRows.push({
        key: `current:${round.round_id}:${row.row_entry_id}:${row.candidate_revision}`,
        round, row, canRegenerate: true,
      });
    }
    const addHistory = (row: GeneratedRow, wholeRound: boolean) => {
      for (const candidate of row.rejected_history ?? []) {
        addRejected({
          round_id: round.round_id,
          round_index: round.round_index,
          row_entry_id: row.row_entry_id,
          candidate_revision: candidate.candidate_revision,
          values: candidate.values,
          combined_text: candidate.combined_text,
          status: "rejected",
          rejection_reason: candidate.reason,
        }, "单条历史");
      }
      if (wholeRound || row.status === "rejected") {
        addRejected(row, wholeRound ? "整轮历史" : "单条历史");
      }
    };
    for (const row of round.rejected_rows) addHistory(row, true);
    for (const row of round.rows) addHistory(row, false);
  }
  return displayRows;
}

function ResultsView({
  controller,
  snapshot,
  host,
  launching,
  panelId,
  labelledBy,
  onCombine,
  runOwned,
  refreshOriginal,
}: {
  controller: InspirationGeneratorController;
  snapshot: ComponentSnapshot;
  host: ComponentHostPorts;
  launching: boolean;
  panelId: string;
  labelledBy: string;
  onCombine: () => void;
  runOwned?: InspirationInstanceStatePort["runOwned"];
  refreshOriginal?: InspirationInstanceStatePort["refreshOriginal"];
}) {
  const [page, setPage] = useState(0);
  const [roundPage, setRoundPage] = useState(0);
  const [roundFilter, setRoundFilter] = useState("");
  const [openResult, setOpenResult] = useState<string | null>(null);
  const [stopInFlight, setStopInFlight] = useState(false);
  const [refreshInFlight, setRefreshInFlight] = useState(false);
  const stopInFlightRef = useRef(false);
  const session = snapshot.session;
  const runAction = async (action: () => Promise<unknown>) => {
    try {
      await action();
    } catch (error) {
      host.notify(error instanceof Error ? error.message : "操作未能完成。", "error");
    }
  };
  const runRegeneration = (action: () => Promise<void>) =>
    runAction(() => runOwned ? runOwned(action) : action());
  const stopGeneration = async () => {
    if (stopInFlightRef.current) return;
    stopInFlightRef.current = true;
    setStopInFlight(true);
    try {
      await runAction(() => controller.stop());
    } finally {
      stopInFlightRef.current = false;
      setStopInFlight(false);
    }
  };
  if (!session) {
    return (
      <section aria-labelledby={labelledBy} className="ig-main" id={panelId}>
        <div className="ig-empty-state" role="status">
          <Table2 aria-hidden="true" size={26} />
          <h2>{launching ? "正在连接 LLM 工作台" : "还没有生成记录"}</h2>
        </div>
      </section>
    );
  }
  const canCombine = ["completed", "completed_with_failures", "stopped", "results", "combine"].includes(session.phase);
  const rowsById = new Map(session.template.row_axis.entries.map((entry) => [entry.row_entry_id, entry]));
  const fields = sortFields(session.template.fields);
  const acceptedCount = session.rounds.filter((round) => round.status === "accepted").length;
  const validCount = session.rounds.reduce(
    (count, round) => count + round.rows.filter((row) => row.status === "valid").length, 0,
  );
  const resultError = session.last_error ?? session.rounds.find((round) => round.last_error)?.last_error;
  const selectedRound = session.rounds.find((round) => round.round_id === roundFilter);
  const filteredRounds = selectedRound ? [selectedRound] : session.rounds;
  const displayRows = collectDisplayRows(filteredRounds);
  const pageCount = Math.max(1, Math.ceil(displayRows.length / RESULT_PAGE_SIZE));
  const currentPage = Math.min(page, pageCount - 1);
  const visibleRows = displayRows.slice(currentPage * RESULT_PAGE_SIZE, (currentPage + 1) * RESULT_PAGE_SIZE);
  const roundPageCount = Math.max(1, Math.ceil(filteredRounds.length / ROUND_STATUS_PAGE_SIZE));
  const currentRoundPage = Math.min(roundPage, roundPageCount - 1);
  const visibleRounds = filteredRounds.slice(currentRoundPage * ROUND_STATUS_PAGE_SIZE, (currentRoundPage + 1) * ROUND_STATUS_PAGE_SIZE);
  const actionsBusy = launching || snapshot.active_execution_ref !== null || controller.isBusy() ||
    session.phase === "generating" || session.phase === "stopping";
  return (
    <section aria-labelledby={labelledBy} className="ig-main ig-results-view" id={panelId}>
      <header className="ig-work-heading">
        <div>
          <h2>轮次校阅</h2>
          <p>冻结模板：{session.template.name} · 修订 {session.template.template_revision}</p>
        </div>
        <div className="ig-action-row">
          {refreshOriginal && actionsBusy && snapshot.active_execution_ref === null ? (
            <button className="ig-secondary-button" type="button" disabled={refreshInFlight}
              onClick={() => {
                setRefreshInFlight(true);
                void runAction(refreshOriginal).finally(() => setRefreshInFlight(false));
              }}>
              <RefreshCw aria-hidden="true" size={15} />
              {refreshInFlight ? "正在查询" : "刷新原任务"}
            </button>
          ) : null}
          {session.phase === "generating" || session.phase === "stopping" ? (
            <button className="ig-stop-button" disabled={stopInFlight} type="button" onClick={() => void stopGeneration()}>
              <Square aria-hidden="true" size={15} />
              {stopInFlight ? "正在停止" : session.phase === "stopping" ? "重新尝试停止" : "停止生成"}
            </button>
          ) : null}
          <button className="ig-primary-button" type="button" disabled={!canCombine || actionsBusy} onClick={onCombine}>
            <ArrowRight aria-hidden="true" size={15} />
            进入组合
          </button>
        </div>
      </header>
      {resultError ? <div className="ig-error-box" role="alert">{resultError}</div> : null}
      <div className="ig-result-controls">
        <div aria-live="polite" className="ig-counts">
          <StatusPill status={session.phase} />
          <span>完整轮次 <b>{acceptedCount}/{session.target_rounds}</b></span>
          <span>有效条目 <b>{validCount}</b></span>
        </div>
        {session.rounds.length > 1 ? (
          <label className="ig-inline-label">
            轮次
            <select value={selectedRound?.round_id ?? ""} onChange={(event) => {
              setRoundFilter(event.target.value);
              setPage(0);
              setRoundPage(0);
              setOpenResult(null);
            }}>
              <option value="">全部轮次</option>
              {session.rounds.map((round) => <option key={round.round_id} value={round.round_id}>第 {round.round_index} 轮</option>)}
            </select>
          </label>
        ) : null}
      </div>
      <section aria-label="当前结果和已否决历史">
        {visibleRows.length ? (
          <div className="ig-entry-list">
            {visibleRows.map(({ key, round, row, historyLabel, canRegenerate }, index) => {
              const entry = rowsById.get(row.row_entry_id);
              const expanded = openResult === key;
              const name = entry?.label ?? "未知条目";
              return (
                <EntryDisclosure expanded={expanded} key={key} title={name}
                  ordinal={currentPage * RESULT_PAGE_SIZE + index + 1}
                  onToggle={() => setOpenResult(expanded ? null : key)}
                  summary={<><StatusPill status={row.status} /> 第 {round.round_index} 轮 · 版本 {row.candidate_revision}{historyLabel ? ` · ${historyLabel}` : ""}</>}>
                  {expanded && (
                    <>
                      <dl className="ig-result-details">
                        {fields.map((field) => (
                          <Fragment key={field.field_id}>
                            <dt>{field.label}</dt>
                            <dd>{recordValue(row.values, field.field_id) || "—"}</dd>
                          </Fragment>
                        ))}
                      </dl>
                      {row.rejection_reason ? <p className="ig-note">{row.rejection_reason}</p> : null}
                      {canRegenerate ? (
                        <button className="ig-small-button danger" disabled={actionsBusy} type="button"
                          onClick={() => void runRegeneration(() => controller.rejectAndRegenerateRow(round.round_id, row.row_entry_id))}>
                          <RefreshCw aria-hidden="true" size={14} />
                          否决并重生
                        </button>
                      ) : null}
                    </>
                  )}
                </EntryDisclosure>
              );
            })}
          </div>
        ) : <p className="ig-empty-hint">工作台还没有提交完整一轮结果。</p>}
        <InspirationPagination label="中间结果分页" page={currentPage} pageCount={pageCount} onPage={setPage} />
      </section>
      <section aria-label="轮次状态" className="ig-round-list">
        {visibleRounds.map((round) => (
          <div className="ig-round-card" key={round.round_id}>
            <div>
              <b>第 {round.round_index} 轮</b>
              <StatusPill status={round.status} />
              <span className="ig-note">工作台任务 {round.attempts.length}</span>
              {round.last_error ? <small>{round.last_error}</small> : null}
            </div>
            <button className="ig-small-button danger" disabled={actionsBusy || round.status === "running"} type="button"
              onClick={() => void runRegeneration(() => controller.rejectAndRegenerateRound(round.round_id))}>
              <RefreshCw aria-hidden="true" size={14} />
              否决本轮并重生
            </button>
          </div>
        ))}
        <InspirationPagination label="轮次状态分页" page={currentRoundPage} pageCount={roundPageCount} onPage={setRoundPage} />
      </section>
      {session.phase === "stopped" ? (
        <div className="ig-info-box" role="status">已停止，已通过的完整轮次仍然保留。</div>
      ) : null}
    </section>
  );
}

interface CombinationSavePreferences {
  fileName: string;
  txt: boolean;
  xlsx: boolean;
  destination: CombinationExportDestination;
}

function CombineView({
  snapshot,
  panelId,
  labelledBy,
  host,
  controller,
  statePort,
  preferences,
  onPreferences,
}: {
  snapshot: ComponentSnapshot;
  panelId: string;
  labelledBy: string;
  host: ComponentHostPorts;
  controller: InspirationGeneratorController;
  statePort?: InspirationInstanceStatePort | undefined;
  preferences: CombinationSavePreferences;
  onPreferences: (preferences: CombinationSavePreferences) => void;
}) {
  const session = snapshot.session;
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState("");
  const exporter = getCombinationExporter(host.exporter);
  const exportState = useSyncExternalStore(exporter.subscribe, exporter.snapshot, exporter.snapshot);
  if (!session) return null;
  const rowById = new Map(session.template.row_axis.entries.map((entry) => [entry.row_entry_id, entry]));
  const rows = session.rounds.flatMap((round) =>
    round.rows.filter((row) => row.status === "valid").map((row) => ({
      key: `${round.round_id}:${row.row_entry_id}:${row.candidate_revision}`,
      round, row, entry: rowById.get(row.row_entry_id),
    })),
  );
  const pageCount = Math.max(1, Math.ceil(rows.length / RESULT_PAGE_SIZE));
  const currentPage = Math.min(page, pageCount - 1);
  const visibleRows = rows.slice(currentPage * RESULT_PAGE_SIZE, (currentPage + 1) * RESULT_PAGE_SIZE);
  const current = visibleRows.find((row) => row.key === selected) ?? visibleRows[0];
  const save = () => {
    void exporter.save({
      fileName: preferences.fileName,
      formats: [...(preferences.txt ? ["txt" as const] : []), ...(preferences.xlsx ? ["xlsx" as const] : [])],
      destination: preferences.destination,
      readSnapshot: () => controller.getSnapshot(),
      statePort,
    }).then(outcome => {
      try { host.notify(outcome.message, outcome.status === "saved" ? "success" : outcome.status === "failed" ? "error" : "warning"); }
      catch { /* The on-screen receipt remains available when notification delivery fails. */ }
    });
  };
  return (
    <section aria-labelledby={labelledBy} className="ig-main ig-combine-view" id={panelId}>
      <header className="ig-work-heading">
        <div>
          <h2>组合导出</h2>
          <p>{session.template.name} · {rows.length} 条有效组合</p>
        </div>
      </header>
      <div className="ig-combine-layout">
        <section aria-label="有效组合结果" className="ig-combined-list">
          {current ? (
            <div className="ig-combined-item">
              <label className="ig-label">
                当前组合
                <select value={current.key} onChange={(event) => setSelected(event.target.value)}>
                  {visibleRows.map(({ key, round, entry }) => (
                    <option key={key} value={key}>第 {round.round_index} 轮 · {entry?.label ?? "未知条目"}</option>
                  ))}
                </select>
              </label>
              <textarea
                aria-label={`第 ${current.round.round_index} 轮 ${current.entry?.label ?? ""} 的组合结果`}
                value={current.row.combined_text}
                readOnly
              />
              <InspirationPagination label="组合结果分页" page={currentPage} pageCount={pageCount} onPage={setPage} />
            </div>
          ) : <p className="ig-empty-hint">目前没有可复制的有效结果。</p>}
        </section>
        <aside aria-label="导出设置" className="ig-export-settings">
          <h3>导出设置</h3>
          <div className="ig-save-controls">
            <label className="ig-label ig-file-name">
              文件名
              <input aria-label="保存文件名" disabled={exportState.busy} value={preferences.fileName} maxLength={256}
                onChange={event => onPreferences({ ...preferences, fileName: event.target.value })} />
            </label>
            <div aria-label="保存格式" className="ig-field-options" role="group">
              <label>
                <input aria-label="保存 TXT" disabled={exportState.busy} type="checkbox" checked={preferences.txt}
                  onChange={event => onPreferences({ ...preferences, txt: event.target.checked })} />
                TXT
              </label>
              <label>
                <input aria-label="保存 XLSX" disabled={exportState.busy} type="checkbox" checked={preferences.xlsx}
                  onChange={event => onPreferences({ ...preferences, xlsx: event.target.checked })} />
                XLSX
              </label>
            </div>
            <label className="ig-label">
              保存位置
              <select aria-label="保存位置" value={preferences.destination} disabled={exportState.busy}
                onChange={event => onPreferences({ ...preferences, destination: event.target.value === "user_selected" ? "user_selected" : "resource_data" })}>
                <option value="resource_data">资源目录</option>
                <option value="user_selected">手选目录</option>
              </select>
            </label>
            <button aria-busy={exportState.busy} className="ig-primary-button"
              disabled={exportState.busy || !rows.length || !preferences.fileName.trim() || (!preferences.txt && !preferences.xlsx) ||
                Boolean(snapshot.active_execution_ref) || session.phase === "generating" || session.phase === "stopping"}
              type="button" onClick={save}>
              <Save aria-hidden="true" size={15} />
              {exportState.busy ? "正在保存" : "保存所选格式"}
            </button>
            <div className="ig-save-feedback">
              {exportState.outcome && (
                <div className={exportState.outcome.status === "saved" ? "ig-valid-note" : "ig-info-box"} role="status" aria-live="polite">
                  <p>{exportState.outcome.message}</p>
                  {exportState.outcome.outcomes.length ? (
                    <ul>{exportState.outcome.outcomes.map(file => <li key={file.format}>{file.format.toUpperCase()}：{file.message}</li>)}</ul>
                  ) : null}
                </div>
              )}
              {exportState.receipts.length ? (
                <ul aria-label="已保存文件回执" className="ig-save-receipts">
                  {exportState.receipts.map(receipt => (
                    <li key={receipt.id}>
                      {receipt.format.toUpperCase()}：{receipt.displayName}
                      <small>（{receipt.rowCount} 条有效结果，{receipt.destination === "resource_data" ? "资源目录" : "手选目录"}）</small>
                    </li>
                  ))}
                </ul>
              ) : null}
            </div>
          </div>
        </aside>
      </div>
    </section>
  );
}

export function InspirationGeneratorView({
  host,
  initialTemplate = DEFAULT_INSPIRATION_TEMPLATE,
  controller: providedController,
  statePort,
  taskRecovery,
  requireProjectionCurrent,
}: InspirationGeneratorProps) {
  const viewId = `ig-${useId().replace(/:/gu, "")}`;
  const { controller, snapshot } = useController(
    host,
    initialTemplate,
    providedController,
  );
  const [restoredView] = useState(() => statePort?.getViewState());
  const [draft, setDraft] = useState<TemplateDefinition>(() =>
    cloneTemplate(restoredView?.draft ?? initialTemplate),
  );
  const [extraPrompt, setExtraPrompt] = useState<RichDocument>(() =>
    cloneRichDocument(restoredView?.extra_prompt ?? emptyRichDocument()),
  );
  const [rounds, setRounds] = useState(restoredView?.rounds_input ?? 5);
  const [stage, setStage] = useState<InspirationViewStage>(
    () => restoredView?.stage ?? "setup",
  );
  const [setupSection, setSetupSection] = useState<InspirationSetupSection>(
    () => draft.row_axis.entries.length ? "rows" : "task",
  );
  const [savePreferences, setSavePreferences] = useState<CombinationSavePreferences>(() => ({
    fileName: snapshot.session?.template.name ?? initialTemplate.name,
    txt: true, xlsx: true, destination: "resource_data",
  }));
  const exportSessionRef = useRef(snapshot.session?.generation_session_id ?? null);
  useEffect(() => {
    const sessionId = snapshot.session?.generation_session_id ?? null;
    if (sessionId === exportSessionRef.current) return;
    exportSessionRef.current = sessionId;
    if (snapshot.session) setSavePreferences(previous => ({ ...previous, fileName: snapshot.session!.template.name }));
  }, [snapshot.session?.generation_session_id, snapshot.session?.template.name]);
  const [errors, setErrors] = useState<string[]>([]);
  const draftRevision = useRef(statePort?.getDraftRevision?.() ?? 0);
  const draftWriter = useRef(Symbol("inspiration-draft-view"));
  const observedDraft = useRef<string | null>(null);
  const queuedDraft = useRef<Promise<void>>(Promise.resolve());
  const [launching, setLaunching] = useState(false);
  const launchingRef = useRef(false);
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  const [templateLibrary, setTemplateLibrary] = useState<TemplateDefinition[]>(
    () => {
      if (restoredView)
        return restoredView.template_library.map(cloneTemplate);
      const defaults = BUILT_IN_TEMPLATES.map((template) =>
        cloneTemplate(template),
      );
      return defaults.some(
        (template) => template.template_id === initialTemplate.template_id,
      )
        ? defaults
        : [...defaults, cloneTemplate(initialTemplate)];
    },
  );
  const [selectedTemplateId, setSelectedTemplateId] = useState(
    restoredView?.selected_template_id ?? initialTemplate.template_id,
  );
  const [promptImagePreviews, setPromptImagePreviews] = useState<
    ReadonlyMap<string, PromptImageAttachment>
  >(() => new Map());
  const promptImagePreviewsRef =
    useRef<ReadonlyMap<string, PromptImageAttachment>>(promptImagePreviews);
  const rememberPromptImagePreviews = (
    images: readonly PromptImageAttachment[],
  ) => {
    if (images.length === 0) return;
    const next = new Map(promptImagePreviewsRef.current);
    const replaced: PromptImageAttachment[] = [];
    for (const image of images) {
      const previous = next.get(image.binding.asset_id);
      if (previous !== undefined) replaced.push(previous);
      next.set(image.binding.asset_id, image);
    }
    releasePromptImagePreviews(replaced);
    promptImagePreviewsRef.current = next;
    setPromptImagePreviews(next);
  };
  useEffect(() => {
    promptImagePreviewsRef.current = promptImagePreviews;
  }, [promptImagePreviews]);
  useEffect(() => {
    const activeAssetIds = new Set<string>();
    const collect = (richDocument: RichDocument) => {
      for (const part of richDocument.parts) {
        if (part.kind === "image" && "binding" in part) {
          activeAssetIds.add(part.asset_ref);
        }
      }
    };
    collect(extraPrompt);
    for (const field of draft.fields) collect(field.explanation);
    for (const template of templateLibrary) {
      for (const field of template.fields) collect(field.explanation);
    }
    const stale = [...promptImagePreviewsRef.current.entries()].filter(
      ([assetId]) => !activeAssetIds.has(assetId),
    );
    if (stale.length === 0) return;
    releasePromptImagePreviews(stale.map(([, image]) => image));
    const next = new Map(promptImagePreviewsRef.current);
    for (const [assetId] of stale) next.delete(assetId);
    promptImagePreviewsRef.current = next;
    setPromptImagePreviews(next);
  }, [draft, extraPrompt, templateLibrary]);
  useEffect(
    () => () => {
      releasePromptImagePreviews([...promptImagePreviewsRef.current.values()]);
      promptImagePreviewsRef.current = new Map();
    },
    [],
  );
  useLayoutEffect(() => {
    if (!statePort?.subscribeBusinessDraft) return;
    const writer = draftWriter.current;
    const unsubscribe = statePort.subscribeDraft?.((next, revision) => {
      if (revision <= draftRevision.current) return;
      draftRevision.current = revision;
      observedDraft.current = inspirationContentFingerprint(sharedInspirationDraft(next));
      setDraft(next.draft);
      setExtraPrompt(next.extra_prompt);
      setRounds(next.rounds_input);
      setTemplateLibrary(next.template_library);
      setSelectedTemplateId(next.selected_template_id);
    });
    return () => {
      unsubscribe?.();
      statePort.releaseDraftWriter?.(writer);
    };
  }, [statePort]);
  useLayoutEffect(() => {
    const next = {
      draft,
      extra_prompt: extraPrompt,
      rounds_input: rounds,
      stage,
      template_library: templateLibrary,
      selected_template_id: selectedTemplateId,
    };
    if (!statePort?.subscribeBusinessDraft) {
      statePort?.updateViewState(next);
      return;
    }
    const fingerprint = inspirationContentFingerprint(sharedInspirationDraft(next));
    const previous = observedDraft.current ??
      (restoredView ? inspirationContentFingerprint(sharedInspirationDraft(restoredView)) : null);
    observedDraft.current = fingerprint;
    if (previous === fingerprint) return;
    const expected = draftRevision.current;
    queuedDraft.current = queuedDraft.current.catch(() => undefined).then(async () => {
      const proof = await requireProjectionCurrent?.();
      const result = await statePort.updateViewState(next, expected, draftWriter.current, proof);
      if (typeof result === "number") draftRevision.current = Math.max(draftRevision.current, result);
    }).catch((error: unknown) => {
      setErrors(["草稿已变化或当前不可保存，已重新读取。请核对后再操作。"]);
      throw error;
    });
    void queuedDraft.current.catch(() => undefined);
  }, [
    draft,
    extraPrompt,
    rounds,
    restoredView,
    selectedTemplateId,
    stage,
    statePort,
    templateLibrary,
    requireProjectionCurrent,
  ]);
  const busy =
    launching ||
    controller.isBusy() ||
    Boolean(snapshot.active_execution_ref) ||
    snapshot.session?.phase === "generating" ||
    snapshot.session?.phase === "stopping";
  const reattachRequiredAssetIds = new Set(
    snapshot.reattach_required_asset_ids,
  );
  const sessionTerminal = Boolean(
    snapshot.session &&
      [
        "completed",
        "completed_with_failures",
        "stopped",
        "results",
        "combine",
      ].includes(snapshot.session.phase),
  );
  // Offer new bundled templates without changing a saved draft or its library on open.
  const availableTemplates = new Map(templateLibrary.map((template) => [template.template_id, template]));
  if (selectedTemplateId === draft.template_id && !availableTemplates.has(selectedTemplateId)) {
    availableTemplates.set(selectedTemplateId, draft);
  }
  for (const template of BUILT_IN_TEMPLATES) {
    if (!availableTemplates.has(template.template_id)) availableTemplates.set(template.template_id, template);
  }
  const selectedTemplate = availableTemplates.get(selectedTemplateId);
  const applyTemplate = (template: TemplateDefinition) => {
    if (busy) return;
    const nextLibrary = templateLibrary.some(
      (item) => item.template_id === template.template_id,
    )
      ? templateLibrary
      : [...templateLibrary, cloneTemplate(template)];
    if (!templateLibraryFitsCache(nextLibrary)) {
      setErrors([
        "当前实例的模板缓存已达到安全容量，请先删除不再需要的自定义模板。",
      ]);
      return;
    }
    setDraft(cloneTemplate(template));
    setSelectedTemplateId(template.template_id);
    setTemplateLibrary(nextLibrary);
    setSetupSection(template.row_axis.entries.length ? "rows" : "task");
    setDeleteConfirmOpen(false);
    setErrors([]);
  };
  const copyDraftTemplate = () => {
    if (busy) return;
    const copy = cloneTemplate(draft);
    copy.template_id = localIdFactory.next("template");
    copy.template_revision = 1;
    copy.name = `${draft.name || "未命名模板"} 副本`;
    copy.built_in = false;
    if (!templateLibraryFitsCache([...templateLibrary, copy])) {
      setErrors([
        "当前实例的模板缓存已达到安全容量，请先删除不再需要的自定义模板。",
      ]);
      return;
    }
    setTemplateLibrary((current) => [...current, copy]);
    setDraft(copy);
    setSelectedTemplateId(copy.template_id);
    setDeleteConfirmOpen(false);
    host.notify("已建立模板副本。", "success");
  };
  const deleteSelectedTemplate = () => {
    if (busy || selectedTemplate?.built_in) return;
    const nextLibrary = templateLibrary.filter(
      (template) => template.template_id !== selectedTemplateId,
    );
    const fallback =
      nextLibrary[0] ?? cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
    setTemplateLibrary(nextLibrary.length ? nextLibrary : [fallback]);
    setDraft(cloneTemplate(fallback));
    setSelectedTemplateId(fallback.template_id);
    setSetupSection(fallback.row_axis.entries.length ? "rows" : "task");
    setDeleteConfirmOpen(false);
    setErrors([]);
    host.notify("模板已从当前组件实例删除。", "success");
  };
  const saveDraftTemplate = () => {
    const validation = validateTemplate(draft);
    const combination = compileTemplateCombination(draft);
    if (!combination.ok)
      validation.push(...combination.errors.map((error) => error.message));
    if (validation.length) {
      setErrors(validation);
      return;
    }
    const next = cloneTemplate(draft);
    if (next.built_in) {
      next.template_id = localIdFactory.next("template");
      next.template_revision = 1;
      next.built_in = false;
    } else {
      next.template_revision += 1;
    }
    const exists = templateLibrary.some(
      (template) => template.template_id === next.template_id,
    );
    const nextLibrary = exists
      ? templateLibrary.map((template) =>
          template.template_id === next.template_id ? next : template,
        )
      : [...templateLibrary, next];
    if (!templateLibraryFitsCache(nextLibrary)) {
      setErrors([
        "当前实例的模板缓存已达到安全容量，请先删除不再需要的自定义模板。",
      ]);
      return;
    }
    setTemplateLibrary(nextLibrary);
    setDraft(next);
    setSelectedTemplateId(next.template_id);
    setErrors([]);
    host.notify("模板已保存在当前组件实例中。", "success");
  };
  const runGenerate = async (count: number) => {
    if (launchingRef.current || controller.isBusy()) return;
    const validation = validateTemplate(draft);
    const combination = compileTemplateCombination(draft);
    if (!combination.ok)
      validation.push(...combination.errors.map((error) => error.message));
    if (!Number.isSafeInteger(count) || count < 1)
      validation.push("轮数必须是正整数。");
    if (validation.length) {
      setErrors(validation);
      setStage("setup");
      return;
    }
    launchingRef.current = true;
    setLaunching(true);
    setErrors([]);
    try {
      const pendingDraft = queuedDraft.current;
      const generate = async () => {
        await pendingDraft;
        const committed = statePort?.subscribeBusinessDraft ? statePort.getViewState() : undefined;
        // A one-round action does not change the saved batch preference.
        if (committed && (committed.rounds_input !== rounds ||
            inspirationContentFingerprint([committed.draft, committed.extra_prompt]) !==
            inspirationContentFingerprint([draft, extraPrompt]))) {
          throw new Error("草稿已变化，请核对后再生成。");
        }
        const expectedDraftRevision = committed ? statePort?.getDraftRevision?.() : undefined;
        controller.setTemplate(committed?.draft ?? draft);
        controller.setExtraPrompt(committed?.extra_prompt ?? extraPrompt);
        return controller.generate(count, expectedDraftRevision);
      };
      setStage("results");
      // The shared service acquires its task holder before generate awaits the draft.
      await (statePort?.runOwned?.(generate, requireProjectionCurrent) ?? generate());
    } catch (error) {
      host.notify(
        error instanceof Error ? error.message : "生成未能开始。",
        "error",
      );
      if (!controller.getSnapshot().session) setStage("setup");
    } finally {
      launchingRef.current = false;
      setLaunching(false);
    }
  };
  const openCombine = () => {
    try {
      controller.combine();
      setStage("combine");
    } catch (error) {
      host.notify(
        error instanceof Error ? error.message : "暂时不能组合。",
        "warning",
      );
    }
  };
  const tabId = (id: InspirationViewStage) => `${viewId}-tab-${id}`;
  const panelId = (id: InspirationViewStage) => `${viewId}-panel-${id}`;
  const tabs = [
    { id: "setup", label: "模板编排", icon: SlidersHorizontal },
    { id: "results", label: "中间结果", icon: Table2 },
    { id: "combine", label: "组合导出", icon: FileOutput },
  ] as const;
  const resultCount = snapshot.session?.rounds.reduce(
    (count, round) => count + round.rows.filter((row) => row.status === "valid").length, 0,
  );
  const templateToolbar = (
    <div className="ig-template-toolbar">
      <label className="ig-template-select">
        <span>模板</span>
        <select aria-label="当前模板" disabled={busy} value={selectedTemplateId}
          onChange={(event) => {
            const template = availableTemplates.get(event.target.value);
            if (template) applyTemplate(template);
          }}>
          {[...availableTemplates.values()].map((template) => (
            <option key={template.template_id} value={template.template_id}>
              {template.name}{template.built_in ? " · 内置" : " · 当前实例"}
            </option>
          ))}
        </select>
      </label>
      <div className="ig-action-row">
        <button aria-label="新建模板" className="ig-icon-button" disabled={busy} title="新建模板" type="button"
          onClick={() => applyTemplate(createEmptyTemplate())}>
          <FilePlus2 aria-hidden="true" size={16} />
        </button>
        <button aria-label="复制当前模板" className="ig-icon-button" disabled={busy} title="复制当前模板" type="button"
          onClick={copyDraftTemplate}>
          <Copy aria-hidden="true" size={16} />
        </button>
        <button aria-label="删除当前模板" className="ig-icon-button danger"
          disabled={busy || Boolean(selectedTemplate?.built_in)} title={selectedTemplate?.built_in ? "内置模板不能删除" : "删除模板"}
          type="button" onClick={() => setDeleteConfirmOpen(true)}>
          <Trash2 aria-hidden="true" size={16} />
        </button>
      </div>
      {deleteConfirmOpen ? (
        <div className="ig-delete-confirm">
          <span role="status">确认删除当前模板？</span>
          <button className="ig-small-button" type="button" onClick={() => setDeleteConfirmOpen(false)}>取消</button>
          <button className="ig-small-button danger" disabled={busy} type="button" onClick={deleteSelectedTemplate}>确认删除</button>
        </div>
      ) : null}
    </div>
  );
  return (
    <div className="ig-shell">
      <header className="ig-header">
        <span className="ig-brand-mark"><Layers aria-hidden="true" size={22} /></span>
        <div>
          <span className="ig-breadcrumb">易辰工作区 / 创作组件</span>
          <h1>灵感生成</h1>
        </div>
      </header>
      <div aria-label="组件页面" className="ig-tabs" role="radiogroup">
        {tabs.map(({ id, label, icon: Icon }) => {
          const disabled = id === "combine" && (!sessionTerminal || busy);
          return (
          <label data-active={stage === id} data-disabled={disabled} id={tabId(id)} key={id}>
            <input aria-controls={panelId(id)} checked={stage === id} className="ig-sr-only ig-tab-radio"
              disabled={disabled} name={`${viewId}-stage`} type="radio"
              onChange={id === "combine" ? openCombine : () => setStage(id)} />
            <Icon aria-hidden="true" size={16} />
            {label}
            {id === "results" && resultCount !== undefined ? <span aria-hidden="true">{resultCount}</span> : null}
          </label>
          );
        })}
      </div>
      {taskRecovery}
      {tabs.filter(({ id }) => id !== stage).map(({ id }) => (
        <div hidden id={panelId(id)} key={id} />
      ))}
      {stage === "setup" ? (
        <InspirationTemplateEditor
          host={host}
          panelId={panelId("setup")}
          labelledBy={tabId("setup")}
          toolbar={templateToolbar}
          section={setupSection}
          setSection={setSetupSection}
          key={selectedTemplateId}
          draft={draft}
          setDraft={setDraft}
          extraPrompt={extraPrompt}
          setExtraPrompt={setExtraPrompt}
          rounds={rounds}
          setRounds={setRounds}
          onGenerate={() => void runGenerate(1)}
          onGenerateBatch={() => void runGenerate(rounds)}
          onSaveTemplate={saveDraftTemplate}
          busy={busy}
          errors={errors}
          promptImagePreviews={promptImagePreviews}
          rememberPromptImagePreviews={rememberPromptImagePreviews}
          reattachRequiredAssetIds={reattachRequiredAssetIds}
        />
      ) : null}
      {stage === "results" ? (
        <ResultsView
          controller={controller}
          snapshot={snapshot}
          host={host}
          launching={launching}
          panelId={panelId("results")}
          labelledBy={tabId("results")}
          onCombine={openCombine}
          refreshOriginal={statePort?.refreshOriginal}
          runOwned={async (operation) => {
            return statePort?.runOwned?.(operation, requireProjectionCurrent) ?? operation();
          }}
        />
      ) : null}
      {stage === "combine" ? (
        <CombineView
          snapshot={snapshot}
          panelId={panelId("combine")}
          labelledBy={tabId("combine")}
          host={host}
          controller={controller}
          statePort={statePort}
          preferences={savePreferences}
          onPreferences={setSavePreferences}
        />
      ) : null}
    </div>
  );
}
