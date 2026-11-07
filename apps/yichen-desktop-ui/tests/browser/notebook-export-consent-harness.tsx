import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { NativeExportPanel } from "../../src/modules/notebook/native-export-dialog.js";
import { Modal } from "../../src/modules/notebook/ui-controls.js";
import "../../src/design/tokens.css";
import "../../src/modules/notebook/notebook.css";
import "../../src/modules/notebook/calibration.css";
import type { NotebookDocument } from "../../src/tools/document-core/contracts.js";
import {
  newDocument,
  newLeaf,
} from "../../src/tools/document-core/document-model.js";
import { exporterFixture } from "./notebook-export-consent-exporter.js";

function freeze(value: unknown): void {
  if (!value || typeof value !== "object") return;
  for (const child of Object.values(value)) freeze(child);
  Object.freeze(value);
}

function fixture(): NotebookDocument {
  const document = newDocument("Export consent fixture");
  document.id = "consent-document";
  document.revision = 1;
  document.content.main = [{ value: "Main content stays authoritative." }];
  for (const id of ["leaf-a", "leaf-b"]) {
    const leaf = newLeaf(id, "main", `anchor-${id}`, document.page, {
      references: [],
    });
    leaf.id = id;
    leaf.content.main = [{ value: `Independent ${id} content.` }];
    document.leaves.push(leaf);
  }
  freeze(document);
  return document;
}

const container = document.getElementById("root");
if (!container) throw new Error("fixture.root_missing");
const root = createRoot(container);
let currentDocument = fixture();
let flowId = "main";
let generation = 0;
let closeCount = 0;
let saveOutcome: "saved" | "cancelled" = "saved";
let pdfReadFailure = false;
let pdfUnavailable = false;
let pdfCaptures = 0;
const saves: { text: string; name: string; mime: string; extension: string }[] =
  [];
const snapshots: { document: NotebookDocument; json: string }[] = [];

function rememberDocument() {
  snapshots.push({
    document: currentDocument,
    json: JSON.stringify(currentDocument),
  });
}

const onSaveBytes = async (
  bytes: Uint8Array,
  name: string,
  mime: string,
  extension: string,
) => {
  if (saveOutcome === "cancelled") return "cancelled" as const;
  saves.push({ text: new TextDecoder().decode(bytes), name, mime, extension });
  return "saved" as const;
};
const onClose = () => {
  closeCount++;
};
const trackOperation = async (task: () => Promise<void>) => {
  await task();
};

function render() {
  flushSync(() =>
    root.render(
      <div className="notebook-view"><Modal title="导出文档副本" onClose={onClose}>
      <NativeExportPanel
        key={generation}
        document={currentDocument}
        flowId={flowId}
        onSaveBytes={onSaveBytes}
        onClose={onClose}
        trackOperation={trackOperation}
        pdfUnavailableReason={pdfUnavailable ? "画布内容尚不支持分页 PDF，请另存原生文档。" : undefined}
        readPdfPages={async (document, expectedFlowId) => {
          pdfCaptures++;
          if (pdfReadFailure || document !== currentDocument || flowId !== expectedFlowId) throw new Error("fixture.pdf_capture_changed");
          return [{ pngBytes: new Uint8Array([1]), widthPoints: 595, heightPoints: 842 }];
        }}
      />
      </Modal></div>,
    ),
  );
}

const api = {
  reset() {
    exporterFixture.reset();
    saves.length = 0;
    snapshots.length = 0;
    closeCount = 0;
    saveOutcome = "saved"; pdfReadFailure = false; pdfUnavailable = false; pdfCaptures = 0;
    currentDocument = fixture();
    flowId = "main";
    generation++;
    rememberDocument();
    render();
  },
  setFlow(value: "main" | "leaf-a" | "leaf-b") {
    flowId = value;
    render();
  },
  replaceDocumentSnapshot() {
    currentDocument = {
      ...currentDocument,
      revision: currentDocument.revision + 1,
    };
    freeze(currentDocument);
    rememberDocument();
    render();
  },
  setAdditionalLoss: exporterFixture.setAdditionalLoss,
  setSaveOutcome(value: "saved" | "cancelled") { saveOutcome = value; },
  setPdfReadFailure(value: boolean) { pdfReadFailure = value; },
  setPdfUnavailable(value: boolean) { pdfUnavailable = value; render(); },
  snapshot() {
    return {
      calls: exporterFixture.calls(),
      pdfCalls: exporterFixture.pdfCalls(), pdfCaptures,
      saves: saves.map((save) => ({ ...save })),
      closeCount,
      flowId,
      documentsUnchanged: snapshots.every(
        (entry) => JSON.stringify(entry.document) === entry.json,
      ),
    };
  },
};

declare global {
  interface Window {
    notebookExportConsent: typeof api;
  }
}

window.notebookExportConsent = api;
api.reset();
