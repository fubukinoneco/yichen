import { encodeNativeOfficeDocument } from "../host/native-codec.js";
import {
  XLSX_SCALAR_WRITEBACK_PROFILE as PROFILE,
  XlsxWriteBackError,
  type XlsxSourceInspection,
  type XlsxSourceInspectRequest,
  type XlsxWriteBackPrepared,
  type XlsxWriteBackPrepareRequest,
} from "./types.js";
import { assertActive, fail } from "./util.js";

export type WriteBackWorkerMessage =
  | Readonly<{ id: string; operation: "inspect"; sourceBytes: Uint8Array }>
  | Readonly<{
      id: string;
      operation: "prepare";
      request: Omit<
        XlsxWriteBackPrepareRequest,
        "signal" | "workerUrl" | "onProgress"
      >;
    }>;

function run<T>(
  operation: "inspect" | "prepare",
  request: XlsxSourceInspectRequest | XlsxWriteBackPrepareRequest,
): Promise<T> {
  assertActive(request.signal);
  if (typeof Worker === "undefined")
    return Promise.reject(
      new XlsxWriteBackError(
        "worker_unavailable",
        "runtime",
        "当前环境不能隔离原格式验真；不会退回主线程重解析。",
      ),
    );
  if (request.sourceBytes.length > PROFILE.maxSourceBytes)
    return Promise.reject(
      new XlsxWriteBackError(
        "source_budget",
        "source",
        "源文件超过 8 MiB 写回预算。",
      ),
    );
  const sourceInput = request.sourceBytes,
    sourceCopy = sourceInput.slice(),
    documentInput =
      operation === "prepare"
        ? (request as XlsxWriteBackPrepareRequest).document
        : null,
    modelBytes = documentInput
      ? encodeNativeOfficeDocument(documentInput)
      : null,
    signal = request.signal;
  const id = crypto.randomUUID(),
    generation =
      operation === "prepare"
        ? (request as XlsxWriteBackPrepareRequest).generation
        : undefined,
    preparedRequest =
      operation === "prepare"
        ? {
            sourceBytes: sourceCopy,
            expectedSourceFingerprint: {
              ...(request as XlsxWriteBackPrepareRequest)
                .expectedSourceFingerprint,
            },
            document: documentInput!,
            ...(generation === undefined ? {} : { generation }),
          }
        : null;
  return new Promise<T>((resolve, reject) => {
    let worker: Worker;
    try {
      worker = new Worker(
        request.workerUrl ??
          new URL("assets/office-writeback-worker.js", document.baseURI),
        { type: "module", name: "yichen-xlsx-writeback-validator" },
      );
    } catch (error) {
      reject(
        new XlsxWriteBackError(
          "worker_start_failed",
          "runtime",
          error instanceof Error ? error.message : "原格式验真 Worker 未启动。",
        ),
      );
      return;
    }
    let finished = false;
    const finish = (action: () => void) => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      worker.terminate();
      action();
    };
    const abort = () =>
      finish(() =>
        reject(
          new XlsxWriteBackError(
            "aborted",
            "runtime",
            "已终止验真 Worker，原源文件和未决写操作不受影响。",
          ),
        ),
      );
    const timer = setTimeout(
      () =>
        finish(() =>
          reject(
            new XlsxWriteBackError(
              "timeout",
              "runtime",
              "原格式验真超过 30 秒，Worker 已终止。",
            ),
          ),
        ),
      30000,
    );
    signal?.addEventListener("abort", abort, { once: true });
    worker.onmessage = (event) => {
      const data = event.data;
      if (!data || data.id !== id) return;
      if (data.phase) {
        try {
          request.onProgress?.(data.phase);
        } catch {
          finish(() =>
            reject(
              new XlsxWriteBackError(
                "progress_callback_failed",
                "runtime",
                "进度处理失败，已停止验真。",
              ),
            ),
          );
        }
        return;
      }
      if (!data.ok) {
        finish(() =>
          reject(
            new XlsxWriteBackError(
              String(data.code ?? "validation_failed"),
              String(data.location ?? "package"),
              String(data.message ?? "原格式验真失败。"),
            ),
          ),
        );
        return;
      }
      finish(() => {
        try {
          if (
            sourceInput.length !== sourceCopy.length ||
            !sourceCopy.every((value, index) => sourceInput[index] === value)
          )
            fail(
              "source_changed_during_prepare",
              "source",
              "Worker 工作期间源字节改变，请重新读取源文件。",
            );
          if (documentInput && modelBytes) {
            const after = encodeNativeOfficeDocument(documentInput);
            if (
              after.length !== modelBytes.length ||
              !modelBytes.every((value, index) => after[index] === value)
            )
              fail(
                "model_changed_during_prepare",
                "snapshot",
                "Worker 工作期间模型改变，请重新收束编辑。",
              );
          }
          assertActive(signal);
          resolve(data.result as T);
        } catch (error) {
          reject(error);
        }
      });
    };
    worker.onerror = (error) =>
      finish(() =>
        reject(
          new XlsxWriteBackError(
            "worker_failed",
            "runtime",
            error.message || "原格式验真 Worker 异常。",
          ),
        ),
      );
    if (signal?.aborted) {
      abort();
      return;
    }
    const message: WriteBackWorkerMessage =
      operation === "prepare"
        ? { id, operation, request: preparedRequest! }
        : { id, operation, sourceBytes: sourceCopy };
    try {
      worker.postMessage(message);
    } catch (error) {
      finish(() => reject(error));
    }
  });
}
export const inspectInWorker = (request: XlsxSourceInspectRequest) =>
  run<XlsxSourceInspection>("inspect", request);
export const prepareInWorker = (request: XlsxWriteBackPrepareRequest) =>
  run<XlsxWriteBackPrepared>("prepare", request);
