import { useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import type {
  NotebookCheckpoint,
  NotebookCommitResult,
  NotebookTemplateRecord,
} from "../../../../.tmp/yichen-contracts/index.js";
import { NotebookView } from "../../src/modules/notebook/NotebookView.js";
import { createNotebookFileImportPort } from "../../src/platform/notebook-import.js";
import {
  configureNotebookRuntimePorts,
  getNotebookController,
} from "../../src/modules/notebook/instance-service.js";
import {
  clone,
  defaultPage,
  type NotebookDocument,
} from "../../src/tools/document-core/contracts.js";
import {
  newDocument,
  newLeaf,
  validateDocument,
  encodeNative,
} from "../../src/tools/document-core/document-model.js";
import {
  makeLeafAnchor,
  makeSemantic,
  semanticOf,
} from "../../src/tools/document-core/objects.js";
import {
  createSemanticNode,
  mechanicalRule,
} from "../../src/tools/document-core/semantic-construction.js";
import { editableObjectFields } from "../../src/tools/document-core/object-fields.js";
import { openOriginalDocumentSession } from "../../src/tools/document-capabilities/original-document-session.js";
import { makeInk, inkOf } from "../../src/tools/document-core/ink-object.js";
import {
  rasterInk,
  rasterSemantic,
  type DocumentEditor,
} from "../../src/tools/document-editor/index.js";
import "../../src/design/tokens.css";

// All storage and export effects in this browser-only fixture stay in memory.
const instanceId = "notebook-ui-contract-test";
const page = defaultPage();
const document = {
  ...newDocument("Notebook integration fixture"),
  revision: 1,
};
document.id = "notebook-browser-document";
const paged = newLeaf("Independent notes", "main", "anchor-main", page, {
  references: [],
});
paged.id = "leaf-paged";
paged.content.main = [
  { value: "Independent body. Multiple references never own this content." },
];
const canvas = newLeaf("Field canvas", "main", "anchor-canvas-book", page, {
  kind: "canvas",
  references: [],
});
canvas.id = "leaf-canvas";
const standalone = newLeaf("Unreferenced notes", "main", "unbound", page, {
  references: [],
});
standalone.id = "leaf-standalone";
standalone.content.main = [
  { value: "This body has no references and must remain visible." },
];
const slot = {
  ...createSemanticNode("slot"),
  id: "semantic-slot",
  x: 20,
  y: 30,
  width: 240,
  height: 46,
  text: "Semantic source field",
};
const source = {
  ...createSemanticNode("source"),
  id: "semantic-source",
  x: 20,
  y: 86,
  width: 300,
  height: 24,
  sourceIndices: [0],
};
const semanticNodes = [slot, source];
const semantic = await rasterSemantic(
  makeSemantic({
    id: "semantic-fixture",
    title: "Semantic fixture",
    width: 360,
    children: [{ value: "retained child", bold: true }],
    construction: {
      version: 1,
      width: 360,
      height: 120,
      nodes: semanticNodes,
      rule: mechanicalRule(semanticNodes),
    },
  }),
);
const ink = await rasterInk(
  makeInk({
    id: "ink-fixture",
    width: 360,
    height: 160,
    strokes: [
      {
        id: "pen-source",
        color: "#223344",
        width: 2,
        points: [
          { x: 8, y: 8, pressure: 0.5 },
          { x: 50, y: 18, pressure: 0.7 },
        ],
      },
    ],
    slots: [
      {
        id: "ink-slot",
        label: "Typed ink field",
        text: "Typed handwriting field",
        x: 20,
        y: 48,
        width: 260,
        height: 48,
        fontSize: 16,
        color: "#223344",
      },
    ],
  }),
);
canvas.canvas!.nodes = [
  {
    id: "canvas-semantic",
    x: 40,
    y: 40,
    width: Number(semantic.width),
    height: Number(semantic.height) + 22,
    content: semantic,
  },
  {
    id: "canvas-ink",
    x: 40,
    y: 220,
    width: Number(ink.width),
    height: Number(ink.height) + 22,
    content: ink,
  },
  {
    id: "canvas-text",
    x: 430,
    y: 40,
    width: 260,
    height: 100,
    content: { id: "canvas-text-content", value: "Canvas quick input" },
  },
  {
    id: "canvas-reference",
    x: 430,
    y: 220,
    width: 260,
    height: 70,
    content: makeLeafAnchor(
      paged.id,
      "anchor-from-canvas",
      paged.title,
      "reference-canvas",
    ),
  },
];
paged.references = [
  {
    id: "reference-main",
    sourceFlowId: "main",
    anchor: { kind: "marker", elementId: "anchor-main" },
    createdAt: "2026-10-25T00:00:00Z",
  },
  {
    id: "reference-canvas",
    sourceFlowId: canvas.id,
    anchor: {
      kind: "marker",
      elementId: "anchor-from-canvas",
      nodeId: "canvas-reference",
    },
    createdAt: "2026-10-25T00:00:00Z",
  },
];
canvas.references = [
  {
    id: "reference-canvas-book",
    sourceFlowId: "main",
    anchor: { kind: "marker", elementId: "anchor-canvas-book" },
    createdAt: "2026-10-25T00:00:00Z",
  },
];
document.leaves = [paged, canvas, standalone];
document.content.main = [
  { value: "Notebook integration\n", size: 25, bold: true },
  {
    value: "A shared document, a stable session, and independent leaf books.\n",
  },
  {
    id: "opaque-fixture",
    type: "image",
    value:
      "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    width: 16,
    height: 16,
    extension: {
      kind: "vendor.opaque",
      version: 7,
      payload: { keep: ["exact", 42] },
    },
  },
  { value: "\n" },
  makeLeafAnchor(paged.id, "anchor-main", paged.title, "reference-main"),
  { value: "\n" },
  makeLeafAnchor(
    canvas.id,
    "anchor-canvas-book",
    canvas.title,
    "reference-canvas-book",
  ),
  { value: "\n" },
];
document.pageUnit = {
  version: 1,
  name: "Two-page repeat",
  pages: [
    { header: [], main: [{ value: "First repeat sheet" }], footer: [] },
    { header: [], main: [{ value: "Second repeat sheet" }], footer: [] },
  ],
};
const emptyFixture = new URLSearchParams(location.search).has("empty");
const documents = new Map<string, NotebookDocument>(emptyFixture ? [] : [
  [document.id, validateDocument(document)],
]);
const checkpoints = new Map<string, NotebookCheckpoint>();
const receipts = new Map<string, NotebookCommitResult>();
const templates = new Map<string, NotebookTemplateRecord>();
const exports: {
  name: string;
  bytes: Uint8Array;
  mime: string;
  extension: string;
}[] = [];
let nextCommitGate: Promise<void> | null = null;
let releaseCommit = () => {};
const sourceFixture = { writes: 0, savedText: "Original source fixture" };
const originalSelections = { calls: 0, failure: "" };
let originalSelectionGate: Promise<void> | null = null;
let releaseOriginalSelection = () => {};
const token = {
  owner_person_id: "a".repeat(64),
  workspace_id: "b".repeat(32),
  auth_epoch: "isolated-browser-test",
};
configureNotebookRuntimePorts({
  ...(new URLSearchParams(location.search).has("file-import-fixture") ? { fileImport: createNotebookFileImportPort() } : {}),
  native: {
    async invoke<T>(command: string, payload: unknown): Promise<T> {
      const input = payload as Record<string, unknown>;
      let result: unknown;
      if (command === "notebook.inspect")
        result = {
          scope_token: token,
          store_version: 3,
          max_document_bytes: 32 * 1024 * 1024,
        };
      else if (command === "notebook.list")
        result = {
          documents: [...documents.values()].map((item) => ({ id: item.id, title: item.title, kind: item.kind ?? "paged", revision: item.revision, updated_at: item.updatedAt })),
          next_after_id: null,
        };
      else if (command === "notebook.get")
        result = documents.get(String(input.document_id)) ?? null;
      else if (command === "notebook.templates_list")
        result = [...templates.values()];
      else if (command === "notebook.checkpoint_get")
        result = [...checkpoints.values()].filter(
          (item) => item.instance_id === input.instance_id,
        );
      else if (command === "notebook.checkpoint_put") {
        const previous = checkpoints.get(String(input.draft_id));
        const value: NotebookCheckpoint = {
          instance_id: String(input.instance_id),
          draft_id: String(input.draft_id),
          document_id: String(input.document_id),
          revision: (previous?.revision ?? 0) + 1,
          base_revision: input.base_revision as number | null,
          generation: Number(input.generation),
          document: clone(input.document as NotebookDocument),
          recovery_intent: null,
        };
        checkpoints.set(value.draft_id, value);
        result = value;
      } else if (command === "notebook.commit") {
        const gate = nextCommitGate;
        nextCommitGate = null;
        if (gate) await gate;
        const incoming = input.document as NotebookDocument;
        const actual = documents.get(incoming.id)?.revision ?? null;
        if (actual !== input.expected_revision)
          throw {
            code: "notebook.revision_conflict",
            safeParams: { actual_revision: actual },
          };
        const saved = {
          ...clone(incoming),
          revision: (actual ?? 0) + 1,
          updatedAt: new Date().toISOString(),
        };
        documents.set(saved.id, saved);
        const value: NotebookCommitResult = {
          document: saved,
          receipt: {
            operation_id: String(input.operation_id),
            document_id: saved.id,
            revision: saved.revision,
            updated_at: saved.updatedAt,
          },
        };
        receipts.set(String(input.operation_id), value);
        result = value;
      } else if (command === "notebook.operation_get")
        result = receipts.get(String(input.operation_id)) ?? null;
      else if (command === "notebook.template_commit") {
        const value: NotebookTemplateRecord = {
          id: String(input.template_id),
          revision:
            (templates.get(String(input.template_id))?.revision ?? 0) + 1,
          template: clone(input.template),
        };
        templates.set(value.id, value);
        result = value;
      } else if (command === "notebook.template_delete") {
        templates.delete(String(input.template_id));
        result = null;
      } else throw new Error(`Unexpected fixture command: ${command}`);
      return clone(result) as T;
    },
  },
  source: {
    async invoke<T>(): Promise<T> {
      throw new Error("Source I/O is not enabled in this isolated UI fixture.");
    },
  },
  exportBytes: async (bytes, name, mime, extension) => {
    exports.push({ bytes: bytes.slice(), name, mime, extension });
    return "saved";
  },
  chooseNativeImport: async () => ({
    bytes: new TextEncoder().encode(
      encodeNative(newDocument("Explicit imported fixture")),
    ),
    displayName: "import.ycnote",
  }),
  chooseOriginalSource: async () => {
    originalSelections.calls++;
    await originalSelectionGate;
    if (originalSelections.failure) throw new Error(originalSelections.failure);
    return null;
  },
  releaseOriginalSourceReferences: async () => {},
});
const controller = getNotebookController(instanceId);
const bindingRestores: { generation: number | null; current: boolean | null; readOnly: boolean | null; sourceId: string | null }[] = [];
const bindingLeases: Parameters<typeof controller.restoreCurrentBinding>[0][] = [];
const restoreCurrentBinding = controller.restoreCurrentBinding.bind(controller);
controller.restoreCurrentBinding = (lease) => {
  bindingLeases.push(lease);
  bindingRestores.push({
    generation: lease?.generation ?? null,
    current: lease?.isCurrent() ?? null,
    readOnly: lease?.readOnly ?? null,
    sourceId: controller.getSnapshot().source?.sourceId ?? null,
  });
  restoreCurrentBinding(lease);
};
await controller.ready();
if (!emptyFixture) await controller.select(document.id);
controller.setViewState({ surface: "editor", flowId: "main" });
let setMode: (next: "read" | "quick" | "full") => void = () => undefined;
let transfer: (next: "window" | "full_page") => Promise<void> = async () =>
  undefined;
const frame = () =>
  new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
function Harness() {
  const [presentation, setPresentation] = useState<"read" | "quick" | "full">(
    () => {
      const value = new URLSearchParams(location.search).get("presentation");
      return value === "read" || value === "quick" ? value : "full";
    },
  );
  const [projection, setProjection] = useState<"window" | "full_page">(
    "window",
  );
  const [mounted, setMounted] = useState(true);
  setMode = (next) => flushSync(() => setPresentation(next));
  transfer = async (next) => {
    await controller.prepareHandoff();
    flushSync(() => setMounted(false));
    await frame();
    flushSync(() => {
      setProjection(next);
      setMounted(true);
    });
    await frame();
  };
  return mounted ? (
    <NotebookView
      instanceId={instanceId}
      presentation={presentation}
      projection={projection}
    />
  ) : null;
}
createRoot(globalThis.document.querySelector("#root")!).render(<Harness />);
function editor(): DocumentEditor {
  const state = controller.getViewState<{ flowId: string }>();
  const retained = controller.retainResource<{ instance: DocumentEditor }>(
    `editor:${controller.getSnapshot().documentSessionId}:${state?.flowId || "main"}`,
    () => {
      throw new Error("No mounted editor.");
    },
  );
  return retained.instance;
}
Object.assign(window, {
  notebookUi: {
    controller,
    editor,
    async openSourceFixture() {
      const session = await openOriginalDocumentSession({
        source: {
          sourceId: "notebook-review-source",
          displayName: "review-source.txt",
          baselineId: "review-source-v1",
          writeSupported: true,
        },
        bytes: new TextEncoder().encode(sourceFixture.savedText),
        write: async (bytes) => {
          sourceFixture.writes++;
          sourceFixture.savedText = new TextDecoder().decode(bytes);
          return { baselineId: `review-source-v${sourceFixture.writes + 1}` };
        },
      });
      await controller.setSource({
        kind: "original_file",
        sourceId: "notebook-review-source",
        displayName: "review-source.txt",
      }, session);
    },
    sourceSession: () => controller.getSnapshot().sourceSession,
    sourceFixture,
    originalSelections,
    holdOriginalSelection: () => {
      originalSelectionGate = new Promise<void>(resolve => { releaseOriginalSelection = resolve; });
    },
    releaseOriginalSelection: () => { originalSelectionGate = null; releaseOriginalSelection(); },
    bindingRestores,
    rejectStaleBindingRestore() {
      const lease = bindingLeases.find(value => value && !value.isCurrent());
      if (!lease) throw new Error("No actual superseded UI lease was observed.");
      const before = JSON.stringify({ binding: controller.getSnapshot().currentBinding, view: controller.getViewState() });
      let error = "";
      try { restoreCurrentBinding(lease); }
      catch (cause) { error = cause instanceof Error ? cause.message : String(cause); }
      return { error, unchanged: before === JSON.stringify({ binding: controller.getSnapshot().currentBinding, view: controller.getViewState() }) };
    },
    semanticId: semantic.id,
    inkId: ink.id,
    originalInkStrokes: clone(inkOf(ink)!.strokes),
    holdNextSave: () => {
      nextCommitGate = new Promise<void>((resolve) => {
        releaseCommit = resolve;
      });
    },
    releaseSave: () => releaseCommit(),
    snapshot: () => clone(controller.getSnapshot()),
    viewState: () => controller.getViewState(),
    setPresentation: async (next: "read" | "quick" | "full") => {
      await controller.prepareHandoff();
      setMode(next);
      await frame();
    },
    handoff: (next: "window" | "full_page") => transfer(next),
    exports,
    fields: (nodeId: string) => {
      const node = controller
        .getSnapshot()
        .doc?.leaves.find((leaf) => leaf.id === "leaf-canvas")
        ?.canvas?.nodes.find((item) => item.id === nodeId);
      return node ? editableObjectFields(node.content) : [];
    },
    semantic: () =>
      semanticOf(
        controller
          .getSnapshot()
          .doc?.leaves.find((leaf) => leaf.id === "leaf-canvas")
          ?.canvas?.nodes.find((node) => node.id === "canvas-semantic")
          ?.content,
      ),
    ink: () =>
      inkOf(
        controller
          .getSnapshot()
          .doc?.leaves.find((leaf) => leaf.id === "leaf-canvas")
          ?.canvas?.nodes.find((node) => node.id === "canvas-ink")?.content,
      ),
  },
});
