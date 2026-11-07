import {
  inspectXlsxWriteBackSourceCore,
  prepareXlsxWriteBackCore,
} from "./index.js";
import { XlsxWriteBackError } from "./types.js";
import type { WriteBackWorkerMessage } from "./worker-client.js";

const scope = globalThis as unknown as {
  onmessage: ((event: MessageEvent<WriteBackWorkerMessage>) => void) | null;
  postMessage(value: unknown): void;
};
scope.onmessage = async (event) => {
  const request = event.data;
  try {
    const result =
      request.operation === "inspect"
        ? await inspectXlsxWriteBackSourceCore({
            sourceBytes: request.sourceBytes,
          })
        : await prepareXlsxWriteBackCore({
            ...request.request,
            onProgress: (phase) => scope.postMessage({ id: request.id, phase }),
          });
    scope.postMessage({ id: request.id, ok: true, result });
  } catch (cause) {
    const issue = cause instanceof XlsxWriteBackError ? cause.issues[0] : null;
    scope.postMessage({
      id: request.id,
      ok: false,
      code: issue?.code ?? "invalid_package",
      location: issue?.location ?? "package",
      message: cause instanceof Error ? cause.message : String(cause),
    });
  }
};
