import type { DocumentReaderAnchor, DocumentReaderSession } from "../document-reader/document-reader.js";
import { requireStandardPlainTextEditorTool, type PlainTextEditorBuffer } from "../standard-tools/text-editor-plain.js";
import {
  assertDocumentAction,
  detectDocumentFormat,
  DocumentCapabilityError,
  isSourceTextFormat,
  OFFICE_DOCUMENT_FORMATS,
  resolveDocumentCapabilities,
  sourceExtension,
  type DocumentCapabilities,
  type DocumentDetection,
  type DocumentFormat,
  type DocumentSourcePermissions,
} from "./document-capabilities.js";
import {
  acceptOfficeFrameEvent,
  type OfficeServiceAdapter,
  type OfficeSessionDescriptor,
  type OfficeSessionHandle,
} from "./office-service-adapter.js";
import {
  decodeSourceText,
  encodeSourceText,
  restoreSourceLineEndings,
  normalizedSourceText,
  type SourceTextDocument,
} from "./source-text-codec.js";
import { SourceSaveNotAppliedError } from "./source-save-outcome.js";

export type OriginalDocumentSource = Readonly<{
  sourceId: string;
  displayName: string;
  mimeType?: string;
  baselineId: string;
  writeSupported: boolean;
  actualWritable?: boolean;
  readonlyReason?: string;
}>;

export type OriginalDocumentSnapshot = Readonly<{
  sourceId: string;
  displayName: string;
  baselineId: string;
  format: DocumentFormat;
  detection: DocumentDetection;
  sourceText: string | null;
  sourceEncoding: SourceTextDocument["encoding"] | null;
  revision: number;
  dirty: boolean;
  saving: boolean;
  saveResultPending: boolean;
  error: string | null;
  capabilities: DocumentCapabilities;
  officeSession: OfficeSessionDescriptor | null;
  officeTransitioning: boolean;
  canUndo: boolean;
  canRedo: boolean;
}>;

export type OriginalDocumentViewState = Readonly<{
  anchor: DocumentReaderAnchor | null;
  selectionStart: number;
  selectionEnd: number;
  selectionDirection: "forward" | "backward" | "none";
  scrollTop: number;
  scrollLeft: number;
}>;

export type OriginalDocumentSession = Readonly<{
  getSnapshot(): OriginalDocumentSnapshot;
  readonly buffer: PlainTextEditorBuffer | null;
  subscribe(listener: () => void): () => void;
  replaceText(text: string, options?: Readonly<{ normalizedNewlines?: boolean }>): void;
  save(): Promise<void>;
  /** Wait for a running save or report an unresolved effect; never starts a write. */
  waitForPendingSave(): Promise<void>;
  exportDraftBytes(): Promise<OriginalDocumentDraftExport>;
  getReader(): Promise<DocumentReaderSession>;
  getViewState(): OriginalDocumentViewState;
  updateViewState(patch: Partial<OriginalDocumentViewState>): void;
  setPresentation(presentation: "read" | "quick" | "full"): Promise<void>;
  undo(): void;
  redo(): void;
  waitForComposition(): Promise<void>;
  /** Runtime authorization changes immediately remove both UI and direct API write access. */
  updatePermissions(permissions: Partial<DocumentSourcePermissions>): void;
  handleOfficeEvent(event: Readonly<{ origin: string; data: unknown }>): Promise<boolean>;
  dispose(): Promise<void>;
}>;

export type OriginalDocumentDraftExport = Readonly<{
  bytes: Uint8Array;
  mimeType: string;
  fileExtension: string;
  displayName: string;
}>;

export type OriginalDocumentOpenOptions = Readonly<{
  source: OriginalDocumentSource;
  bytes: Uint8Array;
  write?: (bytes: Uint8Array, expectedBaselineId: string, options: { operationId: string }) => Promise<Readonly<{ baselineId: string }>>;
  office?: OfficeServiceAdapter;
  signal?: AbortSignal;
}>;

/** File paths and file capabilities stay in module-owned ports, never in this tool. */
export async function openOriginalDocumentSession(options: OriginalDocumentOpenOptions): Promise<OriginalDocumentSession> {
  if (!options.source.sourceId || !options.source.baselineId || options.bytes.length > 64 * 1024 * 1024) throw new Error("document.source_invalid");
  const bytes = options.bytes.slice();
  const detection = await detectDocumentFormat({ name: options.source.displayName, bytes, ...(options.source.mimeType ? { mimeType: options.source.mimeType } : {}), ...(options.signal ? { signal: options.signal } : {}) });
  let sourceCodec: SourceTextDocument | null = isSourceTextFormat(detection.format) && detection.verified ? decodeSourceText(bytes) : null;
  let text = sourceCodec?.text ?? null;
  const buffer = sourceCodec !== null ? requireStandardPlainTextEditorTool().createBuffer({ editorId: `original:${options.source.sourceId}`, initialText: normalizedSourceText(sourceCodec.text), maxContentBytes: 33_554_432 }) : null;
  let baselineId = options.source.baselineId;
  let permissions: DocumentSourcePermissions = {
    readable: true,
    writeAuthorized: options.source.writeSupported && options.write !== undefined,
    actualWritable: options.source.actualWritable ?? options.source.writeSupported,
  };
  let office: OfficeSessionHandle | null = null;
  let presentation: "read" | "quick" | "full" = "read";
  let officeError: string | null = null;
  if (options.office?.supports(detection.format) && OFFICE_DOCUMENT_FORMATS.includes(detection.format)) {
    const request = {
      sourceSessionId: options.source.sourceId, baselineId, displayName: options.source.displayName, detection,
      mode: "read" as const,
    };
    try { office = await options.office.open(request, options.signal); }
    catch (cause) {
      officeError = errorCode(cause);
    }
  }
  if (options.signal?.aborted) {
    await office?.close();
    throw options.signal.reason ?? new Error("document.open_aborted");
  }
  const capabilities = () => resolveDocumentCapabilities({
    detection,
    source: permissions,
    presentation,
    engines: {
      ...(office === null ? {} : {
        officeAvailable: true,
        officeFormat: office.descriptor.format,
        originalRoundTripValidated: office.descriptor.roundTripValidated,
        preservedFeatures: office.descriptor.preservedFeatures,
        officeQuickEditing: office.descriptor.quickEditing,
        officeReadonlyEnforced: office.descriptor.readonlyEnforced,
      }),
    },
  });
  let snapshot: OriginalDocumentSnapshot = Object.freeze({
    sourceId: options.source.sourceId, displayName: options.source.displayName, baselineId, format: detection.format, detection,
    sourceText: text, sourceEncoding: sourceCodec?.encoding ?? null, revision: 0, dirty: false, saving: false, saveResultPending: false,
    error: officeError, capabilities: capabilities(), officeSession: office?.descriptor ?? null, officeTransitioning: false, canUndo: false, canRedo: false,
  });
  const listeners = new Set<() => void>();
  let disposed = false;
  let readerPromise: Promise<DocumentReaderSession> | null = null;
  let savePromise: Promise<void> | null = null;
  let acceptedSave: Promise<void> | null = null;
  let saveAttempt: { operationId: string; bytes: Uint8Array; baseline: string; revision: number } | null = null;
  let disposePromise: Promise<void> | null = null;
  let presentationTail: Promise<void> = Promise.resolve();
  let viewState: OriginalDocumentViewState = { anchor: null, selectionStart: 0, selectionEnd: 0, selectionDirection: "none", scrollTop: 0, scrollLeft: 0 };
  const rawEndings = new Map<number, string>([[buffer?.getSnapshot().historyEntryId ?? 0, captureEndings(text ?? "")]]);
  let pendingRawText: string | null = null;
  const publish = (patch: Partial<OriginalDocumentSnapshot>) => {
    snapshot = Object.freeze({ ...snapshot, ...patch, capabilities: capabilities() });
    for (const listener of listeners) { try { listener(); } catch { /* Observers cannot invalidate accepted writes. */ } }
  };
  const assertOpen = () => { if (disposed) throw new Error("document.session_disposed"); };
  const releaseReader = () => {
    const previous = readerPromise;
    readerPromise = null;
    if (previous !== null) void previous.then((reader) => reader.dispose(), () => undefined).catch(() => undefined);
  };
  buffer?.setReadOnly(true);
  const unsubscribeBuffer = buffer?.subscribe(() => {
    const state = buffer.getSnapshot();
    const knownEndings = rawEndings.get(state.historyEntryId);
    text = pendingRawText ?? (knownEndings === undefined ? restoreSourceLineEndings(text ?? "", state.content.text) : applyEndings(state.content.text, knownEndings));
    rawEndings.set(state.historyEntryId, captureEndings(text));
    const retained = new Set(buffer.getHistoryEntryIds());
    for (const id of rawEndings.keys()) if (!retained.has(id)) rawEndings.delete(id);
    const selection = buffer.getSelection();
    viewState = { ...viewState, selectionStart: selection.start, selectionEnd: selection.end, selectionDirection: selection.direction ?? "none" };
    releaseReader();
    publish({ sourceText: text, revision: state.revision, dirty: text !== sourceCodec?.text, canUndo: buffer.canUndo(), canRedo: buffer.canRedo(), error: null });
  });
  const save = (): Promise<void> => {
    assertOpen();
    assertDocumentAction(snapshot.capabilities, "save");
    if (savePromise !== null) return savePromise;
    if (!snapshot.dirty && !saveAttempt) return Promise.resolve();
    const capturedText = text;
    const capturedRevision = snapshot.revision;
    const expectedBaselineId = baselineId;
    const codec = sourceCodec;
    const writer = options.write;
    if (writer === undefined) throw new DocumentCapabilityError("permission_denied", "save");
    savePromise = Promise.resolve().then(async () => {
      try {
        let attempt = saveAttempt;
        if (!attempt) {
          const output = codec !== null && capturedText !== null ? encodeSourceText(codec, capturedText) : office !== null ? await office.exportOriginal(expectedBaselineId) : null;
          if (output === null) throw new DocumentCapabilityError("feature_not_roundtrippable", "save");
          if (office !== null) {
            const exportedFormat = await detectDocumentFormat({ name: "office-export", bytes: output });
            const expectedFormat = detection.format === "wps_ooxml" ? "docx" : detection.format;
            if (!exportedFormat.verified || exportedFormat.format !== expectedFormat || detection.features.some((feature) => !exportedFormat.features.includes(feature))) {
              throw new DocumentCapabilityError("feature_not_roundtrippable", "save");
            }
          }
          attempt = {operationId: `notebook-save-${crypto.randomUUID()}`, bytes: output, baseline: expectedBaselineId, revision: capturedRevision};
        }
        // Recheck authorization after an asynchronous Office export, before file effects.
        assertDocumentAction(capabilities(), "save");
        saveAttempt = attempt;
        const receipt = await writer(attempt.bytes, attempt.baseline, {operationId: attempt.operationId});
        if (!receipt.baselineId) throw new Error("document.save_receipt_invalid");
        baselineId = receipt.baselineId;
        saveAttempt = null;
        if (codec !== null) sourceCodec = decodeSourceText(attempt.bytes);
        publish({ baselineId, saveResultPending: false, dirty: sourceCodec !== null ? text !== sourceCodec.text : snapshot.revision !== attempt.revision });
        if (office !== null) {
          try { await office.acknowledgeSaved(attempt.baseline, baselineId); }
          catch (cause) {
            // The file was committed. Do not relabel it unsaved or retry its old baseline.
            permissions = { ...permissions, versionMatches: false };
            publish({ error: `document.office.saved_acknowledgement_failed:${errorCode(cause)}` });
          }
        }
      } catch (cause) {
        const code = errorCode(cause);
        if (cause instanceof SourceSaveNotAppliedError) saveAttempt = null;
        if (code === "notebook.source_reference_expired") permissions = { ...permissions, referenceValid: false };
        else if (code === "notebook.source_permission_denied" || /(?:authorization|auth)_epoch/iu.test(code)) permissions = { ...permissions, writeAuthorized: false };
        else if (code === "notebook.source_changed") permissions = { ...permissions, versionMatches: false };
        buffer?.setReadOnly(!capabilities().actions.edit.enabled);
        publish({ error: code });
        throw cause;
      } finally {
        savePromise = null;
        if (!saveAttempt) acceptedSave = null;
        publish({ saving: false, saveResultPending: saveAttempt !== null });
      }
    });
    acceptedSave = savePromise;
    void acceptedSave.catch(() => {});
    publish({ saving: true, error: null });
    return savePromise;
  };
  return Object.freeze({
    getSnapshot: () => snapshot,
    buffer,
    undo: () => { assertOpen(); assertDocumentAction(snapshot.capabilities, "edit"); buffer?.undo(); },
    redo: () => { assertOpen(); assertDocumentAction(snapshot.capabilities, "edit"); buffer?.redo(); },
    waitForComposition: () => buffer?.waitForComposition() ?? Promise.resolve(),
    waitForPendingSave: () => acceptedSave ?? Promise.resolve(),
    getViewState: () => {
      const selection = buffer?.getSelection();
      const scroll = presentation !== "read" || detection.format === "plain_text" ? buffer?.getScrollPosition() : undefined;
      return selection === undefined ? viewState : Object.freeze({ ...viewState, selectionStart: selection.start, selectionEnd: selection.end, selectionDirection: selection.direction ?? "none", ...(scroll ? { scrollTop: scroll.top, scrollLeft: scroll.left } : {}) });
    },
    updateViewState: (patch: Partial<OriginalDocumentViewState>) => {
      viewState = Object.freeze({ ...viewState, ...patch });
      if (patch.selectionStart !== undefined || patch.selectionEnd !== undefined || patch.selectionDirection !== undefined) buffer?.setSelection({ start: viewState.selectionStart, end: viewState.selectionEnd, direction: viewState.selectionDirection });
      if ((patch.scrollTop !== undefined || patch.scrollLeft !== undefined) && (presentation !== "read" || detection.format === "plain_text")) buffer?.setScrollPosition({ top: viewState.scrollTop, left: viewState.scrollLeft });
    },
    setPresentation: (nextPresentation: "read" | "quick" | "full"): Promise<void> => {
      assertOpen();
      const apply = async () => {
        await buffer?.waitForComposition();
        assertOpen();
        if (office === null) {
          presentation = nextPresentation;
          buffer?.setReadOnly(!capabilities().actions.edit.enabled);
          publish({});
          return;
        }
        const editing = nextPresentation !== "read";
        if (editing && (!permissions.writeAuthorized || !permissions.actualWritable)) throw new DocumentCapabilityError("permission_denied", "edit");
        if (nextPresentation === "quick" && !office.descriptor.quickEditing) throw new DocumentCapabilityError("feature_not_roundtrippable", "quick");
        publish({ officeTransitioning: true });
        try {
          await office.setMode(editing ? "edit" : "read");
          presentation = nextPresentation;
          publish({ officeSession: office.descriptor, error: null });
        } catch (cause) {
          publish({ error: errorCode(cause) });
          throw cause;
        } finally { publish({ officeTransitioning: false }); }
      };
      const next = presentationTail.then(apply, apply);
      presentationTail = next.catch(() => undefined);
      return next;
    },
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    replaceText: (next: string, replaceOptions: Readonly<{ normalizedNewlines?: boolean }> = {}) => {
      assertOpen();
      assertDocumentAction(snapshot.capabilities, "edit");
      if (sourceCodec === null || text === null) throw new DocumentCapabilityError("feature_not_roundtrippable", "edit");
      const replacement = replaceOptions.normalizedNewlines ? restoreSourceLineEndings(text, next) : next;
      if (replacement === text) return;
      // Validate scalar text without imposing an encoding conversion on a draft.
      encodeSourceText(sourceCodec, replacement, { transcodeTo: "utf-8", bom: false });
      if (buffer === null) throw new DocumentCapabilityError("feature_not_roundtrippable", "edit");
      pendingRawText = replacement;
      try {
        const previousRevision = buffer.getSnapshot().revision;
        buffer.replaceText(normalizedSourceText(replacement));
        if (previousRevision === buffer.getSnapshot().revision) {
          text = replacement;
          rawEndings.set(buffer.getSnapshot().historyEntryId, captureEndings(replacement));
          publish({ sourceText: text, revision: snapshot.revision + 1, dirty: text !== sourceCodec.text, error: null });
        }
      } finally { pendingRawText = null; }
    },
    save,
    exportDraftBytes: async (): Promise<OriginalDocumentDraftExport> => {
      assertOpen();
      const output = sourceCodec !== null && text !== null ? encodeSourceText(sourceCodec, text) : office !== null ? await office.exportDraftCopy(baselineId) : bytes.slice();
      if (office !== null) {
        const verified = await detectDocumentFormat({ name: "office-export", bytes: output });
        if (!verified.verified || verified.format !== (detection.format === "wps_ooxml" ? "docx" : detection.format) || detection.features.some((feature) => !verified.features.includes(feature))) throw new DocumentCapabilityError("feature_not_roundtrippable", "save");
      }
      const mimeType = sourceCodec !== null ? `${detection.format === "html" ? "text/html" : detection.format === "markdown" ? "text/markdown" : "text/plain"};charset=${sourceCodec.encoding}` : options.source.mimeType || "application/octet-stream";
      return { bytes: output, mimeType, fileExtension: sourceExtension(options.source.displayName) || "bin", displayName: options.source.displayName };
    },
    getReader: () => {
      assertOpen();
      assertDocumentAction(snapshot.capabilities, "read");
      if (office !== null) return Promise.reject(new Error("document.office_uses_controlled_surface"));
      if (readerPromise !== null) return readerPromise;
      const content = sourceCodec !== null && text !== null ? encodeSourceText(sourceCodec, text, { transcodeTo: "utf-8", bom: false }) : bytes.slice();
      const reading = import("../standard-tools/document-reader.js").then(({ requireStandardDocumentReaderTool }) => requireStandardDocumentReaderTool().open({
        operation: "open", source_bytes: content, source_name: options.source.displayName, mime_type: options.source.mimeType ?? null,
      }, { ownerKey: `original:${options.source.sourceId}` }));
      readerPromise = reading;
      void reading.catch(() => { if (readerPromise === reading) readerPromise = null; });
      return reading;
    },
    updatePermissions: (patch: Partial<DocumentSourcePermissions>) => {
      assertOpen();
      permissions = { ...permissions, ...patch };
      buffer?.setReadOnly(!capabilities().actions.edit.enabled);
      publish({});
      if ((!permissions.writeAuthorized || !permissions.actualWritable || permissions.referenceValid === false || permissions.available === false) && office?.descriptor.mode === "edit") {
        publish({ officeTransitioning: true });
        void office.setMode("read").then(() => publish({ officeSession: office?.descriptor ?? null, officeTransitioning: false }), (cause: unknown) => publish({ officeTransitioning: false, error: errorCode(cause) }));
      }
    },
    handleOfficeEvent: async (event: Readonly<{ origin: string; data: unknown }>): Promise<boolean> => {
      assertOpen();
      if (office === null) return false;
      const accepted = acceptOfficeFrameEvent(office.descriptor, event);
      if (accepted === null) return false;
      assertDocumentAction(snapshot.capabilities, "edit");
      if (accepted.operation === "dirty_changed") publish({ dirty: accepted.dirty === true, revision: snapshot.revision + 1 });
      else await save();
      return true;
    },
    dispose: () => {
      if (disposePromise !== null) return disposePromise;
      disposed = true;
      listeners.clear();
      unsubscribeBuffer?.();
      buffer?.setReadOnly(true);
      buffer?.setComposing(false);
      disposePromise = (async () => {
        const failures: unknown[] = [];
        if (savePromise !== null) { try { await savePromise; } catch { /* Save failure was already surfaced to its caller. */ } }
        await presentationTail;
        if (readerPromise !== null) { try { await (await readerPromise).dispose(); } catch (cause) { failures.push(cause); } }
        if (office !== null) { try { await office.close(); } catch (cause) { failures.push(cause); } }
        if (failures.length) throw new AggregateError(failures, "document.session_cleanup_failed");
      })();
      return disposePromise;
    },
  });
}

function errorCode(error: unknown): string {
  if (error instanceof DocumentCapabilityError) return `document.${error.action}.${error.reason}`;
  if (error !== null && typeof error === "object" && "code" in error && typeof error.code === "string") return error.code;
  return error instanceof Error && /^[a-z][a-z0-9_.:]+$/u.test(error.message) ? error.message : "document.operation_failed";
}

function captureEndings(text: string): string {
  const endings = [...text.matchAll(/\r\n|\r|\n/gu)].map((match) => match[0] === "\r\n" ? "b" : match[0] === "\r" ? "r" : "n").join("");
  return endings.length && [...endings].every((ending) => ending === endings[0]) ? endings[0]! : endings;
}

function applyEndings(normalized: string, endings: string): string {
  let index = 0;
  return normalized.replace(/\n/gu, () => {
    const ending = endings.length === 1 ? endings : endings[index++];
    return ending === "b" ? "\r\n" : ending === "r" ? "\r" : "\n";
  });
}
