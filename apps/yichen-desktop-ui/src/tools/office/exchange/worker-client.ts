import {
  assertNotAborted,
  EXCHANGE_LIMITS,
  type ExchangeOptions,
  OFFICE_SOURCE_DETECTION_MAX_BYTES,
  OfficeExchangeError,
} from "./common.js";
import type { ConversionRequest } from "./worker.js";

type RequestWithoutId = ConversionRequest extends infer R
  ? R extends { id: string }
    ? Omit<R, "id">
    : never
  : never;
export async function runOfficeConversion<T>(
  request: RequestWithoutId,
  options: ExchangeOptions = {},
): Promise<T> {
  assertNotAborted(options.signal);
  if (typeof Worker === "undefined")
    throw new OfficeExchangeError(
      "worker_unavailable",
      "This environment cannot isolate Office conversion; no main-thread fallback is used.",
    );
  const inputLimit =
    request.action === "detect"
      ? OFFICE_SOURCE_DETECTION_MAX_BYTES
      : EXCHANGE_LIMITS.maxInputBytes;
  if ("bytes" in request && request.bytes.byteLength > inputLimit)
    throw new OfficeExchangeError(
      "limit_exceeded",
      request.action === "detect"
        ? "Source detection input exceeds 64 MiB."
        : "Office input exceeds 32 MiB.",
    );
  return new Promise<T>((resolve, reject) => {
    const worker = new Worker(
        options.workerUrl ??
          new URL("./assets/office-exchange-worker.js", document.baseURI),
        { type: "module", name: "yichen-office-converter" },
      ),
      id = crypto.randomUUID();
    let finished = false;
    const finish = (action: () => void) => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      options.signal?.removeEventListener("abort", cancel);
      worker.terminate();
      action();
    };
    const cancel = () =>
      finish(() =>
        reject(
          new OfficeExchangeError(
            "aborted",
            "Conversion was cancelled; original bytes are unchanged.",
          ),
        ),
      );
    const timer = setTimeout(
      () =>
        finish(() =>
          reject(
            new OfficeExchangeError(
              "timeout",
              "Conversion exceeded 30 seconds; the worker was stopped.",
            ),
          ),
        ),
      EXCHANGE_LIMITS.timeoutMs,
    );
    options.signal?.addEventListener("abort", cancel, { once: true });
    worker.onmessage = (event) => {
      if (event.data.id !== id) return;
      if (event.data.phase) {
        options.onProgress?.(event.data.phase);
        return;
      }
      finish(() =>
        event.data.ok
          ? resolve(event.data.result as T)
          : reject(
              new OfficeExchangeError(
                event.data.code,
                event.data.message,
                event.data.losses,
              ),
            ),
      );
    };
    worker.onerror = (event) =>
      finish(() =>
        reject(
          new OfficeExchangeError(
            "invalid_file",
            `Isolated converter failed: ${event.message}`,
          ),
        ),
      );
    if (options.signal?.aborted) cancel();
    else worker.postMessage({ ...request, id });
  });
}
