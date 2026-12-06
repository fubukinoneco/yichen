import type { XlsxReaderWorkerRequest, XlsxReaderWorkerResponse } from "./xlsx-reader-contract.js";
import { parseXlsxReaderSections } from "./xlsx-reader-core.js";

const scope = globalThis as unknown as {
  onmessage: ((event: MessageEvent<XlsxReaderWorkerRequest>) => void) | null;
  postMessage(message: XlsxReaderWorkerResponse): void;
  close(): void;
};

scope.onmessage = (event) => {
  if (event.data.operation !== "parse") return;
  scope.onmessage = null;
  void parseXlsxReaderSections(event.data.sourceName, new Uint8Array(event.data.sourceBytes), (completed, total) => {
    scope.postMessage({ status: "progress", completed, total });
  }).then(
    (sections) => scope.postMessage({ status: "complete", sections }),
    (error: unknown) => scope.postMessage({ status: "failed", message: error instanceof Error ? error.message : "xlsx_parse_failed" }),
  ).finally(() => scope.close());
};
