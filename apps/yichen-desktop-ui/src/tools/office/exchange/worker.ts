import type {
  NativeDeckDocument,
  NativeWorkbookDocument,
  OfficeLossConsent,
} from "../contracts/index.js";
import {
  OFFICE_SOURCE_DETECTION_MAX_BYTES,
  OfficeExchangeError,
} from "./common.js";
import { importDocxRawCore } from "./docx-core.js";
import { exportPptxCore, importPptxCore } from "./pptx.js";
import { exportXlsxCore, importXlsxCore } from "./xlsx.js";

type ImportAction = "import-xlsx" | "import-pptx" | "import-docx";
export type ConversionRequest =
  | {
      id: string;
      action: "detect";
      name: string;
      mimeType?: string;
      bytes: Uint8Array;
    }
  | {
      [A in ImportAction]: {
        id: string;
        action: A;
        name: string;
        bytes: Uint8Array;
      };
    }[ImportAction]
  | {
      id: string;
      action: "export-xlsx";
      document: NativeWorkbookDocument;
      consent?: OfficeLossConsent;
    }
  | {
      id: string;
      action: "export-pptx";
      document: NativeDeckDocument;
      consent?: OfficeLossConsent;
    };
const worker = globalThis as unknown as {
  onmessage: ((event: MessageEvent<ConversionRequest>) => void) | null;
  postMessage(value: unknown): void;
};
worker.onmessage = async (event) => {
  const request = event.data;
  try {
    if (
      request.action === "detect" &&
      request.bytes.byteLength > OFFICE_SOURCE_DETECTION_MAX_BYTES
    )
      throw new OfficeExchangeError(
        "limit_exceeded",
        "Source detection input exceeds 64 MiB.",
      );
    const progress = {
      onProgress: (phase: "package-inspected") =>
        worker.postMessage({ id: request.id, phase }),
    };
    const result =
      request.action === "detect"
        ? await detectDocumentFormat({
            name: request.name,
            bytes: request.bytes,
            ...(request.mimeType ? { mimeType: request.mimeType } : {}),
            zipUseWebWorkers: false,
          })
        : request.action === "import-docx"
          ? await importDocxRawCore(request.name, request.bytes, progress)
          : request.action === "import-pptx"
            ? await importPptxCore(request.name, request.bytes, progress)
            : request.action === "import-xlsx"
              ? await importXlsxCore(request.name, request.bytes, progress)
              : request.action === "export-pptx"
                ? await exportPptxCore(
                    request.document,
                    request.consent ? { consent: request.consent } : {},
                  )
                : await exportXlsxCore(
                    request.document,
                    request.consent ? { consent: request.consent } : {},
                  );
    if (request.action === "detect") progress.onProgress("package-inspected");
    worker.postMessage({ id: request.id, ok: true, result });
  } catch (cause) {
    worker.postMessage({
      id: request.id,
      ok: false,
      code: cause instanceof OfficeExchangeError ? cause.code : "invalid_file",
      message: cause instanceof Error ? cause.message : String(cause),
      losses: cause instanceof OfficeExchangeError ? cause.losses : [],
    });
  }
};

import { detectDocumentFormat } from "../../document-capabilities/document-capabilities.js";
