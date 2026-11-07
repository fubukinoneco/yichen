import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import type { StandardDocumentReaderTool } from "../tools/standard-tools/types.js";
import {
  createDocumentReaderProtocolAdapterForTesting,
  DocumentReaderError,
  DOCUMENT_READER_MAX_SOURCE_BYTES,
  openDocumentReaderTracked,
  openDocumentReaderSourceTracked,
  type DocumentReaderErrorCode,
  type DocumentReaderOpenInput,
  type DocumentReaderOpenOptions,
  type DocumentReaderPage,
  type DocumentReaderProtocolResult,
  type DocumentReaderSearchResult,
  type DocumentReaderSession,
  type DocumentReaderSnapshot,
} from "../tools/document-reader/document-reader.js";
import {
  detectDocumentReaderFormat,
  documentReaderPickerExtensions,
  documentReaderSourceLimitForName,
  listDocumentReaderFormats,
  selectDocumentReaderFormats,
} from "../tools/document-reader/document-reader-formats.js";
import { DocumentReaderPageRenderer } from "../tools/document-reader/document-reader-view.js";
import type { DocumentReaderTaskHandle, DocumentReaderTaskSnapshot } from "../tools/document-reader/document-reader-task.js";
import { selectedDocumentSourceReference } from "../tools/document-reader/selected-source.js";
import { receiveBoundedRpcBytes, sendBoundedRpcBytes, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { LOCAL_READER_METADATA_MAX_BYTES, LOCAL_READER_RASTER_MAX_BYTES } from "./component-local-bundle-reader-contract.js";
import { detectDocumentFormat } from "../tools/document-capabilities/document-capabilities.js";

type Rpc = ReturnType<typeof createComponentAuthorRpc>;
type Started = Readonly<{ operation_ref: string; snapshot: DocumentReaderTaskSnapshot | null }>;
type Observer = (snapshot: DocumentReaderTaskSnapshot) => void;
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const workerFormats = new Set(["pdf", "xlsx", "mobi"]);
let bound: Rpc | undefined;
const unavailable = () => new DocumentReaderError("environment_unavailable", "Document reading requires a bound local component standard tool.");
const invalidResult = () => new DocumentReaderError("invalid_document", "The document reader returned an invalid result.");
const abort = (signal?: AbortSignal) => {
  if (signal?.aborted) throw new DocumentReaderError("aborted", "The document-reader operation was cancelled.");
};
function rpcPort(): Rpc {
  if (bound === undefined || !bound.isCurrent()) throw unavailable();
  return bound;
}

/** Fixed local bootstrap only. Identity, file references and workers stay with the host. */
export function bindLocalComponentDocumentReader(rpc: Rpc): void {
  if (bound !== undefined) throw unavailable();
  bound = rpc;
}

async function receive(rpc: Rpc, reference: BoundedRpcBytes, maximum: number, signal?: AbortSignal) {
  try {
    return await receiveBoundedRpcBytes(reference, maximum, (resultRef, offset) => {
      abort(signal); return rpc.call("readerResultRead", { result_ref: resultRef, offset });
    }, async resultRef => { await rpc.call("readerResultRelease", { result_ref: resultRef }); });
  } catch (cause) {
    if (record(reference) && typeof reference.result_ref === "string")
      await rpc.call("readerResultRelease", { result_ref: reference.result_ref }).catch(() => undefined);
    throw cause;
  }
}

async function operation<T>(rpc: Rpc, begin: () => Promise<Started>, consume: (value: unknown) => Promise<T>,
  signal?: AbortSignal, observe?: Observer): Promise<T> {
  abort(signal);
  let started: Started | undefined;
  let cancelResult: Promise<unknown> | undefined;
  const cancel = () => {
    if (started !== undefined) cancelResult ??= rpc.call("readerOperationCancel", { operation_ref: started.operation_ref });
    void cancelResult?.catch(() => undefined);
  };
  const stop = rpc.subscribeEvents(value => {
    if (record(value) && value.kind === "local_document_reader_progress" && value.operation_ref === started?.operation_ref
      && record(value.snapshot)) observe?.(value.snapshot as DocumentReaderTaskSnapshot);
  });
  signal?.addEventListener("abort", cancel, { once: true });
  try {
    started = await begin();
    if (!record(started) || typeof started.operation_ref !== "string" || !(started.snapshot === null || record(started.snapshot))) throw invalidResult();
    if (started.snapshot !== null) observe?.(started.snapshot);
    if (signal?.aborted) cancel();
    const reference = await rpc.call<BoundedRpcBytes>("readerOperationResult", { operation_ref: started.operation_ref });
    const bytes = await receive(rpc, reference, LOCAL_READER_METADATA_MAX_BYTES);
    let result: unknown;
    try { result = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)); }
    catch { throw invalidResult(); }
    if (!record(result)) throw invalidResult();
    if (record(result.snapshot)) observe?.(result.snapshot as DocumentReaderTaskSnapshot);
    if (result.ok === false && record(result.error) && typeof result.error.code === "string" && typeof result.error.message === "string")
      throw new DocumentReaderError(result.error.code as DocumentReaderErrorCode, result.error.message);
    if (result.ok !== true) throw invalidResult();
    abort(signal);
    return await consume(result.value);
  } catch (cause) {
    if (started !== undefined && signal?.aborted) { cancel(); await cancelResult; }
    abort(signal);
    throw cause;
  } finally {
    signal?.removeEventListener("abort", cancel); stop();
    if (started !== undefined) await rpc.call("readerOperationRelease", { operation_ref: started.operation_ref }).catch(() => undefined);
  }
}

function protocolValue<T>(value: unknown, status: DocumentReaderProtocolResult["status"]): T {
  if (!record(value)) throw invalidResult();
  if (value.status === "failed" && record(value.result) && typeof value.result.code === "string" && typeof value.result.message === "string")
    throw new DocumentReaderError(value.result.code as DocumentReaderErrorCode, value.result.message);
  if (value.status !== status) throw invalidResult();
  return value.result as T;
}

function remoteSession(rpc: Rpc, value: unknown, releaseSource?: () => Promise<void>): DocumentReaderSession {
  const snapshot = protocolValue<DocumentReaderSnapshot>(value, "opened");
  if (!record(value) || typeof value.session_id !== "string" || !record(snapshot)
    || !workerFormats.has(snapshot.format) || !Array.isArray(snapshot.outline) || !Number.isSafeInteger(snapshot.pageCount)) throw invalidResult();
  const sessionId = value.session_id;
  const canvasRefs = new WeakMap<HTMLCanvasElement, string>();
  const canvasRenders = new WeakMap<HTMLCanvasElement, AbortController>();
  const controllers = new Set<AbortController>();
  const pending = new Set<Promise<unknown>>();
  let disposePromise: Promise<void> | undefined;
  const usable = () => { if (disposePromise !== undefined) throw new DocumentReaderError("disposed", "The document-reader session is closed."); };
  const run = <T>(controller: AbortController, signal: AbortSignal | undefined, start: (signal: AbortSignal) => Promise<T>) => {
    const cancel = () => controller.abort();
    controllers.add(controller); signal?.addEventListener("abort", cancel, { once: true });
    if (signal?.aborted) cancel();
    const result = start(controller.signal).finally(() => {
      signal?.removeEventListener("abort", cancel); controllers.delete(controller); pending.delete(result);
    });
    pending.add(result); return result;
  };
  return Object.freeze({
    snapshot: () => { usable(); return snapshot; },
    read: (anchor, signal) => {
      usable();
      return run(new AbortController(), signal, operationSignal => operation(rpc, () => rpc.call("readerRead", { session_id: sessionId, anchor }),
        async result => protocolValue<DocumentReaderPage>(result, "read"), operationSignal));
    },
    search: (query, limit = 50, signal) => {
      usable();
      return run(new AbortController(), signal, operationSignal => operation(rpc, () => rpc.call("readerSearch", { session_id: sessionId, query, limit }),
        async result => protocolValue<ReadonlyArray<DocumentReaderSearchResult>>(result, "searched"), operationSignal));
    },
    renderPdfPage: (canvas, anchor, scalePercent, signal) => {
      usable();
      let rendererRef = canvasRefs.get(canvas);
      if (rendererRef === undefined) { rendererRef = crypto.randomUUID(); canvasRefs.set(canvas, rendererRef); }
      canvasRenders.get(canvas)?.abort();
      const controller = new AbortController(); canvasRenders.set(canvas, controller);
      return run(controller, signal, operationSignal => operation(rpc, () => rpc.call("readerRender", { session_id: sessionId, renderer_ref: rendererRef,
        anchor, scale_percent: scalePercent }), async result => {
        if (!record(result) || !record(result.page) || !record(result.png) || !Number.isSafeInteger(result.width)
          || !Number.isSafeInteger(result.height) || (result.width as number) < 1 || (result.height as number) < 1
          || (result.width as number) * (result.height as number) > 24_000_000) throw invalidResult();
        const png = await receive(rpc, result.png as BoundedRpcBytes, LOCAL_READER_RASTER_MAX_BYTES, controller.signal);
        await drawPng(canvas, png, result.width as number, result.height as number, controller.signal);
        return result.page as DocumentReaderPage;
      }, operationSignal)).finally(() => {
        if (canvasRenders.get(canvas) === controller) canvasRenders.delete(canvas);
      });
    },
    dispose: () => disposePromise ??= (async () => {
      const closing = rpc.call("readerClose", { session_id: sessionId });
      for (const controller of controllers) controller.abort();
      let failure: unknown;
      try {
        protocolValue<null>(await closing, "closed");
      } catch (cause) { failure = cause; }
      await Promise.allSettled([...pending]);
      try { await releaseSource?.(); }
      catch (cause) {
        throw new DocumentReaderError("dispose_failed", "The ranged document source could not be released.",
          failure === undefined ? cause : new AggregateError([failure, cause]));
      }
      if (failure !== undefined) throw failure;
    })(),
  });
}

async function drawPng(canvas: HTMLCanvasElement, bytes: Uint8Array, width: number, height: number, signal?: AbortSignal) {
  abort(signal);
  if (![137, 80, 78, 71, 13, 10, 26, 10].every((value, index) => bytes[index] === value)) throw invalidResult();
  const blob = new Blob([new Uint8Array(bytes).buffer], { type: "image/png" });
  const bitmap = typeof createImageBitmap === "function" ? await createImageBitmap(blob) : await new Promise<HTMLImageElement>((resolve, reject) => {
    const url = URL.createObjectURL(blob), image = new Image();
    image.onload = () => { URL.revokeObjectURL(url); resolve(image); };
    image.onerror = () => { URL.revokeObjectURL(url); reject(new DocumentReaderError("render_failed", "The PDF page image could not be decoded.")); };
    image.src = url;
  });
  try {
    abort(signal);
    if (bitmap.width !== width || bitmap.height !== height) throw invalidResult();
    const context = canvas.getContext("2d", { alpha: false });
    if (context === null) throw new DocumentReaderError("environment_unavailable", "Canvas rendering is unavailable.");
    canvas.width = width; canvas.height = height; context.drawImage(bitmap, 0, 0);
  } finally { if ("close" in bitmap) bitmap.close(); }
}

function mirrorOpen(start: (signal: AbortSignal, observe: Observer) => Promise<DocumentReaderSession>, options: DocumentReaderOpenOptions): DocumentReaderTaskHandle<DocumentReaderSession> {
  const controller = new AbortController(), listeners = new Set<() => void>();
  let snapshot: DocumentReaderTaskSnapshot = Object.freeze({ operationId: `reader-transfer-${crypto.randomUUID()}`,
    state: "running", phase: "reading", completedUnits: null, totalUnits: null, queuePosition: null, cancellable: true });
  let settled = false;
  const observe: Observer = value => {
    snapshot = Object.freeze({ ...value });
    for (const listener of [...listeners]) { try { listener(); } catch { /* Observer isolation matches the original task. */ } }
  };
  const cancel = () => { if (!settled) controller.abort(); };
  options.signal?.addEventListener("abort", cancel, { once: true });
  if (options.signal?.aborted) cancel();
  const result = Promise.resolve().then(() => start(controller.signal, observe)).then(
    session => { settled = true; return session; },
    cause => {
      settled = true;
      if (!["failed", "cancelled"].includes(snapshot.state)) observe({ ...snapshot, state: controller.signal.aborted ? "cancelled" : "failed",
        cancellable: false, queuePosition: null });
      throw cause;
    },
  ).finally(() => { options.signal?.removeEventListener("abort", cancel); listeners.clear(); });
  return Object.freeze({ snapshot: () => snapshot, subscribe: listener => {
    if (settled) return () => undefined; listeners.add(listener); return () => { listeners.delete(listener); };
  }, result, cancel });
}

function requiresHost(input: DocumentReaderOpenInput): boolean | "verified_zip" {
  try { return workerFormats.has(detectDocumentReaderFormat(input.source_name, input.mime_type ?? "", input.source_bytes)); }
  catch {
    const bytes = input.source_bytes;
    return bytes instanceof Uint8Array && bytes[0] === 80 && bytes[1] === 75
      && (bytes[2] === 3 && bytes[3] === 4 || bytes[2] === 5 && bytes[3] === 6) ? "verified_zip" : false;
  }
}

const openTracked: StandardDocumentReaderTool["openTracked"] = (input, options = {}) => {
  const route = requiresHost(input);
  if (route === false) return openDocumentReaderTracked(input, options);
  return mirrorOpen(async (signal, observe) => {
    abort(signal);
    if (input.source_bytes.byteLength > DOCUMENT_READER_MAX_SOURCE_BYTES)
      throw new DocumentReaderError("source_too_large", "The selected document is empty, too large, or has an invalid name.");
    if (route === "verified_zip") {
      const verified = await detectDocumentFormat({ name: input.source_name, bytes: input.source_bytes, signal,
        ...(input.mime_type === null ? {} : { mimeType: input.mime_type }) });
      if (!verified.verified || !workerFormats.has(verified.format)) {
        const tracked = openDocumentReaderTracked(input, { ...options, signal });
        const stop = tracked.subscribe(() => observe(tracked.snapshot())); observe(tracked.snapshot());
        try { return await tracked.result; } finally { stop(); }
      }
    }
    const rpc = rpcPort();
    let stageRef: string | undefined;
    try {
      return await operation(rpc, () => sendBoundedRpcBytes<Started>(input.source_bytes, DOCUMENT_READER_MAX_SOURCE_BYTES, {
        begin: async transfer => {
          abort(signal);
          const result = await rpc.call<{ stage_ref: string; next_offset: number }>("readerOpenBegin", { ...transfer,
            source_name: input.source_name, mime_type: input.mime_type, allowed_formats: options.allowedFormats ?? null });
          stageRef = result.stage_ref; return result;
        },
        append: (stage, offset, bytes) => { abort(signal); return rpc.call("readerOpenChunk", { stage_ref: stage, offset, bytes }); },
        commit: stage => { abort(signal); return rpc.call("readerOpenCommit", { stage_ref: stage }); },
        release: async stage => { await rpc.call("readerOpenRelease", { stage_ref: stage }); stageRef = undefined; },
      }), async value => remoteSession(rpc, value), signal, observe);
    } finally {
      if (stageRef !== undefined) await rpc.call("readerOpenRelease", { stage_ref: stageRef }).catch(() => undefined);
    }
  }, options);
};

const openSourceTracked: StandardDocumentReaderTool["openSourceTracked"] = (input, options = {}) => mirrorOpen(async (signal, observe) => {
  let sourceClosed = false, delegated = false;
  const close = async () => { if (!sourceClosed) { sourceClosed = true; await input.source.close(); } };
  try {
    abort(signal);
    const header = await input.source.readRange(0, Math.min(input.source.sizeBytes, input.source.maxRangeBytes, 68), { signal });
    let host = false;
    try { host = workerFormats.has(detectDocumentReaderFormat(input.source_name, input.mime_type ?? "", header)); }
    catch { /* The original parser reports unsupported input. */ }
    if (!host) {
      delegated = true;
      const tracked = openDocumentReaderSourceTracked(input, { ...options, signal });
      const stop = tracked.subscribe(() => observe(tracked.snapshot())); observe(tracked.snapshot());
      try { return await tracked.result; } finally { stop(); }
    }
    const reference = selectedDocumentSourceReference(input.source);
    if (reference === undefined || reference.sizeBytes !== input.source.sizeBytes || reference.maxRangeBytes !== input.source.maxRangeBytes)
      throw new DocumentReaderError("environment_unavailable", "Ranged host reading requires this instance's selected picker source.");
    const rpc = rpcPort();
    return await operation(rpc, () => rpc.call("readerOpenSource", { reference: reference.referenceId, size_bytes: reference.sizeBytes,
      max_range_bytes: reference.maxRangeBytes, source_name: input.source_name, mime_type: input.mime_type,
      allowed_formats: options.allowedFormats ?? null, renew_before_read: false }), async value => remoteSession(rpc, value, close), signal, observe);
  } catch (cause) { if (!delegated) await close(); throw cause; }
}, options);

export const standardDocumentReaderTool: StandardDocumentReaderTool = Object.freeze({
  kind: "document_reader", packageId: "yichen.document_reader", toolIds: Object.freeze(["yichen.document_reader.session"]), version: "0.1.0",
  featureSlices: Object.freeze(["reader.lifecycle", "reader.open", "reader.render", "reader.search"]),
  createProtocol: () => createDocumentReaderProtocolAdapterForTesting(input => openTracked(input).result),
  formats: listDocumentReaderFormats, open: (input, options) => openTracked(input, options).result, openTracked,
  openSource: (input, options) => openSourceTracked(input, options).result, openSourceTracked,
  pickerExtensions: documentReaderPickerExtensions, sourceLimitForName: documentReaderSourceLimitForName,
  renderer: DocumentReaderPageRenderer, selectFormats: selectDocumentReaderFormats,
});

export function requireStandardDocumentReaderTool(): StandardDocumentReaderTool { return standardDocumentReaderTool; }
export type { StandardDocumentReaderTool };
