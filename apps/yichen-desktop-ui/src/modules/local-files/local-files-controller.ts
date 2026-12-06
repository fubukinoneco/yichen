import type { LocalFileEntryView, LocalFileQualificationOutcome, LocalFileListPage, LocalFileRootView, LocalFileShortcutSaveRequest, LocalFileShortcutView, LocalFileViewDirectory, LocalFileViewLease, ServerFileAction } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFilesBrowsePort, LocalFilesRoot } from "../../platform/local-files-runtime.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { LocalFilesCutReference, type LocalFilesCutSelection } from "./local-files-cut-reference.js";
import { fileMutationSupported } from "./local-files-presentation.js";

type NavigationRoot = Pick<LocalFilesRoot, "key" | "displayName" | "kind" | "availability">;

export type LocalFilesBrowseState = Readonly<{
  roots: ReadonlyArray<LocalFilesRoot>;
  rootsAfter: string | null;
  navigationRoots: ReadonlyArray<NavigationRoot>;
  driveKey: string | null;
  locationKind: "roots" | "directory";
  directory: LocalFileEntryView | null;
  page: LocalFileListPage | null;
  trail: ReadonlyArray<LocalFileEntryView>;
  phase: "idle" | "roots" | "directory" | "page";
  pageSize: number;
  presentation: "list" | "grid";
  enumerating: boolean;
  enumerationIssue: unknown;
  selectedRef: string | null;
  scrollTop: number;
  supportedActions: ReadonlyArray<ServerFileAction> | null;
  resolvedRoot: LocalFileRootView | null;
  notice: string | null;
  error: unknown;
  generation: number;
}>;

export type LocalFilesFileSelection = Readonly<{
  view: LocalFileViewLease;
  entry: LocalFileEntryView;
}>;

const initial: LocalFilesBrowseState = {
  roots: [], rootsAfter: null, navigationRoots: [], driveKey: null, locationKind: "roots", directory: null, page: null, trail: [],
  phase: "idle", pageSize: 64, presentation: "list", enumerating: false, enumerationIssue: null,
  selectedRef: null, scrollTop: 0, supportedActions: null, resolvedRoot: null, notice: null, error: null, generation: 0,
};

const DISPLAY_LIMIT = 65_536;
const QUALIFICATION_TTL = 240_000;
const INITIAL_DIRECTORY_PAGE_LIMIT = 64;

type InitialNativeDirectory = Readonly<{ drive: string; components: readonly string[] }>;

function parseInitialNativeDirectory(displayPath: string): InitialNativeDirectory | null {
  const extended = displayPath.startsWith("\\\\?\\");
  if (extended && displayPath.includes("/")) return null;
  const path = extended ? displayPath.slice(4) : displayPath;
  if (!/^[A-Za-z]:[\\/]/.test(path)) return null;
  const tail = path.slice(3);
  const components = tail === "" ? [] : tail.replace(/[\\/]$/, "").split(/[\\/]/);
  if (components.length > INITIAL_DIRECTORY_PAGE_LIMIT || components.some(name =>
    // biome-ignore lint/suspicious/noControlCharactersInRegex: Only unambiguous Windows display components may be matched.
    !name || name.length > 255 || /[<>:"|?*\u0000-\u001f\uD800-\uDFFF\uFFFD]|[ .]$/u.test(name))) return null;
  return { drive: `${path.charAt(0).toUpperCase()}:\\`, components };
}

function listableDirectory(entry: LocalFileEntryView): boolean {
  return entry.kind === "directory" && entry.allowed_actions.includes("list");
}

function errorCode(error: unknown): string {
  return error instanceof DesktopRuntimeError ? error.code : error instanceof Error ? error.message : String(error);
}

function navigationRoot({ key, displayName, kind, availability }: LocalFilesRoot): NavigationRoot {
  return { key, displayName, availability, ...(kind === undefined ? {} : { kind }) };
}

export function localFilesRootAvailable(root: Pick<LocalFilesRoot, "availability">): boolean {
  return root.availability === "available" || root.availability === "unchecked";
}

function displayOnly(entry: LocalFileEntryView): LocalFileEntryView {
  return { ...entry, allowed_actions: entry.allowed_actions.filter(action => action === "list"), mutation_actions: [] };
}

type BrowseBindingReason = "length" | "status" | "selector" | "kind" | "observed_revision" |
  "file_revision" | "parent_denied" | "parent_changed" | "missing_qualify" | "missing_observation";

export class LocalFilesBrowseBindingError extends Error {
  constructor(readonly reason: BrowseBindingReason) { super("local_files.browse_binding_invalid"); }
}

function qualificationBindingIssue(result: LocalFileQualificationOutcome, display: LocalFileEntryView,
  observedRevision: string, parent = false): BrowseBindingReason | null {
  if (result.status === "denied") return result.display_selector !== display.display_selector ? "selector" : parent ? "parent_denied" : null;
  if (result.status === "changed") return result.display_selector !== display.display_selector ? "selector" : parent ? "parent_changed" : null;
  if (result.status !== "qualified") return "status";
  if (result.entry.display_selector !== display.display_selector) return "selector";
  if (result.entry.kind !== display.kind) return "kind";
  if (result.observed_revision !== observedRevision) return "observed_revision";
  return display.kind !== "directory" && result.entry.revision !== display.revision ? "file_revision" : null;
}

// The window, not its mounted presentation, owns the controller and native view.
// Reset/close only release display leases; they never cancel accepted effects.
export class LocalFilesController {
  private state: LocalFilesBrowseState = initial;
  private view: LocalFileViewLease | null = null;
  private disposed = false;
  private listeners = new Set<() => void>();
  private displayEntries = new Map<string, LocalFileEntryView>();
  private selectorRefs = new Map<string, string>();
  private legacyEntries: LocalFileEntryView[] = [];
  private lightweight = false;
  private qualifiedEntries = new Map<string, Readonly<{ entry: LocalFileEntryView; at: number }>>();
  private deniedEntries = new Map<string, number>();
  private changedEntries = new Map<string, number>();
  private qualifiedDirectory: Readonly<{ entry: LocalFileEntryView; at: number }> | null = null;
  private visibleRefs = new Set<string>();
  private qualifications: Promise<void> = Promise.resolve();
  private qualificationEpoch = 0;
  private qualificationsBlocked = false;
  private enumerationTimer: ReturnType<typeof setTimeout> | null = null;
  private enumerationFlight: number | null = null;
  private pagesRead = 0;
  private cursors = new Set<string>();
  private shortcutRequests = new Map<string, {
    view: LocalFileViewLease; request: LocalFileShortcutSaveRequest; result: LocalFileShortcutView | null;
  }>();
  private shortcutFlights = new Map<string, Readonly<{ name: string; work: Promise<LocalFileShortcutView | null> }>>();

  constructor(private readonly runtime: LocalFilesBrowsePort, private readonly cutReference?: LocalFilesCutReference,
    private readonly windowKey?: string) {}
  readonly snapshot = (): LocalFilesBrowseState => this.state;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  select(entryRef: string | null): void {
    if (this.state.phase !== "idle" || this.state.error !== null ||
      (entryRef !== null && !this.displayEntries.has(entryRef))) return;
    this.update({ selectedRef: entryRef });
    if (entryRef !== null) void this.qualifyVisible([...this.visibleRefs]);
  }

  setScrollTop(scrollTop: number): void {
    if (Number.isFinite(scrollTop) && scrollTop >= 0 && scrollTop !== this.state.scrollTop) this.update({ scrollTop });
  }

  setPresentation(presentation: "list" | "grid"): void {
    if (presentation !== this.state.presentation) this.update({ presentation, scrollTop: 0 });
  }

  displayRef(entry: LocalFileEntryView): string | null {
    if (this.displayEntries.has(entry.entry_ref)) return entry.entry_ref;
    if (entry.display_selector !== undefined) {
      return this.selectorRefs.get(entry.display_selector) ?? null;
    }
    return null;
  }

  entryFor(entryRef: string): LocalFileEntryView | null {
    const display = this.displayEntries.get(entryRef);
    if (display === undefined) return null;
    if (this.deniedEntries.has(entryRef)) return { ...display, allowed_actions: [], mutation_actions: [] };
    if (this.changedEntries.has(entryRef)) return displayOnly(display);
    if (display.display_selector === undefined) return this.qualificationsBlocked ? displayOnly(display) : display;
    const qualified = this.qualifiedEntries.get(entryRef);
    return qualified !== undefined && Date.now() - qualified.at < QUALIFICATION_TTL ? qualified.entry
      : this.qualificationsBlocked ? displayOnly(display) : display;
  }

  isDenied(entryRef: string): boolean { return this.deniedEntries.has(entryRef); }

  // Only the small qualified set is projected into an effect snapshot. The
  // directory's display metadata and the rest of its rows are not authority.
  operationSnapshot(): LocalFilesBrowseState {
    const state = this.state;
    if (state.page === null) return state;
    const directory = this.qualifiedDirectory !== null && Date.now() - this.qualifiedDirectory.at < QUALIFICATION_TTL
      ? this.qualifiedDirectory.entry : this.qualificationsBlocked && state.directory !== null ? displayOnly(state.directory) : state.directory;
    const entries = this.lightweight
      ? (this.qualificationsBlocked ? this.legacyEntries.map(displayOnly) : this.legacyEntries)
        .concat([...this.qualifiedEntries.values()].filter(value => Date.now() - value.at < QUALIFICATION_TTL).map(value => value.entry))
      : this.qualificationsBlocked ? state.page.entries.map(displayOnly) : state.page.entries;
    return { ...state, directory, selectedRef: state.selectedRef === null ? null : this.entryFor(state.selectedRef)?.entry_ref ?? null,
      page: { ...state.page, directory_ref: directory?.entry_ref ?? state.page.directory_ref, entries } };
  }

  async qualifyForOperation(entryRef: string | null = null): Promise<LocalFilesBrowseState | null> {
    const generation = this.state.generation;
    const epoch = this.qualificationEpoch;
    const directory = this.state.directory;
    const entry = entryRef === null ? null : this.displayEntries.get(entryRef);
    if (!this.hasCurrentDirectoryView() || directory === null || entryRef !== null && entry === undefined) return null;
    try {
      await this.qualify([directory, ...(entry == null ? [] : [entry])], generation, true, epoch);
      if (epoch !== this.qualificationEpoch) return null;
      if (this.current(generation) && entryRef !== null && this.deniedEntries.has(entryRef)) {
        this.update({ notice: "此项目没有访问权限。" });
        return null;
      }
      if (this.current(generation) && entryRef !== null && this.changedEntries.has(entryRef)) {
        this.update({ notice: "此项目当前无法核对，请刷新后再操作。" });
        return null;
      }
      return this.current(generation) && this.state.error === null ? this.operationSnapshot() : null;
    } catch (error) {
      if (this.current(generation) && epoch === this.qualificationEpoch) this.fail(error);
      return null;
    }
  }

  async qualifyVisible(entryRefs: ReadonlyArray<string>): Promise<void> {
    if (!this.hasCurrentDirectoryView() || this.qualificationsBlocked) return;
    const generation = this.state.generation;
    const epoch = this.qualificationEpoch;
    this.visibleRefs = new Set(entryRefs.slice(0, 192).filter(ref => this.displayEntries.has(ref)));
    const refs = new Set(this.visibleRefs);
    if (this.state.selectedRef !== null) refs.add(this.state.selectedRef);
    for (const ref of this.qualifiedEntries.keys()) if (!refs.has(ref)) this.qualifiedEntries.delete(ref);
    try {
      await this.qualify([...refs].map(ref => this.displayEntries.get(ref)!), generation, false, epoch);
    } catch (error) {
      if (!this.current(generation) || epoch !== this.qualificationEpoch) return;
      if (errorCode(error) === "local_files.conflict") this.invalidateQualifications();
      else this.fail(error);
    }
  }

  private invalidateQualifications(): void {
    this.qualificationEpoch += 1;
    this.qualificationsBlocked = true;
    this.qualifiedEntries.clear();
    this.qualifiedDirectory = null;
    this.deniedEntries.clear();
    this.changedEntries.clear();
    if (this.enumerationTimer !== null) clearTimeout(this.enumerationTimer);
    this.enumerationTimer = null;
    this.update({ enumerating: false, notice: "目录内容已变化，操作资格已失效。" });
  }

  private qualify(entries: ReadonlyArray<LocalFileEntryView>, generation: number, force: boolean,
    epoch: number): Promise<void> {
    const work = this.qualifications.then(async () => {
      if (!this.current(generation) || epoch !== this.qualificationEpoch || this.state.error !== null || this.view === null) return;
      const view = this.view;
      const pending = entries.filter(entry => {
        const cached = entry === this.state.directory ? this.qualifiedDirectory : this.qualifiedEntries.get(entry.entry_ref);
        const denied = this.deniedEntries.get(entry.entry_ref);
        const changed = this.changedEntries.get(entry.entry_ref);
        return entry.display_selector !== undefined && (force ||
          (denied === undefined || Date.now() - denied >= QUALIFICATION_TTL) &&
          (changed === undefined || Date.now() - changed >= QUALIFICATION_TTL) && (cached == null || Date.now() - cached.at >= QUALIFICATION_TTL));
      });
      if (pending.length === 0) return;
      if (this.runtime.qualify === undefined) throw new LocalFilesBrowseBindingError("missing_qualify");
      for (let offset = 0; offset < pending.length; offset += 64) {
        if (!this.current(generation) || epoch !== this.qualificationEpoch || this.state.error !== null) return;
        const batch = pending.slice(offset, offset + 64);
        const qualified = await this.runtime.qualify(view, batch.map(entry => entry.display_selector!));
        if (!this.current(generation) || epoch !== this.qualificationEpoch || this.state.error !== null) return;
        if (qualified.length !== batch.length) throw new LocalFilesBrowseBindingError("length");
        const issue = qualified.map((result, index) => {
          const display = batch[index]!;
          return qualificationBindingIssue(result, display, display.revision, display === this.state.directory);
        }).find(reason => reason !== null);
        if (issue !== undefined) throw new LocalFilesBrowseBindingError(issue);
        const at = Date.now();
        qualified.forEach((result, index) => {
          const display = batch[index]!;
          if (result.status === "denied") {
            this.qualifiedEntries.delete(display.entry_ref);
            this.changedEntries.delete(display.entry_ref);
            this.deniedEntries.set(display.entry_ref, at);
            return;
          }
          if (result.status === "changed") {
            this.qualifiedEntries.delete(display.entry_ref);
            this.deniedEntries.delete(display.entry_ref);
            this.changedEntries.set(display.entry_ref, at);
            return;
          }
          const entry = result.entry;
          this.deniedEntries.delete(display.entry_ref);
          this.changedEntries.delete(display.entry_ref);
          if (display === this.state.directory) this.qualifiedDirectory = { entry, at };
          else if (force || this.visibleRefs.has(display.entry_ref) || this.state.selectedRef === display.entry_ref) {
            this.qualifiedEntries.set(display.entry_ref, { entry, at });
          }
        });
        this.update({});
      }
    });
    this.qualifications = work.catch(() => {});
    return work;
  }

  pendingShortcut(): Readonly<{ operationId: string; displayName: string }> | null {
    const pending = [...this.shortcutRequests].find(([, value]) => value.result === null);
    return pending === undefined ? null : { operationId: pending[0], displayName: pending[1].request.display_name };
  }

  saveShortcut(operationId: string, displayName: string): Promise<LocalFileShortcutView | null> {
    const inFlight = this.shortcutFlights.get(operationId);
    if (inFlight !== undefined) return inFlight.name === displayName ? inFlight.work : Promise.reject(new Error("local_files.conflict"));
    const work = this.saveShortcutRequest(operationId, displayName);
    this.shortcutFlights.set(operationId, { name: displayName, work });
    void work.finally(() => { this.shortcutFlights.delete(operationId); }).catch(() => {});
    return work;
  }

  private async saveShortcutRequest(operationId: string, displayName: string): Promise<LocalFileShortcutView | null> {
    if (this.disposed || this.runtime.saveShortcut === undefined) return null;
    const retained = this.shortcutRequests.get(operationId);
    if (retained !== undefined) {
      if (retained.request.display_name !== displayName) throw new Error("local_files.conflict");
      if (retained.result !== null) return retained.result;
      if (this.runtime.lookupShortcut === undefined) throw new Error("local_files.shortcut_lookup_unavailable");
      retained.result = await this.runtime.lookupShortcut(retained.view, retained.request);
      this.update({});
      if (retained.result === null) throw new Error("local_files.effect_uncertain");
      return retained.result;
    }
    const current = await this.qualifyForOperation();
    if (current === null) return null;
    const { directory, phase, error } = current;
    if (this.disposed || this.view === null || directory === null || phase !== "idle" || error !== null ||
      this.runtime.saveShortcut === undefined || !directory.allowed_actions.includes("list")) return null;
    if (this.shortcutRequests.size >= 32) {
      const confirmed = [...this.shortcutRequests].find(([, value]) => value.result !== null);
      if (confirmed === undefined) throw new Error("local_files.recovery_reference_full");
      this.shortcutRequests.delete(confirmed[0]);
    }
    const submission = { view: { ...this.view }, request: { operation_id: operationId, directory_ref: directory.entry_ref,
      expected_revision: directory.revision, display_name: displayName }, result: null as LocalFileShortcutView | null };
    this.shortcutRequests.set(operationId, submission);
    try { submission.result = await this.runtime.saveShortcut(submission.view, submission.request); }
    catch (error) {
      if (["denied", "conflict", "invalid_request", "stale_reference", "not_found", "limit_exceeded"]
        .some(code => errorCode(error) === `local_files.${code}`)) this.shortcutRequests.delete(operationId);
      throw error;
    }
    finally { this.update({}); }
    return submission.result;
  }

  async openShortcut(shortcutId: string): Promise<void> {
    if (this.runtime.openShortcut === undefined) return;
    await this.run("directory", async (view, generation) => {
      const result = await this.runtime.openShortcut!(view, shortcutId);
      if (this.adopt(result, generation)) {
        this.update({ driveKey: null });
        await this.firstPage(result.view, result.directory, [result.directory], generation);
      }
    });
  }

  captureFile(entryRef: string): LocalFilesFileSelection | null {
    return this.captureReadableFile(entryRef, "download");
  }

  private captureReadableFile(entryRef: string, action: "download" | "read_preview"): LocalFilesFileSelection | null {
    if (this.runtime.source !== "native_owner" || this.disposed || this.view === null ||
      this.state.phase !== "idle" || this.state.error !== null || this.state.directory === null) return null;
    if (this.displayEntries.get(entryRef)?.display_selector !== undefined &&
      (!this.qualifiedEntries.has(entryRef) || Date.now() - this.qualifiedEntries.get(entryRef)!.at >= QUALIFICATION_TTL)) return null;
    const entry = this.entryFor(entryRef);
    return entry === null || entry.kind !== "file" || !entry.allowed_actions.includes(action) ? null
      : { view: { ...this.view }, entry: { ...entry, allowed_actions: [...entry.allowed_actions] } };
  }

  async captureCurrentFile(entryRef: string): Promise<LocalFilesFileSelection | null> {
    return await this.qualifyForOperation(entryRef) === null ? null : this.captureFile(entryRef);
  }

  async captureCurrentPreview(entryRef: string): Promise<LocalFilesFileSelection | null> {
    return await this.qualifyForOperation(entryRef) === null ? null : this.captureReadableFile(entryRef, "read_preview");
  }

  hasCurrentDirectoryView(): boolean {
    return !this.disposed && this.view !== null && this.state.phase === "idle" && this.state.error === null &&
      this.state.directory !== null && this.state.page?.directory_ref === this.state.directory.entry_ref;
  }

  canCut(entryRef: string): boolean {
    const { directory, page, resolvedRoot, phase, error } = this.operationSnapshot();
    return this.runtime.fork !== undefined && this.cutReference !== undefined &&
      !this.disposed && this.view !== null && phase === "idle" && error === null && directory !== null && resolvedRoot !== null &&
      page?.directory_ref === directory.entry_ref && directory.allowed_actions.includes("move_rename") &&
      fileMutationSupported(this.entryFor(entryRef), "move_rename");
  }

  async cut(entryRef: string): Promise<boolean> {
    if ((this.state.directory?.display_selector !== undefined || this.displayEntries.get(entryRef)?.display_selector !== undefined) &&
      await this.qualifyForOperation(entryRef) === null) return false;
    if (!this.canCut(entryRef) || this.view === null || this.cutReference === undefined || this.runtime.fork === undefined) return false;
    const view = this.view;
    const { directory, resolvedRoot, trail } = this.operationSnapshot();
    const entry = this.entryFor(entryRef)!;
    const displayObservations = [this.state.directory, this.displayEntries.get(entryRef)].flatMap(display =>
      display?.display_selector === undefined ? [] : [{ selector: display.display_selector, revision: display.revision }]);
    const selection: LocalFilesCutSelection = { owner: this, view: { ...view }, entry: { ...entry, allowed_actions: [...entry.allowed_actions] },
      directory: { ...directory!, allowed_actions: [...directory!.allowed_actions] },
      displayObservations,
      root: { ...resolvedRoot!, supported_actions: [...resolvedRoot!.supported_actions] }, release: () => this.runtime.close(view) };
    let retained = false;
    await this.run("directory", async (current, generation) => {
      const result = await this.runtime.fork!(current);
      if (!this.adopt(result, generation)) return;
      // Keep the original page capabilities alive; all further browsing uses
      // the independently forked view and its newly issued directory refs.
      this.cutReference!.replace(selection);
      retained = true;
      await this.firstPage(result.view, result.directory, [...trail.slice(0, -1), result.directory], generation);
    });
    return retained;
  }

  async qualifyCutSource(source: LocalFilesCutSelection): Promise<LocalFilesCutSelection> {
    if (this.disposed) throw new Error("local_files.stale_reference");
    const entries = [source.directory, source.entry].filter(entry => entry.display_selector !== undefined);
    if (entries.length === 0) return source;
    if (this.runtime.qualify === undefined) throw new LocalFilesBrowseBindingError("missing_qualify");
    // The retained entries already carry operational versions. Keep the original
    // signed display versions separately across the fork and every requalification.
    const observations = entries.map(entry => source.displayObservations?.filter(row => row.selector === entry.display_selector));
    if (observations.some(rows => rows?.length !== 1)) throw new LocalFilesBrowseBindingError("missing_observation");
    const qualified = await this.runtime.qualify(source.view, entries.map(entry => entry.display_selector!));
    if (qualified.length !== entries.length) throw new LocalFilesBrowseBindingError("length");
    const issue = qualified.map((result, index) => qualificationBindingIssue(result, entries[index]!,
      observations[index]![0]!.revision)).find(reason => reason !== null);
    if (issue !== undefined) throw new LocalFilesBrowseBindingError(issue);
    if (qualified.some(result => result.status === "denied")) throw new Error("local_files.denied");
    if (qualified.some(result => result.status === "changed")) throw new Error("local_files.conflict");
    const refreshed = qualified.flatMap(result => result.status === "qualified" ? [result.entry] : []);
    return { ...source, directory: refreshed.find(entry => entry.display_selector === source.directory.display_selector) ?? source.directory,
      entry: refreshed.find(entry => entry.display_selector === source.entry.display_selector) ?? source.entry };
  }

  start(initialDisplayPath?: string): Promise<void> {
    this.disposed = false;
    return this.loadHome(this.runtime.source === "native_owner" && initialDisplayPath !== undefined
      ? parseInitialNativeDirectory(initialDisplayPath) : null);
  }

  private update(patch: Partial<LocalFilesBrowseState>): void {
    if (this.disposed) return;
    this.state = { ...this.state, ...patch };
    this.listeners.forEach(listener => listener());
  }
  private current(generation: number): boolean {
    return !this.disposed && generation === this.state.generation;
  }
  private release(view: LocalFileViewLease | null): void {
    if (view !== null) void this.runtime.close(view).catch(() => {});
  }
  private adoptView(view: LocalFileViewLease, generation: number): boolean {
    if (!this.current(generation)) {
      if (this.view?.view_ref !== view.view_ref || this.view.page_generation !== view.page_generation) this.release(view);
      return false;
    }
    this.view = view;
    return true;
  }
  private adopt(result: LocalFileViewDirectory, generation: number): boolean {
    if (!this.adoptView(result.view, generation)) return false;
    this.update({ resolvedRoot: result.resolved_root ?? null, supportedActions: result.resolved_root?.supported_actions ?? null });
    return true;
  }

  private clearDisplay(): void {
    if (this.enumerationTimer !== null) clearTimeout(this.enumerationTimer);
    this.enumerationTimer = null;
    this.displayEntries.clear();
    this.selectorRefs.clear();
    this.legacyEntries = [];
    this.lightweight = false;
    this.qualifiedEntries.clear();
    this.deniedEntries.clear();
    this.changedEntries.clear();
    this.qualifiedDirectory = null;
    this.qualificationEpoch += 1;
    this.qualificationsBlocked = false;
    this.qualifications = Promise.resolve();
    this.visibleRefs.clear();
    this.pagesRead = 0;
    this.cursors.clear();
  }

  private index(entries: ReadonlyArray<LocalFileEntryView>): void {
    for (const entry of entries) {
      if (this.displayEntries.has(entry.entry_ref)) throw new Error("local_files.conflict");
      if (entry.display_selector !== undefined && this.selectorRefs.has(entry.display_selector)) throw new Error("local_files.browse_binding_invalid");
      this.displayEntries.set(entry.entry_ref, entry);
      if (entry.display_selector === undefined) this.legacyEntries.push(entry);
      else { this.lightweight = true; this.selectorRefs.set(entry.display_selector, entry.entry_ref); }
    }
  }

  private fail(error: unknown): void {
    const code = errorCode(error);
    this.clearDisplay();
    this.update({ error, page: null, selectedRef: null, rootsAfter: null, resolvedRoot: null, supportedActions: null,
      enumerating: false, enumerationIssue: null,
      ...(code.includes("denied") || code === "identity.authentication_required" || code === "remote.request_context_changed"
        ? { directory: null, roots: [], navigationRoots: [], driveKey: null, trail: [] } : {}) });
  }

  private stopEnumeration(error: unknown): void {
    this.update({ enumerating: false, enumerationIssue: error,
      page: this.state.page === null ? null : { ...this.state.page, next_cursor: null } });
  }

  private scheduleEnumeration(generation: number): void {
    if (!this.current(generation) || this.runtime.source !== "native_owner" || !this.state.enumerating ||
      this.enumerationFlight === generation || this.enumerationTimer !== null) return;
    // A task boundary after each small reply lets the first batch paint and
    // keeps navigation, selection and window closure responsive during a scan.
    this.enumerationTimer = setTimeout(() => {
      this.enumerationTimer = null;
      void this.readNext(generation);
    }, 0);
  }

  private async readNext(generation: number): Promise<void> {
    const { directory, page, pageSize } = this.state;
    const view = this.view;
    const epoch = this.qualificationEpoch;
    if (!this.current(generation) || this.qualificationsBlocked || this.state.error !== null || this.enumerationFlight === generation || view === null || directory === null || page?.next_cursor == null) return;
    if (this.pagesRead >= Math.ceil(DISPLAY_LIMIT / pageSize) || page.entries.length >= DISPLAY_LIMIT) {
      this.stopEnumeration(new Error("local_files.limit_exceeded"));
      return;
    }
    this.enumerationFlight = generation;
    try {
      const next = await this.runtime.list(view, { directory_ref: directory.entry_ref, cursor: page.next_cursor, page_size: pageSize });
      if (!this.current(generation) || epoch !== this.qualificationEpoch || this.qualificationsBlocked || this.state.error !== null) return;
      if (next.revision !== page.revision || next.directory_ref !== page.directory_ref) throw new Error("local_files.conflict");
      if (next.next_cursor !== null && this.cursors.has(next.next_cursor)) {
        this.stopEnumeration(new Error("local_files.cursor_not_progressing"));
        return;
      }
      if (page.entries.length + next.entries.length > DISPLAY_LIMIT) {
        this.stopEnumeration(new Error("local_files.limit_exceeded"));
        return;
      }
      this.index(next.entries);
      this.pagesRead += 1;
      if (next.next_cursor !== null) this.cursors.add(next.next_cursor);
      this.update({ page: { ...next, entries: [...page.entries, ...next.entries] }, enumerating: next.next_cursor !== null,
        resolvedRoot: next.resolved_root ?? null, supportedActions: next.resolved_root?.supported_actions ?? null });
    } catch (error) {
      if (!this.current(generation) || epoch !== this.qualificationEpoch) return;
      const code = errorCode(error);
      if (code === "local_files.limit_exceeded" || code.endsWith("response_binding_invalid")) this.stopEnumeration(error);
      else this.fail(error);
    } finally {
      if (this.enumerationFlight === generation) this.enumerationFlight = null;
      this.scheduleEnumeration(generation);
    }
  }

  // Home resets the family from its current backend generation, even when an
  // earlier navigation reply is still in flight. Legacy ports open a fresh view.
  home(): Promise<void> { return this.loadHome(null); }

  private async loadHome(initialDirectory: InitialNativeDirectory | null): Promise<void> {
    if (this.disposed) return;
    const previous = this.view;
    this.view = null;
    this.clearDisplay();
    const generation = this.state.generation + 1;
    this.update({ ...initial, pageSize: this.state.pageSize, presentation: this.state.presentation, phase: "roots", generation });
    const reset = previous !== null && this.runtime.home !== undefined;
    if (!reset) this.release(previous);
    try {
      const view = reset ? await this.runtime.home!(previous!) : await this.runtime.open(this.windowKey);
      if (!this.adoptView(view, generation)) return;
      const result = await this.runtime.roots(view, null);
      if (!this.current(generation)) return;
      const navigationRoots = result.roots.map(navigationRoot);
      if (initialDirectory !== null && result.after === null) {
        const choices = result.roots.filter(root => root.kind === "logical_drive" && root.displayName === initialDirectory.drive);
        const choice = choices[0];
        if (choices.length === 1 && choice !== undefined && typeof choice.selector === "string" && localFilesRootAvailable(choice)) {
          this.update({ navigationRoots });
          try { await this.openInitialDirectory(view, choice, initialDirectory.components, generation); }
          catch { if (this.current(generation)) await this.home(); }
          return;
        }
      }
      this.update({ roots: result.roots, rootsAfter: result.after, navigationRoots });
    } catch (error) {
      if (this.current(generation)) this.update({ error });
    } finally {
      if (this.current(generation)) { this.update({ phase: "idle" }); this.scheduleEnumeration(generation); }
    }
  }

  private async openInitialDirectory(view: LocalFileViewLease, root: LocalFilesRoot,
    components: readonly string[], generation: number): Promise<void> {
    // The display path only chooses names to look for. Every open uses a root
    // choice or child observed and authorized by this exact native browse view.
    let directory = await this.runtime.enter(view, root);
    if (!this.current(generation)) return;
    const trail = [directory];
    const pageSize = this.state.pageSize;
    let pagesRemaining = INITIAL_DIRECTORY_PAGE_LIMIT;
    for (const name of components) {
      if (!listableDirectory(directory)) throw new Error("local_files.denied");
      let cursor: string | null = null;
      let revision: string | null = null;
      let child: LocalFileEntryView | undefined;
      const cursors = new Set<string>();
      do {
        if (pagesRemaining-- <= 0) throw new Error("local_files.limit_exceeded");
        const page = await this.runtime.list(view, { directory_ref: directory.entry_ref, cursor, page_size: pageSize });
        if (!this.current(generation)) return;
        if (page.directory_ref !== directory.entry_ref || page.entries.length > pageSize ||
          (revision !== null && page.revision !== revision) || (page.next_cursor !== null && cursors.has(page.next_cursor))) {
          throw new Error("local_files.browse_binding_invalid");
        }
        revision = page.revision;
        const matches = page.entries.filter(entry => entry.display_name === name);
        if (matches.length > 1) throw new Error("local_files.browse_binding_invalid");
        child = matches[0];
        cursor = page.next_cursor;
        if (cursor !== null) cursors.add(cursor);
      } while (child === undefined && cursor !== null);
      if (child === undefined || !listableDirectory(child)) throw new Error("local_files.not_found");
      const result = child.display_selector === undefined
        ? await this.runtime.navigate(view, child.entry_ref)
        : await this.runtime.navigateDisplay?.(view, child.display_selector);
      if (result === undefined) throw new Error("local_files.browse_binding_invalid");
      if (!this.adoptView(result.view, generation)) return;
      if (result.directory.display_name !== name) throw new Error("local_files.browse_binding_invalid");
      view = result.view;
      directory = result.directory;
      trail.push(directory);
    }
    this.update({ locationKind: "directory", driveKey: root.key });
    await this.firstPage(view, directory, trail, generation);
  }

  dispose(releaseWindow = true): void {
    if (this.disposed) return;
    this.disposed = true;
    this.clearDisplay();
    this.cutReference?.clearOwner(this);
    this.release(this.view);
    this.view = null;
    this.listeners.clear();
    if (releaseWindow && this.windowKey !== undefined && this.runtime.closeWindow !== undefined) {
      void this.runtime.closeWindow(this.windowKey).catch(() => {});
    }
  }

  private async run(phase: "directory" | "page", work: (view: LocalFileViewLease, generation: number) => Promise<void>): Promise<void> {
    if (this.disposed || this.view === null || this.state.phase !== "idle") return;
    const generation = this.state.generation + 1;
    const view = this.view;
    if (phase === "directory") this.clearDisplay();
    this.update({ phase, generation, error: null, notice: null, enumerating: false, enumerationIssue: null,
      ...(phase === "directory" ? { locationKind: "directory", roots: [], rootsAfter: null, page: null, selectedRef: null,
        resolvedRoot: null, supportedActions: null } : {}) });
    try { await work(view, generation); }
    catch (error) {
      // A failed page is never mixed with an old cursor/revision. Refresh uses
      // the backend's retained exact bookmark, not an inferred filesystem path.
      if (this.current(generation)) {
        this.fail(error);
      }
    } finally {
      if (this.current(generation)) { this.update({ phase: "idle" }); this.scheduleEnumeration(generation); }
    }
  }

  private presentDirectory(directory: LocalFileEntryView, trail: ReadonlyArray<LocalFileEntryView>): void {
    if (!listableDirectory(directory)) {
      throw new Error("local_files.denied");
    }
    // The trail records successful enter/navigation replies only. Historical
    // refs are labels, never replayed: native parent proves the current parent.
    this.update({ directory, trail, scrollTop: 0 });
  }

  private async firstPage(view: LocalFileViewLease, directory: LocalFileEntryView,
    trail: ReadonlyArray<LocalFileEntryView>, generation: number): Promise<void> {
    if (!this.current(generation)) return;
    this.presentDirectory(directory, trail);
    const page = await this.runtime.list(view, {
      directory_ref: directory.entry_ref, cursor: null, page_size: this.state.pageSize,
    });
    if (this.current(generation)) {
      if (page.directory_ref !== directory.entry_ref || page.entries.length > this.state.pageSize) throw new Error("local_files.browse_binding_invalid");
      this.index(page.entries);
      this.pagesRead = 1;
      if (page.next_cursor !== null) this.cursors.add(page.next_cursor);
      this.update({ page, enumerating: this.runtime.source === "native_owner" && page.next_cursor !== null,
        resolvedRoot: page.resolved_root ?? null, supportedActions: page.resolved_root?.supported_actions ?? null });
    }
  }

  async enter(root: LocalFilesRoot): Promise<void> {
    const choice = this.state.roots.find(value => value.key === root.key);
    if (choice === undefined || !localFilesRootAvailable(choice)) return;
    await this.run("directory", async (view, generation) => {
      const directory = await this.runtime.enter(view, choice);
      if (!this.current(generation)) return;
      this.update({ driveKey: this.runtime.source === "native_owner" ? choice.key : null });
      await this.firstPage(view, directory, [directory], generation);
    });
  }

  async openNativeDrive(key: string): Promise<void> {
    if (this.runtime.source !== "native_owner" || this.state.phase !== "idle") return;
    const selected = this.state.navigationRoots.find(root => root.key === key);
    if (selected === undefined || !localFilesRootAvailable(selected)) return;
    const choice = this.state.roots.find(root => root.key === key);
    if (choice !== undefined) { await this.enter(choice); return; }
    if (key === this.state.driveKey && this.state.directory !== null && this.state.error === null) {
      await this.openAncestor(0);
      return;
    }
    if (selected.kind !== "logical_drive") return;

    await this.run("directory", async (view, generation) => {
      // A drive click is a fresh logical slot selection, not a replay of the
      // old choice token or a claim about the disk bound to that slot.
      const next = await this.runtime.replace(view);
      if (!this.adoptView(next, generation)) return;
      const result = await this.runtime.roots(next, null);
      if (!this.current(generation)) return;
      const choices = result.roots.filter(root => root.kind === "logical_drive" && root.displayName === selected.displayName);
      const fresh = choices[0];
      if (choices.length !== 1 || fresh === undefined || typeof fresh.selector !== "string") throw new Error("local_files.stale_reference");
      if (!localFilesRootAvailable(fresh)) throw new Error("local_files.unavailable");
      const directory = await this.runtime.enter(next, fresh);
      if (!this.current(generation)) return;
      this.update({ navigationRoots: result.roots.map(navigationRoot), driveKey: fresh.key });
      await this.firstPage(next, directory, [directory], generation);
    });
  }

  async navigate(target: LocalFileEntryView): Promise<void> {
    const displayRef = this.displayRef(target);
    if (!this.hasCurrentDirectoryView() || target.kind !== "directory" || !target.allowed_actions.includes("list") || displayRef === null) return;
    const display = this.displayEntries.get(displayRef);
    const generation = this.state.generation;
    if (display?.kind !== "directory" || !this.entryFor(displayRef)?.allowed_actions.includes("list")) return;
    if (this.runtime.source === "native_owner" && display.display_selector !== undefined && this.runtime.navigateDisplay !== undefined) {
      const selector = display.display_selector;
      const trail = this.state.trail;
      await this.run("directory", async (view, generation) => {
        const result = await this.runtime.navigateDisplay!(view, selector);
        if (this.adopt(result, generation)) await this.firstPage(result.view, result.directory, [...trail, result.directory], generation);
      });
      return;
    }
    const current = this.state.directory?.display_selector !== undefined || display.display_selector !== undefined
      ? await this.qualifyForOperation(displayRef) : this.operationSnapshot();
    if (!this.current(generation) || current === null) return;
    const entry = this.entryFor(displayRef);
    if (entry === null || !entry.allowed_actions.includes("list")) return;
    const trail = this.state.trail;
    await this.run("directory", async (view, generation) => {
      const result = await this.runtime.navigate(view, entry.entry_ref);
      if (this.adopt(result, generation)) await this.firstPage(result.view, result.directory, [...trail, result.directory], generation);
    });
  }

  async parent(): Promise<void> {
    await this.openAncestor(this.state.trail.length - 2);
  }

  async openAncestor(index: number): Promise<void> {
    const { trail } = this.state;
    if (!Number.isInteger(index) || index < 0 || index >= trail.length - 1) return;
    await this.run("directory", async (view, generation) => {
      let current = view;
      for (let parent = trail.length - 2; parent >= index; parent--) {
        const result = await this.runtime.parent(current);
        if (!this.adopt(result, generation)) return;
        current = result.view;
        const nextTrail = [...trail.slice(0, parent), result.directory];
        if (parent === index) await this.firstPage(current, result.directory, nextTrail, generation);
        else this.presentDirectory(result.directory, nextTrail);
      }
    });
  }

  async refresh(pageSize = this.state.pageSize): Promise<void> {
    if (this.state.phase !== "idle" || ![16, 32, 64].includes(pageSize)) return;
    if (this.state.locationKind === "roots") { await this.home(); return; }
    if (this.state.directory === null) return;
    const trail = this.state.trail;
    await this.run("directory", async (view, generation) => {
      let result: LocalFileViewDirectory;
      try { result = await this.runtime.refresh(view); }
      catch (error) {
        if (this.runtime.source !== "native_owner" || errorCode(error) !== "local_files.browse_location_changed" || !this.current(generation)) throw error;
        const homeGeneration = this.state.generation + 1;
        await this.home();
        if (this.current(homeGeneration)) this.update({ notice: "位置已变化，已返回此电脑；请重新选择目录。" });
        return;
      }
      if (this.adopt(result, generation)) {
        this.update({ pageSize });
        await this.firstPage(result.view, result.directory, [...trail.slice(0, -1), result.directory], generation);
      }
    });
  }

  async more(): Promise<void> {
    if (this.runtime.source === "native_owner") { await this.readNext(this.state.generation); return; }
    const { directory, page, rootsAfter, pageSize } = this.state;
    if (directory !== null && page?.next_cursor) {
      await this.run("page", async (view, generation) => {
        const next = await this.runtime.list(view, { directory_ref: directory.entry_ref, cursor: page.next_cursor, page_size: pageSize });
        if (!this.current(generation)) return;
        if (next.revision !== page.revision || next.directory_ref !== page.directory_ref) throw new Error("local_files.conflict");
        this.index(next.entries);
        // Append only this exact revision. The UI windows rendered rows and
        // never claims a global sort or scans an unopened child.
        this.update({ page: { ...next, entries: [...page.entries, ...next.entries] }, resolvedRoot: next.resolved_root ?? null,
          supportedActions: next.resolved_root?.supported_actions ?? null });
      });
    } else if (directory === null && rootsAfter !== null) {
      await this.run("page", async (view, generation) => {
        const next = await this.runtime.roots(view, rootsAfter);
        if (this.current(generation)) this.update({ roots: [...this.state.roots, ...next.roots], rootsAfter: next.after,
          navigationRoots: [...this.state.navigationRoots, ...next.roots.map(navigationRoot)] });
      });
    }
  }
}
