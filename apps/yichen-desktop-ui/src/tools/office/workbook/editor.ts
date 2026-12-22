import {
  CommandType,
  type ICellData,
  ICommandService,
  type IDisposable,
  IUndoRedoService,
  IUniverInstanceService,
  LifecycleService,
  LifecycleStages,
} from "@univerjs/core";
import {
  DocsUIMenuSchema,
  IEditorService,
  IRenderManagerService,
  ISheetClipboardService,
  type MenuConfig,
  UniverSheetsCorePreset,
} from "@univerjs/preset-sheets-core";
import coreCss from "@univerjs/preset-sheets-core/lib/index.css?inline";
import coreZhCN from "@univerjs/preset-sheets-core/locales/zh-CN";
import { UniverSheetsFilterPreset } from "@univerjs/preset-sheets-filter";
import filterCss from "@univerjs/preset-sheets-filter/lib/index.css?inline";
import filterZhCN from "@univerjs/preset-sheets-filter/locales/zh-CN";
import { UniverSheetsSortPreset } from "@univerjs/preset-sheets-sort";
import sortCss from "@univerjs/preset-sheets-sort/lib/index.css?inline";
import sortZhCN from "@univerjs/preset-sheets-sort/locales/zh-CN";
import {
  createUniver,
  LocaleType,
  LogLevel,
  mergeLocales,
} from "@univerjs/presets";
import { installComponentStyleSheet } from "../../../components/component-style-loader.js";
import type {
  OfficeEditorOptions,
  OfficeEditorPresentation,
  OfficeEditorSnapshot,
  OfficeEditorState,
  WorkbookEditorHandle,
} from "../contracts/editor.js";
import {
  type NativeWorkbookDocument,
  OFFICE_BUDGETS,
} from "../contracts/models.js";
import {
  assertParsedWorkbookFormulas,
  validateParsedWorkbookFormula,
  validatePendingWorkbookFormula,
} from "./formula.js";
import {
  assertWorkbookDocument,
  WORKBOOK_PROFILE,
  type WorkbookIssue,
  WorkbookValidationError,
} from "./model.js";
import workbookCss from "./workbook.css?inline";

export type WorkbookCellValue = string | number | boolean | ICellData;
export type WorkbookFormat = Readonly<{
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  fontFamily?: "Microsoft YaHei" | "SimSun" | "Arial" | "Calibri";
  fontSize?: number;
  color?: string;
  background?: string;
  numberFormat?: string;
  horizontalAlign?: "left" | "center" | "right";
  verticalAlign?: "top" | "middle" | "bottom";
  wrap?: boolean;
}>;

/** Typed local operations share the same engine, permissions, and undo history as its UI. */
export interface NativeWorkbookEditor extends WorkbookEditorHandle {
  setValues(
    sheetId: string,
    range: string,
    values: WorkbookCellValue[][],
  ): void;
  select(sheetId: string, range: string): void;
  startEditing(): boolean;
  addSheet(name: string): string;
  renameSheet(sheetId: string, name: string): void;
  removeSheet(sheetId: string): void;
  duplicateSheet(sheetId: string): string;
  moveSheet(sheetId: string, index: number): void;
  insertRows(sheetId: string, index: number, count?: number): void;
  deleteRows(sheetId: string, index: number, count?: number): void;
  insertColumns(sheetId: string, index: number, count?: number): void;
  deleteColumns(sheetId: string, index: number, count?: number): void;
  setRowHeight(sheetId: string, index: number, height: number): void;
  setColumnWidth(sheetId: string, index: number, width: number): void;
  format(sheetId: string, range: string, format: WorkbookFormat): void;
  merge(sheetId: string, range: string): void;
  unmerge(sheetId: string, range: string): void;
  freeze(sheetId: string, rows: number, columns: number): void;
  sort(
    sheetId: string,
    range: string,
    column: number,
    ascending?: boolean,
  ): void;
  filter(
    sheetId: string,
    range: string,
    column?: number,
    values?: string[],
  ): void;
  clearFilter(sheetId: string): void;
  copy(): Promise<void>;
  paste(): Promise<void>;
  getLastError(): string | null;
}

export class WorkbookInputPendingError extends Error {
  constructor(message = "中文输入尚未提交，请完成当前输入后重试。") {
    super(message);
    this.name = "WorkbookInputPendingError";
  }
}

const sessions = new Set<{ blur(): void }>();
const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

function workbookMenuConfig(): MenuConfig {
  const config: MenuConfig = {};
  // Docs remains the cell-input engine; sheet ribbon commands route inline formatting to it.
  for (const [position, group] of Object.entries(DocsUIMenuSchema)) {
    if (!position.startsWith("ribbon.") || !isObject(group)) continue;
    for (const [id, item] of Object.entries(group)) {
      if (
        id.startsWith("doc.") &&
        isObject(item) &&
        typeof item.menuItemFactory === "function"
      )
        config[id] = { hidden: true };
    }
  }
  return config;
}

const emptyRuntimeMetadata = new Set([
  "SHEET_RANGE_PROTECTION_PLUGIN",
  "SHEET_AuthzIoMockService_PLUGIN",
  "SHEET_WORKSHEET_PROTECTION_PLUGIN",
  "SHEET_WORKSHEET_PROTECTION_POINT_PLUGIN",
  "SHEET_DEFINED_NAME_PLUGIN",
  "SHEET_RANGE_THEME_MODEL_PLUGIN",
]);

function isEmptyRuntimeResource(data: string): boolean {
  if (data === "") return true;
  try {
    const value: unknown = JSON.parse(data);
    return isObject(value) && Object.keys(value).length === 0;
  } catch {
    return false;
  }
}

function omitUndefinedEngineProperties(value: unknown): void {
  if (!isObject(value)) return;
  if (Array.isArray(value)) {
    for (const child of value) {
      if (child === undefined)
        throw new TypeError(
          "Engine snapshot contains an undefined array item.",
        );
      omitUndefinedEngineProperties(child);
    }
    return;
  }
  for (const [key, child] of Object.entries(value)) {
    if (child === undefined) delete value[key];
    else omitUndefinedEngineProperties(child);
  }
}

export async function createWorkbookEditor(
  options: OfficeEditorOptions<"workbook">,
): Promise<NativeWorkbookEditor> {
  assertWorkbookDocument(options.document);
  assertParsedWorkbookFormulas(options.document);
  if (typeof window === "undefined" || typeof document === "undefined") {
    throw new Error(
      "Workbook UI requires a DOM. Import workbook/model for headless model operations.",
    );
  }
  const source = structuredClone(options.document);
  let generation = options.initialGeneration ?? 0;
  if (!Number.isSafeInteger(generation) || generation < 0)
    throw new RangeError("Invalid initial workbook generation.");
  let savedGeneration = options.initialDirty ? generation - 1 : generation;
  let explicitlyReadOnly = options.readOnly ?? false;
  let presentation = options.presentation ?? "full";
  let disposed = false;
  let composing = false;
  let mounted = false;
  let lastError: string | null = null;
  let pendingCellError: WorkbookValidationError | null = null;
  let rejectedCellCommand: { error: WorkbookValidationError } | null = null;
  let flushTail: Promise<unknown> = Promise.resolve();
  const listeners = new Set<(state: OfficeEditorState) => void>();
  const compositionWaiters = new Set<(error?: Error) => void>();
  const disposables: IDisposable[] = [];
  const domController = new AbortController();

  const root = document.createElement("section");
  root.className = "office-workbook";
  root.dataset.officeKind = "workbook";
  root.dataset.documentId = source.id;
  root.setAttribute("aria-label", `${source.title} 工作簿`);
  const viewport = document.createElement("div");
  viewport.className = "office-workbook__viewport";
  const errorBar = document.createElement("div");
  errorBar.className = "office-workbook__error";
  errorBar.setAttribute("role", "alert");
  errorBar.hidden = true;
  const statusBar = document.createElement("div");
  statusBar.className = "office-workbook__status";
  statusBar.setAttribute("aria-live", "polite");
  root.append(viewport, errorBar, statusBar);
  const parking = document.createElement("div");
  parking.className = "office-workbook-parking";
  parking.setAttribute("aria-hidden", "true");
  parking.append(root);
  document.body.append(parking);

  let disposeRuntime: (() => void) | undefined;
  let releaseStyles: (() => void) | undefined;
  let registeredSession: { blur(): void } | undefined;
  try {
    releaseStyles = installComponentStyleSheet(
      "yichen.text_editor.office.workbook.v1",
      `${coreCss}\n${filterCss}\n${sortCss}\n${workbookCss}`,
    );
    const { univer, univerAPI: api } = createUniver({
      locale: LocaleType.ZH_CN,
      logLevel: LogLevel.ERROR,
      logCommandExecution: false,
      locales: {
        [LocaleType.ZH_CN]: mergeLocales(coreZhCN, filterZhCN, sortZhCN),
      },
      presets: [
        UniverSheetsCorePreset({
          container: viewport,
          header: true,
          toolbar: true,
          ribbonType: "simple",
          menu: workbookMenuConfig(),
          footer: {
            sheetBar: true,
            statisticBar: true,
            menus: true,
            zoomSlider: true,
          },
          formulaBar: true,
          disableAutoFocus: true,
          customFontFamily: [
            { label: "微软雅黑", value: "Microsoft YaHei" },
            { label: "宋体", value: "SimSun" },
            { label: "Arial", value: "Arial" },
            { label: "Calibri", value: "Calibri" },
          ],
        }),
        UniverSheetsFilterPreset(),
        UniverSheetsSortPreset(),
      ],
    });
    disposeRuntime = () => univer.dispose();
    const workbook = api.createWorkbook(source.model);
    const unitId = workbook.getId();
    const injector = univer.__getInjector();
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error("工作簿界面初始化超时。")),
        10_000,
      );
      injector
        .get(LifecycleService)
        .onStage(LifecycleStages.Rendered)
        .then(
          () => {
            clearTimeout(timer);
            resolve();
          },
          (error) => {
            clearTimeout(timer);
            reject(error);
          },
        );
    });
    const history = injector.get(IUndoRedoService);
    const commands = injector.get(ICommandService);
    const instances = injector.get(IUniverInstanceService);
    const editors = injector.get(IEditorService);
    const renders = injector.get(IRenderManagerService);
    const clipboard = injector.get(ISheetClipboardService);
    const session = {
      blur: () => {
        editors.blur();
        instances.focusUnit(null);
      },
    };
    registeredSession = session;
    sessions.add(session);
    let ready = false;

    function effectiveReadOnly(): boolean {
      return explicitlyReadOnly || presentation === "read";
    }

    function checkLive(): void {
      if (disposed) throw new Error("Workbook editor has been disposed.");
    }

    function checkWritable(): void {
      checkLive();
      if (effectiveReadOnly()) throw new Error("工作簿为只读，不能修改。");
    }

    function rename(title: string): void {
      checkWritable();
      if (
        typeof title !== "string" ||
        title.length > 256 ||
        title.includes("\0")
      )
        throw new TypeError("Invalid workbook title.");
      if (composing || workbook.isCellEditing())
        throw new WorkbookInputPendingError();
      const previous = workbook.getName();
      if (previous === title) return;
      focus();
      // Univer's setName command omits history; reuse its mutation in the existing stack.
      const id = "sheet.mutation.set-workbook-name";
      const undo = { id, params: { unitId, name: previous } };
      const redo = { id, params: { unitId, name: title } };
      if (!commands.syncExecuteCommand(id, redo.params))
        throw new Error("Workbook rename was rejected.");
      history.pushUndoRedo({
        unitID: unitId,
        undoMutations: [undo],
        redoMutations: [redo],
      });
      emit();
    }

    function state(): OfficeEditorState {
      const status = disposed
        ? { undos: 0, redos: 0 }
        : history.getUndoRedoStatus(unitId);
      return Object.freeze({
        generation,
        dirty: generation !== savedGeneration || composing || (!disposed && workbook.isCellEditing()),
        readOnly: effectiveReadOnly(),
        composing,
        canUndo: !effectiveReadOnly() && status.undos > 0,
        canRedo: !effectiveReadOnly() && status.redos > 0,
        disposed,
      });
    }

    function emit(): void {
      const value = state();
      root.dataset.readonly = String(value.readOnly);
      root.dataset.presentation = presentation;
      if (!disposed)
        root.setAttribute("aria-label", `${workbook.getName()} 工作簿`);
      statusBar.textContent = value.readOnly
        ? "只读"
        : composing
          ? "正在输入"
          : value.dirty
            ? "未保存"
            : "已保存";
      for (const listener of listeners) listener(value);
    }

    function fail(error: unknown): void {
      lastError = error instanceof Error ? error.message : String(error);
      errorBar.textContent = lastError;
      errorBar.hidden = false;
    }

    function clearError(): void {
      lastError = null;
      errorBar.hidden = true;
      errorBar.textContent = "";
    }

    function changed(): void {
      if (!ready || disposed) return;
      generation += 1;
      emit();
    }

    function focus(): void {
      for (const other of sessions) if (other !== session) other.blur();
      instances.focusUnit(unitId);
    }

    function sheet(sheetId: string) {
      const result = workbook.getSheetBySheetId(sheetId);
      if (!result) throw new Error(`Unknown worksheet: ${sheetId}`);
      return result;
    }

    function editableSheet(sheetId: string) {
      checkWritable();
      focus();
      return sheet(sheetId);
    }

    function inspectInput(value: unknown): WorkbookIssue[] {
      const issues: WorkbookIssue[] = [];
      const queue: unknown[] = [value];
      let count = 0;
      while (queue.length) {
        const item = queue.pop();
        if (++count > OFFICE_BUDGETS.maxPopulatedCells * 8) {
          issues.push({
            code: "budget.paste",
            location: "input",
            message: "粘贴的数据超过工作簿预算。",
          });
          break;
        }
        if (typeof item === "string" && item.startsWith("="))
          issues.push(...validateParsedWorkbookFormula(item));
        else if (isObject(item)) {
          if (typeof item.f === "string" && item.f)
            issues.push(...validateParsedWorkbookFormula(item.f));
          else if (
            typeof item.v === "string" &&
            item.v.startsWith("=") &&
            item.t !== 4
          )
            issues.push(...validateParsedWorkbookFormula(item.v));
          if (
            typeof item.v === "string" &&
            item.v.length > WORKBOOK_PROFILE.limits.maxCellCharacters
          )
            issues.push({
              code: "budget.cell",
              location: "input",
              message: "单元格文本超过 32767 字符。",
            });
          queue.push(
            ...Object.entries(item)
              .filter(([key]) => key !== "v" && key !== "f")
              .map(([, value]) => value),
          );
        }
        if (issues.length > 10) break;
      }
      return issues;
    }

    function rejectInput(issues: WorkbookIssue[]): WorkbookValidationError {
      const error = new WorkbookValidationError(issues);
      fail(error);
      return error;
    }

    disposables.push(
      api.addEvent(api.Event.BeforeSheetEditEnd, (event) => {
        if (!ready || event.workbook.getId() !== unitId || !workbook.isCellEditing()) return;
        if (!event.isConfirm) return; // Escape must always drop the active input, not other edits.
        const value = (event.value.getData().body?.dataStream ?? "").replace(/\r\n$/u, "");
        const textFormat = event.worksheet.getRange(event.row, event.column).getNumberFormat() === "@";
        const issues = !textFormat && value.startsWith("=") ? validatePendingWorkbookFormula(value) : [];
        if (value.length > WORKBOOK_PROFILE.limits.maxCellCharacters)
          issues.push({ code: "budget.cell", location: "input", message: "单元格文本超过 32767 字符。" });
        if (issues.length) {
          event.cancel = true;
          pendingCellError = rejectInput(issues);
        }
      }),
      api.addEvent(api.Event.SheetEditStarted, (event) => {
        if (ready && event.workbook.getId() === unitId) emit();
      }),
      api.addEvent(api.Event.SheetEditEnded, (event) => {
        if (!ready || event.workbook.getId() !== unitId) return;
        if (pendingCellError) clearError();
        pendingCellError = null;
        emit();
      }),
    );

    disposables.push(
      clipboard.addClipboardHook({
        id: "yichen-workbook-basic-profile",
        priority: 10_000,
        onBeforePaste: () => !effectiveReadOnly(),
        onPasteCells(_from, _to, data) {
          const issues = inspectInput(data.getMatrix());
          if (issues.length) throw rejectInput(issues);
          return { undos: [], redos: [] };
        },
        onPastePlainText(_to, text) {
          const issues = /[\r\n]/.test(text) ? [] : inspectInput(text);
          if (issues.length) throw rejectInput(issues);
          return { undos: [], redos: [] };
        },
      }),
    );

    disposables.push(
      api.addEvent(api.Event.BeforeCommandExecute, (event) => {
        if (!ready) return;
        if (
          event.type === CommandType.COMMAND &&
          event.id === "sheet.command.set-workbook-name"
        ) {
          event.cancel = true;
          try {
            rename(
              isObject(event.params) ? String(event.params.name ?? "") : "",
            );
          } catch (error) {
            fail(error);
          }
          return;
        }
        const persistentCommand =
          event.type === CommandType.COMMAND &&
          (/^sheet\./.test(event.id) ||
            /^univer\.command\.(undo|redo)$/.test(event.id));
        if (
          effectiveReadOnly() &&
          persistentCommand &&
          !/copy|scroll|selection|activate|zoom/.test(event.id)
        ) {
          event.cancel = true;
          return;
        }
        if (
          (event.type === CommandType.MUTATION ||
            event.type === CommandType.COMMAND) &&
          !event.options?.applyFormulaCalculationResult
        ) {
          const issues =
            /set-range-values|set-formula|paste|insert-sheet|copy-sheet/.test(
              event.id,
            )
              ? inspectInput(event.params)
              : [];
          if (
            /insert-sheet|copy-sheet/.test(event.id) &&
            workbook.getNumSheets() >= OFFICE_BUDGETS.maxSheets
          )
            issues.push({
              code: "budget.sheets",
              location: "workbook",
              message: "工作簿最多包含 32 张工作表。",
            });
          if (issues.length) {
            event.cancel = true;
            const error = rejectInput(issues);
            if (/set-range-values|set-formula/.test(event.id)) rejectedCellCommand = { error };
          } else if (/set-range-values|set-formula/.test(event.id)) {
            clearError();
          }
        }
      }),
    );
    disposables.push(
      api.addEvent(api.Event.CommandExecuted, (event) => {
        if (
          !ready ||
          event.type !== CommandType.MUTATION ||
          !event.id.startsWith("sheet.")
        )
          return;
        // Derived formula results are not user edits; the formula session settles them in flush().
        if (event.options?.onlyLocal || /formula|calculation/.test(event.id))
          return;
        changed();
      }),
    );
    const historySubscription = history.undoRedoStatus$.subscribe(() => {
      if (ready) emit();
    });
    disposables.push({ dispose: () => historySubscription.unsubscribe() });

    root.addEventListener("pointerdown", focus, {
      signal: domController.signal,
      capture: true,
    });
    root.addEventListener("focusin", focus, { signal: domController.signal });
    root.addEventListener(
      "compositionstart",
      () => {
        if (effectiveReadOnly()) return;
        composing = true;
        changed();
      },
      { signal: domController.signal, capture: true },
    );
    root.addEventListener(
      "compositionend",
      () => {
        composing = false;
        for (const resolve of compositionWaiters) resolve();
        compositionWaiters.clear();
        emit();
      },
      { signal: domController.signal, capture: true },
    );
    root.addEventListener(
      "beforeinput",
      (event) => {
        if (effectiveReadOnly()) event.preventDefault();
      },
      { signal: domController.signal, capture: true },
    );
    root.addEventListener(
      "input",
      () => {
        if (!effectiveReadOnly()) changed();
      },
      { signal: domController.signal, capture: true },
    );

    async function settleComposition(): Promise<void> {
      if (!composing) return;
      const active = document.activeElement;
      if (active instanceof HTMLElement && root.contains(active)) active.blur();
      if (!composing) return;
      await new Promise<void>((resolve, reject) => {
        const done = (error?: Error) => {
          clearTimeout(timer);
          if (error) reject(error);
          else resolve();
        };
        const timer = setTimeout(() => {
          compositionWaiters.delete(done);
          reject(new WorkbookInputPendingError());
        }, 10_000);
        compositionWaiters.add(done);
      });
    }

    function read(): NativeWorkbookDocument {
      checkLive();
      const model = structuredClone(workbook.save());
      // Optional engine fields such as a newly created sheet's backgroundImage are
      // represented as undefined. Absence is their JSON form; other values stay intact.
      omitUndefinedEngineProperties(model);
      // OSS serializes empty permission/name/theme services even when unused. Only known empty
      // defaults are omitted; nonempty or unknown resources survive and fail profile validation.
      if (model.resources)
        model.resources = model.resources.filter(
          (resource) =>
            !emptyRuntimeMetadata.has(resource.name) ||
            !isEmptyRuntimeResource(resource.data),
        );
      return structuredClone({ ...source, title: model.name, model });
    }

    async function settleCellEdit(): Promise<void> {
      await settleComposition();
      const editing = workbook.isCellEditing();
      const previousRejection = rejectedCellCommand;
      await workbook.endEditingAsync(true);
      if (composing || workbook.isCellEditing()) throw pendingCellError ?? new WorkbookInputPendingError();
      // The engine also checks its normalized mutation. Report a rejection during this flush
      // without making a discarded mutation block all later snapshots.
      if (editing && rejectedCellCommand && rejectedCellCommand !== previousRejection) throw rejectedCellCommand.error;
    }

    async function settleSnapshot(): Promise<OfficeEditorSnapshot<"workbook">> {
      checkLive();
      await settleCellEdit();
      await api.getFormula().onCalculationResultApplied(15_000);
      checkLive();
      if (composing || workbook.isCellEditing())
        throw new WorkbookInputPendingError();
      const snapshot = { generation, document: read() };
      assertWorkbookDocument(snapshot.document);
      assertParsedWorkbookFormulas(snapshot.document);
      return snapshot;
    }

    function setMode(
      readOnly: boolean,
      nextPresentation: OfficeEditorPresentation,
    ): void {
      checkLive();
      if (composing || workbook.isCellEditing())
        throw new WorkbookInputPendingError(
          "请先提交当前单元格，再切换编辑模式。",
        );
      explicitlyReadOnly = readOnly;
      presentation = nextPresentation;
      workbook.setEditable(!effectiveReadOnly());
      emit();
    }

    function validateName(name: string, exceptId?: string): void {
      if (
        !name ||
        name.length > 31 ||
        /[\\/?*[\]:]/.test(name) ||
        workbook
          .getSheets()
          .some(
            (entry) =>
              entry.getSheetId() !== exceptId &&
              entry.getSheetName().toLocaleLowerCase() ===
                name.toLocaleLowerCase(),
          )
      ) {
        throw new RangeError(
          "工作表名称必须唯一，长度为 1-31 个字符，且不含 \\ / ? * [ ] :。",
        );
      }
    }

    function validateDimension(
      index: number,
      count: number,
      maximum: number,
    ): void {
      if (
        !Number.isInteger(index) ||
        index < 0 ||
        !Number.isInteger(count) ||
        count < 1 ||
        index + count > maximum
      )
        throw new RangeError("行列位置或数量超出工作表范围。");
    }

    function validateSize(size: number): void {
      if (!Number.isFinite(size) || size < 1 || size > 4096)
        throw new RangeError("行高或列宽必须为 1-4096 像素。");
    }

    const handle: NativeWorkbookEditor = {
      kind: "workbook",
      mount(container) {
        checkLive();
        if (!(container instanceof HTMLElement))
          throw new TypeError("Workbook container must be an HTMLElement.");
        container.append(root);
        mounted = true;
        root.dataset.mounted = "true";
        renders.getRenderUnitById(unitId)?.activate();
        requestAnimationFrame(() => {
          if (!disposed && mounted) {
            renders.getRenderUnitById(unitId)?.engine.resize();
            workbook.getActiveSheet().refreshCanvas();
          }
        });
      },
      unmount() {
        checkLive();
        session.blur();
        const bounds = root.getBoundingClientRect();
        if (bounds.width > 0) parking.style.width = `${bounds.width}px`;
        if (bounds.height > 0) parking.style.height = `${bounds.height}px`;
        parking.append(root);
        root.dataset.mounted = "false";
        mounted = false;
        renders.getRenderUnitById(unitId)?.deactivate();
      },
      read,
      rename,
      flush() {
        const operation = flushTail.then(settleSnapshot);
        flushTail = operation.catch((error) => {
          fail(error);
        });
        return operation;
      },
      getState: state,
      subscribe(listener) {
        checkLive();
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      setReadOnly(readOnly) {
        setMode(readOnly, presentation);
      },
      setPresentation(value) {
        setMode(explicitlyReadOnly, value);
      },
      async undo() {
        checkWritable();
        await settleCellEdit();
        focus();
        workbook.undo();
        await api.getFormula().onCalculationResultApplied(15_000);
        emit();
      },
      async redo() {
        checkWritable();
        await settleCellEdit();
        focus();
        workbook.redo();
        await api.getFormula().onCalculationResultApplied(15_000);
        emit();
      },
      acknowledgeSaved(value) {
        checkLive();
        if (!Number.isSafeInteger(value) || value < 0 || value > generation)
          throw new RangeError("Invalid saved workbook generation.");
        savedGeneration = Math.max(savedGeneration, value);
        emit();
      },
      dispose() {
        if (disposed) return;
        disposed = true;
        mounted = false;
        composing = false;
        for (const waiter of compositionWaiters)
          waiter(new Error("Workbook editor has been disposed."));
        compositionWaiters.clear();
        domController.abort();
        for (const disposable of disposables) disposable.dispose();
        sessions.delete(session);
        univer.dispose();
        root.remove();
        parking.remove();
        releaseStyles?.();
        emit();
        listeners.clear();
      },
      setValues(sheetId, range, values) {
        const target = editableSheet(sheetId).getRange(range);
        if (
          !values.length ||
          !values[0]?.length ||
          values.some((row) => row.length !== values[0]!.length)
        )
          throw new RangeError("单元格数据必须为非空矩阵。");
        const bounds = target.getRange();
        if (
          values.length !== bounds.endRow - bounds.startRow + 1 ||
          values[0]!.length !== bounds.endColumn - bounds.startColumn + 1
        )
          throw new RangeError("单元格矩阵必须与目标范围等大。");
        const issues = inspectInput(values);
        if (issues.length) throw new WorkbookValidationError(issues);
        clearError();
        target.setValues(values as ICellData[][]);
      },
      select(sheetId, range) {
        checkLive();
        focus();
        const target = sheet(sheetId);
        target.activate();
        const selection = target.getRange(range);
        selection.activate();
        target.scrollToCell(selection.getRow(), selection.getColumn());
      },
      startEditing() {
        checkWritable();
        focus();
        return workbook.startEditing();
      },
      addSheet(name) {
        checkWritable();
        if (workbook.getNumSheets() >= OFFICE_BUDGETS.maxSheets)
          throw new RangeError("工作簿最多包含 32 张工作表。");
        validateName(name);
        return workbook.create(name, 1000, 26).getSheetId();
      },
      renameSheet(sheetId, name) {
        validateName(name, sheetId);
        editableSheet(sheetId).setName(name);
      },
      removeSheet(sheetId) {
        editableSheet(sheetId);
        if (workbook.getNumSheets() <= 1)
          throw new Error("必须保留至少一张工作表。");
        workbook.deleteSheet(sheetId);
      },
      duplicateSheet(sheetId) {
        const target = editableSheet(sheetId);
        if (workbook.getNumSheets() >= OFFICE_BUDGETS.maxSheets)
          throw new RangeError("工作簿最多包含 32 张工作表。");
        return workbook.duplicateSheet(target).getSheetId();
      },
      moveSheet(sheetId, index) {
        workbook.moveSheet(editableSheet(sheetId), index);
      },
      insertRows(sheetId, index, count = 1) {
        const target = editableSheet(sheetId);
        validateDimension(index, 1, target.getMaxRows());
        if (
          !Number.isInteger(count) ||
          count < 1 ||
          target.getMaxRows() + count > OFFICE_BUDGETS.maxRowsPerSheet
        )
          throw new RangeError("工作表最多包含 100000 行。");
        target.insertRows(index, count);
      },
      deleteRows(sheetId, index, count = 1) {
        const target = editableSheet(sheetId);
        validateDimension(index, count, target.getMaxRows());
        if (target.getMaxRows() <= count)
          throw new RangeError("必须保留至少一行。");
        target.deleteRows(index, count);
      },
      insertColumns(sheetId, index, count = 1) {
        const target = editableSheet(sheetId);
        validateDimension(index, 1, target.getMaxColumns());
        if (
          !Number.isInteger(count) ||
          count < 1 ||
          target.getMaxColumns() + count > OFFICE_BUDGETS.maxColumnsPerSheet
        )
          throw new RangeError("工作表最多包含 1000 列。");
        target.insertColumns(index, count);
      },
      deleteColumns(sheetId, index, count = 1) {
        const target = editableSheet(sheetId);
        validateDimension(index, count, target.getMaxColumns());
        if (target.getMaxColumns() <= count)
          throw new RangeError("必须保留至少一列。");
        target.deleteColumns(index, count);
      },
      setRowHeight(sheetId, index, height) {
        validateSize(height);
        const target = editableSheet(sheetId);
        validateDimension(index, 1, target.getMaxRows());
        target.setRowHeight(index, height);
      },
      setColumnWidth(sheetId, index, width) {
        validateSize(width);
        const target = editableSheet(sheetId);
        validateDimension(index, 1, target.getMaxColumns());
        target.setColumnWidth(index, width);
      },
      format(sheetId, range, format) {
        const target = editableSheet(sheetId).getRange(range);
        if (
          format.fontSize !== undefined &&
          (!Number.isFinite(format.fontSize) ||
            format.fontSize < 6 ||
            format.fontSize > 96)
        )
          throw new RangeError("字号必须为 6-96。");
        for (const color of [format.color, format.background])
          if (color !== undefined && !/^#[0-9a-f]{6}$/i.test(color))
            throw new RangeError("颜色必须使用 #RRGGBB。");
        const group = history.beginUndoRedoGroup(unitId, crypto.randomUUID());
        try {
          if (format.bold !== undefined)
            target.setFontWeight(format.bold ? "bold" : "normal");
          if (format.italic !== undefined)
            target.setFontStyle(format.italic ? "italic" : "normal");
          if (format.underline !== undefined)
            target.setFontLine(format.underline ? "underline" : "none");
          if (format.fontFamily !== undefined)
            target.setFontFamily(format.fontFamily);
          if (format.fontSize !== undefined)
            target.setFontSize(format.fontSize);
          if (format.color !== undefined) target.setFontColor(format.color);
          if (format.background !== undefined)
            target.setBackground(format.background);
          if (format.numberFormat !== undefined)
            target.setNumberFormat(format.numberFormat);
          if (format.horizontalAlign !== undefined)
            target.setHorizontalAlignment(
              format.horizontalAlign === "right"
                ? "normal"
                : format.horizontalAlign,
            );
          if (format.verticalAlign !== undefined)
            target.setVerticalAlignment(format.verticalAlign);
          if (format.wrap !== undefined) target.setWrap(format.wrap);
        } finally {
          group.dispose();
        }
      },
      merge(sheetId, range) {
        editableSheet(sheetId).getRange(range).merge();
      },
      unmerge(sheetId, range) {
        editableSheet(sheetId).getRange(range).breakApart();
      },
      freeze(sheetId, rows, columns) {
        const target = editableSheet(sheetId);
        if (
          !Number.isInteger(rows) ||
          !Number.isInteger(columns) ||
          rows < 0 ||
          columns < 0 ||
          rows >= target.getMaxRows() ||
          columns >= target.getMaxColumns()
        )
          throw new RangeError("冻结范围必须在工作表以内。");
        const group = history.beginUndoRedoGroup(unitId, crypto.randomUUID());
        try {
          target.setFrozenRows(rows);
          target.setFrozenColumns(columns);
        } finally {
          group.dispose();
        }
      },
      sort(sheetId, range, column, ascending = true) {
        editableSheet(sheetId).getRange(range).sort({ column, ascending });
      },
      filter(sheetId, range, column, values) {
        const target = editableSheet(sheetId);
        target.getFilter()?.remove();
        const result = target.getRange(range).createFilter();
        if (!result) throw new Error("无法在所选范围创建筛选。");
        if (column !== undefined && values)
          result.setColumnFilterCriteria(column, {
            colId: column,
            filters: { filters: values },
          });
      },
      clearFilter(sheetId) {
        editableSheet(sheetId).getFilter()?.remove();
      },
      async copy() {
        checkLive();
        focus();
        await api.copy();
      },
      async paste() {
        checkWritable();
        focus();
        await api.paste();
      },
      getLastError: () => lastError,
    };
    workbook.setEditable(!effectiveReadOnly());
    ready = true;
    renders.getRenderUnitById(unitId)?.deactivate();
    emit();
    return handle;
  } catch (error) {
    domController.abort();
    for (const disposable of disposables) disposable.dispose();
    if (registeredSession) sessions.delete(registeredSession);
    disposeRuntime?.();
    parking.remove();
    releaseStyles?.();
    throw error;
  }
}
