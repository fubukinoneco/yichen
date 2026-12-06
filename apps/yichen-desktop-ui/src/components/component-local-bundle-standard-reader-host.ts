import type { StandardDocumentReaderTool } from "../tools/standard-tools/types.js";
import {
  createDocumentReaderHostProtocolAdapter,
  DocumentReaderError,
  DOCUMENT_READER_MAX_SOURCE_BYTES,
  type DocumentReaderAnchor,
  type DocumentReaderByteSource,
  type DocumentReaderFormat,
} from "../tools/document-reader/document-reader.js";
import type { DocumentReaderTaskSnapshot } from "../tools/document-reader/document-reader-task.js";
import { detectDocumentReaderFormat, documentReaderSourceLimitForName, selectDocumentReaderFormats } from "../tools/document-reader/document-reader-formats.js";
import { createBoundedRpcByteTransfers, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import { LOCAL_READER_METADATA_MAX_BYTES, LOCAL_READER_RASTER_MAX_BYTES } from "./component-local-bundle-reader-contract.js";
import { detectDocumentFormat } from "../tools/document-capabilities/document-capabilities.js";

const methods = new Set(["readerOpenBegin", "readerOpenChunk", "readerOpenCommit", "readerOpenRelease", "readerOpenSource",
  "readerRead", "readerSearch", "readerClose", "readerRender", "readerOperationResult", "readerOperationCancel",
  "readerOperationRelease", "readerResultRead", "readerResultRelease"]);
const fail = (code = "component.port_request_invalid") => Object.assign(new Error(code), { code });
const ref = (value: unknown): value is string => typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/u.test(value);
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail();
}
function anchor(value: unknown): asserts value is DocumentReaderAnchor {
  exact(value, ["version", "kind", "index"]);
  if (value.version !== 1 || !["page", "section", "offset"].includes(value.kind as string) || !natural(value.index)) throw fail();
}
function sourceMetadata(input: Record<string, unknown>) {
  if (typeof input.source_name !== "string" || !/^[^<>:"/\\|?*\u0000-\u001f]{1,256}$/u.test(input.source_name)
    || !(input.mime_type === null || typeof input.mime_type === "string" && input.mime_type.length <= 256)
    || !(input.allowed_formats === null || Array.isArray(input.allowed_formats))) throw fail();
  const formats = input.allowed_formats === null ? undefined : input.allowed_formats as DocumentReaderFormat[];
  selectDocumentReaderFormats(formats);
  return { source_name: input.source_name, mime_type: input.mime_type as string | null,
    ...(formats === undefined ? {} : { allowedFormats: formats }) };
}
function readerFailure(cause: unknown) {
  const error = cause instanceof DocumentReaderError ? cause
    : cause instanceof DOMException && cause.name === "AbortError"
      ? new DocumentReaderError("aborted", "The document-reader operation was cancelled.")
      : new DocumentReaderError("invalid_document", "The document-reader operation failed.", cause);
  return { code: error.code, message: error.message.slice(0, 512) };
}
type Operation = { cancel: () => void; result: Promise<BoundedRpcBytes>; snapshot?: () => DocumentReaderTaskSnapshot;
  reads: Set<string>; release: boolean; sessionId?: string; openedSession?: string; closed: boolean };
type Lease = { canvas: HTMLCanvasElement; active: number };

/** Fixed reader operations only. Original sessions, scheduler, workers and grants own execution. */
export function createLocalComponentStandardReaderHost(ports: Readonly<{
  reader: () => StandardDocumentReaderTool;
  ownerKey: string;
  isCurrent: () => boolean;
  notify?: (event: unknown) => void;
  createSource(reference: string, sizeBytes: number, maxRangeBytes: number, maxBytes: number, renewBeforeRead: boolean): DocumentReaderByteSource;
  createCanvas?: () => HTMLCanvasElement;
}>) {
  let retired = false;
  const current = () => { if (retired || !ports.isCurrent()) throw fail("component.port_retired"); };
  const transfers = createBoundedRpcByteTransfers({ isCurrent: () => !retired && ports.isCurrent(),
    maximumTransfers: 16, maximumRetainedBytes: LOCAL_READER_RASTER_MAX_BYTES });
  const protocol = createDocumentReaderHostProtocolAdapter({
    openTracked: (input, options) => ports.reader().openTracked(input, options),
    openSourceTracked: (input, options) => ports.reader().openSourceTracked(input, options),
  });
  const operations = new Map<string, Operation>();
  const renderers = new Map<string, Map<string, Lease>>();
  const publish = async (operation: Operation, value: unknown) => {
    current();
    const reference = await transfers.publishRead(new TextEncoder().encode(JSON.stringify(value)), LOCAL_READER_METADATA_MAX_BYTES);
    operation.reads.add(reference.result_ref);
    return reference;
  };
  const start = (run: (operation: Operation) => Promise<unknown>, cancel: () => void,
    snapshot?: () => DocumentReaderTaskSnapshot, sessionId?: string) => {
    current();
    if (operations.size >= 64) throw new DocumentReaderError("capacity_reached", "The reader operation transport is full.");
    const operationRef = crypto.randomUUID();
    const operation: Operation = { cancel, result: undefined!, reads: new Set(), release: false, closed: false,
      ...(snapshot === undefined ? {} : { snapshot }), ...(sessionId === undefined ? {} : { sessionId }) };
    operations.set(operationRef, operation);
    operation.result = Promise.resolve().then(() => run(operation)).then(
      value => publish(operation, { ok: true, value, ...(snapshot ? { snapshot: snapshot() } : {}) }),
      cause => publish(operation, { ok: false, error: readerFailure(cause), ...(snapshot ? { snapshot: snapshot() } : {}) }),
    ).finally(() => {
      if (operation.release && !retired) {
        for (const reference of operation.reads) transfers.releaseRead(reference);
        operations.delete(operationRef);
      }
    });
    void operation.result.catch(() => undefined);
    return { operation_ref: operationRef, snapshot: snapshot?.() ?? null };
  };
  const startOpen = (handle: ReturnType<typeof protocol.openTracked>) => {
    let stop: () => void = () => undefined;
    let started: ReturnType<typeof start>;
    try { started = start(async operation => {
      try {
        const result = await handle.result;
        if (result.status === "opened" && result.session_id !== null) operation.openedSession = result.session_id;
        if (operation.closed && operation.openedSession !== undefined) {
          await protocol.execute({ operation: "close", session_id: operation.openedSession });
          delete operation.openedSession;
          throw new DocumentReaderError("aborted", "The reader open was cancelled before delivery.");
        }
        return result;
      } finally { stop(); }
    }, handle.cancel, handle.snapshot); }
    catch (cause) { handle.cancel(); void handle.result.catch(() => undefined); throw cause; }
    stop = handle.subscribe(() => {
      if (!retired && ports.isCurrent()) ports.notify?.({ kind: "local_document_reader_progress",
        operation_ref: started.operation_ref, snapshot: handle.snapshot() });
    });
    return started;
  };
  const knownOperation = (value: unknown) => {
    if (!ref(value) || !operations.has(value)) throw fail("component.document_reader.operation_unavailable");
    return operations.get(value)!;
  };
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      current();
      switch (method) {
        case "readerOpenBegin": {
          exact(input, ["call_id", "size_bytes", "sha256", "source_name", "mime_type", "allowed_formats"]);
          const metadata = sourceMetadata(input);
          if (!ports.reader().featureSlices.includes("reader.open")) throw fail("component.standard_tool_feature_not_authorized");
          return transfers.beginWrite({ call_id: input.call_id as string, size_bytes: input.size_bytes as number,
            sha256: input.sha256 as string }, DOCUMENT_READER_MAX_SOURCE_BYTES, JSON.stringify(metadata), async bytes => {
            let format: string;
            try { format = detectDocumentReaderFormat(metadata.source_name, metadata.mime_type ?? "", bytes); }
            catch {
              const verified = await detectDocumentFormat({ name: metadata.source_name, bytes,
                ...(metadata.mime_type === null ? {} : { mimeType: metadata.mime_type }) });
              format = verified.verified ? verified.format : "unknown";
            }
            if (!["pdf", "xlsx", "mobi"].includes(format))
              throw new DocumentReaderError("unsupported_format", "This host port handles only the reader's fixed worker formats.");
            return startOpen(protocol.openTracked({ operation: "open", source_bytes: bytes, source_name: metadata.source_name,
              mime_type: metadata.mime_type }, { ownerKey: ports.ownerKey,
              ...(metadata.allowedFormats === undefined ? {} : { allowedFormats: metadata.allowedFormats }) }));
          });
        }
        case "readerOpenChunk":
          exact(input, ["stage_ref", "offset", "bytes"]);
          return transfers.appendWrite(input.stage_ref as string, input.offset as number, input.bytes as readonly number[]);
        case "readerOpenCommit":
          exact(input, ["stage_ref"]); return transfers.commitWrite(input.stage_ref as string);
        case "readerOpenRelease":
          exact(input, ["stage_ref"]); transfers.releaseWrite(input.stage_ref as string); return null;
        case "readerOpenSource": {
          exact(input, ["reference", "size_bytes", "max_range_bytes", "source_name", "mime_type", "allowed_formats", "renew_before_read"]);
          const metadata = sourceMetadata(input);
          if (!ref(input.reference) || !natural(input.size_bytes) || !natural(input.max_range_bytes)
            || typeof input.renew_before_read !== "boolean") throw fail();
          if (!ports.reader().featureSlices.includes("reader.open")) throw fail("component.standard_tool_feature_not_authorized");
          const source = ports.createSource(input.reference, input.size_bytes, input.max_range_bytes,
            documentReaderSourceLimitForName(metadata.source_name), input.renew_before_read);
          try {
            return startOpen(protocol.openSourceTracked({ operation: "open_source", source,
              source_name: metadata.source_name, mime_type: metadata.mime_type }, { ownerKey: ports.ownerKey,
              ...(metadata.allowedFormats === undefined ? {} : { allowedFormats: metadata.allowedFormats }) }));
          } catch (cause) { await source.close(); throw cause; }
        }
        case "readerRead": case "readerSearch": {
          exact(input, method === "readerRead" ? ["session_id", "anchor"] : ["session_id", "query", "limit"]);
          if (!ref(input.session_id)) throw fail();
          if (method === "readerRead") anchor(input.anchor);
          else if (typeof input.query !== "string" || input.query.length > 256 || !natural(input.limit)) throw fail();
          const controller = new AbortController();
          return start(() => protocol.execute(method === "readerRead"
            ? { operation: "read", session_id: input.session_id as string, anchor: input.anchor as DocumentReaderAnchor }
            : { operation: "search", session_id: input.session_id as string, query: input.query as string, limit: input.limit as number },
          controller.signal), () => controller.abort(), undefined, input.session_id);
        }
        case "readerRender": {
          exact(input, ["session_id", "renderer_ref", "anchor", "scale_percent"]);
          anchor(input.anchor);
          if (!ref(input.session_id) || !ref(input.renderer_ref) || !natural(input.scale_percent)
            || input.scale_percent < 50 || input.scale_percent > 300) throw fail();
          const sessionId = input.session_id;
          let leases = renderers.get(sessionId);
          if (leases === undefined) { leases = new Map(); renderers.set(sessionId, leases); }
          let lease = leases.get(input.renderer_ref);
          if (lease === undefined) {
            if (leases.size >= 2) throw new DocumentReaderError("capacity_reached", "The reader canvas limit has been reached.");
            lease = { canvas: ports.createCanvas?.() ?? document.createElement("canvas"), active: 0 };
            leases.set(input.renderer_ref, lease);
          }
          const canvasLease = lease, rendererRef = input.renderer_ref, ownedLeases = leases;
          canvasLease.active += 1;
          const controller = new AbortController();
          try {
            return start(async operation => {
              try {
                const page = await protocol.renderPdfPage(sessionId, canvasLease.canvas, input.anchor as DocumentReaderAnchor,
                  input.scale_percent as number, controller.signal);
                const blob = await new Promise<Blob>((resolve, reject) => canvasLease.canvas.toBlob(value => value === null
                  ? reject(new DocumentReaderError("render_failed", "The PDF page could not be encoded.")) : resolve(value), "image/png"));
                if (controller.signal.aborted) throw new DocumentReaderError("aborted", "The PDF render was cancelled.");
                current();
                const png = await transfers.publishRead(new Uint8Array(await blob.arrayBuffer()), LOCAL_READER_RASTER_MAX_BYTES);
                operation.reads.add(png.result_ref);
                return { page, width: canvasLease.canvas.width, height: canvasLease.canvas.height, png };
              } finally {
                canvasLease.active -= 1;
                if (canvasLease.active === 0) {
                  ownedLeases.delete(rendererRef);
                  if (ownedLeases.size === 0) renderers.delete(sessionId);
                  canvasLease.canvas.width = 1; canvasLease.canvas.height = 1;
                }
              }
            }, () => controller.abort(), undefined, sessionId);
          } catch (cause) { canvasLease.active -= 1; if (canvasLease.active === 0) ownedLeases.delete(rendererRef); throw cause; }
        }
        case "readerClose": {
          exact(input, ["session_id"]);
          if (!ref(input.session_id)) throw fail();
          for (const operation of operations.values()) if (operation.sessionId === input.session_id) operation.cancel();
          return protocol.execute({ operation: "close", session_id: input.session_id });
        }
        case "readerOperationResult":
          exact(input, ["operation_ref"]); return knownOperation(input.operation_ref).result;
        case "readerOperationCancel": {
          exact(input, ["operation_ref"]);
          const operation = knownOperation(input.operation_ref);
          operation.closed = true; operation.cancel();
          if (operation.openedSession !== undefined) {
            const sessionId = operation.openedSession; delete operation.openedSession;
            await protocol.execute({ operation: "close", session_id: sessionId });
          }
          return null;
        }
        case "readerOperationRelease": {
          exact(input, ["operation_ref"]);
          const operation = knownOperation(input.operation_ref);
          operation.release = true;
          await operation.result.catch(() => undefined);
          for (const reference of operation.reads) transfers.releaseRead(reference);
          operations.delete(input.operation_ref as string); return null;
        }
        case "readerResultRead":
          exact(input, ["result_ref", "offset"]); return transfers.read(input.result_ref as string, input.offset as number);
        case "readerResultRelease":
          exact(input, ["result_ref"]); transfers.releaseRead(input.result_ref as string); return null;
        default: throw fail("component.tool_unsupported");
      }
    },
    retire: async () => {
      retired = true;
      for (const operation of operations.values()) { operation.closed = true; operation.cancel(); }
      const closing = protocol.dispose();
      await Promise.allSettled([closing, ...[...operations.values()].map(operation => operation.result)]);
      await transfers.retire(); operations.clear(); renderers.clear();
      await closing;
    },
  });
}
