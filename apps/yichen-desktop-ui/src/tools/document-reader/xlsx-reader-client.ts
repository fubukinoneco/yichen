import type { DocumentReaderTaskProgress } from "./document-reader-task.js";
import {
  XLSX_READER_MAX_SECTION_CHARS,
  XLSX_READER_MAX_SECTIONS,
  XLSX_READER_MAX_SHEETS,
  XLSX_READER_MAX_TEXT_CHARS,
  type XlsxReaderSection,
} from "./xlsx-reader-contract.js";

export function parseXlsxInWorker(
  name: string,
  bytes: Uint8Array,
  signal: AbortSignal | undefined,
  report: (progress: DocumentReaderTaskProgress) => void,
): Promise<ReadonlyArray<XlsxReaderSection>> {
  if (typeof Worker === "undefined" || typeof globalThis.document === "undefined") {
    return Promise.reject(new Error("document_reader.xlsx_worker_unavailable"));
  }
  return new Promise((resolve, reject) => {
    const worker = new Worker(new URL("./assets/xlsx-worker.js", globalThis.document.baseURI), {
      name: "yichen-document-reader-xlsx", type: "module",
    });
    let settled = false;
    const finish = (action: () => void) => {
      if (settled) return;
      settled = true;
      signal?.removeEventListener("abort", cancel);
      worker.onmessage = null;
      worker.onerror = null;
      worker.onmessageerror = null;
      worker.terminate();
      action();
    };
    const cancel = () => finish(() => reject(new DOMException("The XLSX read was cancelled.", "AbortError")));
    signal?.addEventListener("abort", cancel, { once: true });
    worker.onmessage = (event: MessageEvent<unknown>) => {
      const message = event.data;
      const invalid = () => finish(() => reject(new Error("document_reader.xlsx_worker_invalid_response")));
      if (message === null || typeof message !== "object" || !("status" in message)) {
        invalid();
        return;
      }
      if (message.status === "progress" && "completed" in message && "total" in message &&
        typeof message.completed === "number" && typeof message.total === "number" &&
        Number.isSafeInteger(message.completed) && Number.isSafeInteger(message.total) &&
        message.completed >= 0 && message.completed <= message.total && message.total <= XLSX_READER_MAX_SHEETS) {
        report({ phase: "parsing", completedUnits: message.completed, totalUnits: message.total });
      } else if (message.status === "failed" && "message" in message && typeof message.message === "string") {
        const errorMessage = message.message;
        finish(() => reject(new Error(errorMessage)));
      } else if (message.status === "complete" && "sections" in message && validSections(message.sections)) {
        const sections = message.sections;
        finish(() => resolve(sections));
      } else invalid();
    };
    worker.onerror = (event) => finish(() => reject(new Error(event.message || "document_reader.xlsx_worker_failed")));
    worker.onmessageerror = () => finish(() => reject(new Error("document_reader.xlsx_worker_invalid_response")));
    if (signal?.aborted) {
      cancel();
      return;
    }
    const sourceBytes = bytes.slice().buffer;
    try {
      worker.postMessage({ operation: "parse", sourceName: name, sourceBytes }, [sourceBytes]);
    } catch (cause) {
      finish(() => reject(cause));
    }
  });
}

function validSections(value: unknown): value is ReadonlyArray<XlsxReaderSection> {
  if (!Array.isArray(value) || value.length === 0 || value.length > XLSX_READER_MAX_SECTIONS) return false;
  let chars = 0;
  return value.every((section: unknown) => {
    if (section === null || typeof section !== "object" || !("title" in section) || !("text" in section) ||
      typeof section.title !== "string" || section.title.length > 256 || typeof section.text !== "string" || section.text.length > XLSX_READER_MAX_SECTION_CHARS) return false;
    chars += section.text.length;
    return chars <= XLSX_READER_MAX_TEXT_CHARS;
  });
}
