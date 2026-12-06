import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  COMPONENT_AUTHOR_TIMEOUT_MAX_MS,
  cancelComponentTimeout,
  createComponentRequestId,
  scheduleComponentTimeout,
} from "../src/components/component-author-host-services.js";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import {
  bindComponentStandardToolRequirements,
  type ComponentStandardToolRequirement,
  requireComponentStandardToolAuthorization,
} from "../src/components/component-standard-tool-authority.js";
import { authorizeComponentMediaPlayerHandle } from "../src/components/component-standard-tool-media-player-handle.js";
import { authorizeComponentTextEditorHandle } from "../src/components/component-standard-tool-text-editor-handle.js";
import { requireStandardAnnotationStoreTool } from "../src/components/component-standard-tools/annotation-store.js";
import { requireStandardCollectionTool } from "../src/components/component-standard-tools/collection.js";
import { requireStandardDocumentIoTool } from "../src/components/component-standard-tools/document-io.js";
import { requireStandardDocumentReaderTool } from "../src/components/component-standard-tools/document-reader.js";
import { requireStandardMediaPlayerTool } from "../src/components/component-standard-tools/media-player.js";
import { requireStandardFeedbackTool } from "../src/components/component-standard-tools/operation-feedback.js";
import { requireStandardSpreadsheetIoTool } from "../src/components/component-standard-tools/spreadsheet-io.js";
import { requireStandardFilePickerTool } from "../src/components/component-standard-tools/system-file-picker.js";
import { requireStandardTextEditorTool } from "../src/components/component-standard-tools/text-editor.js";
import { requireStandardTimedTextTool } from "../src/components/component-standard-tools/timed-text.js";
import {
  DOCUMENT_READER_MAX_SESSIONS,
  DocumentReaderError,
} from "../src/tools/document-reader/index.js";
import type { MediaPlayerHandle } from "../src/tools/media-player/index.js";
import type { TextEditorHandle } from "../src/tools/text-editor/index.js";
import { newDocument } from "../src/tools/document-core/document-model.js";

const readerRoot = resolve(process.cwd(), "components/system/yichen.research_reader");

test("author standard-tool API exposes the complete confirmation port", () => {
  const feedback = requireStandardFeedbackTool(
    boundRuntime([
      requirement("yichen.operation_feedback", ["feedback.confirmation"]),
    ]),
  );

  assert.equal(feedback.packageId, "yichen.operation_feedback");
  assert.equal(feedback.kind, "feedback_renderers");
  assert.equal(typeof feedback.confirmation, "function");
});

test("author host scheduler bounds and cancels component timers", async () => {
  assert.throws(
    () => scheduleComponentTimeout(() => undefined, -1),
    /component\.author_timeout_invalid/u,
  );
  assert.throws(
    () =>
      scheduleComponentTimeout(
        () => undefined,
        COMPONENT_AUTHOR_TIMEOUT_MAX_MS + 1,
      ),
    /component\.author_timeout_invalid/u,
  );
  let called = false;
  const cancelled = scheduleComponentTimeout(() => {
    called = true;
  }, 0);
  cancelComponentTimeout(cancelled);
  await new Promise((resolvePromise) =>
    globalThis.setTimeout(resolvePromise, 5),
  );
  assert.equal(called, false);
});

test("author host request ids are opaque UUIDs", () => {
  const first = createComponentRequestId();
  const second = createComponentRequestId();

  assert.match(
    first,
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
  );
  assert.notEqual(first, second);
});

test("author standard-tool API exposes the catalogued collection port", () => {
  const collection = requireStandardCollectionTool(
    boundRuntime([requirement("yichen.collection", ["collection.list"])]),
  );

  assert.equal(collection.packageId, "yichen.collection");
  assert.equal(collection.kind, "collection_renderer");
  assert.equal(typeof collection.renderer, "function");
});

test("author standard-tool API exposes the bounded media player port", () => {
  const featureSlices = [
    "media.audio",
    "media.events",
    "media.lifecycle",
    "media.playback",
    "media.seek",
    "media.source.bytes",
    "media.volume",
  ];
  const mediaPlayer = requireStandardMediaPlayerTool(
    boundRuntime([requirement("yichen.media_player", featureSlices)]),
  );

  assert.equal(mediaPlayer.packageId, "yichen.media_player");
  assert.equal(mediaPlayer.kind, "media_player");
  assert.equal(typeof mediaPlayer.create, "function");
  assert.deepEqual(mediaPlayer.featureSlices, featureSlices);
});

test("media player facade rejects undeclared network source slices", () => {
  const mediaPlayer = requireStandardMediaPlayerTool(
    boundRuntime([
      requirement("yichen.media_player", [
        "media.source.reference",
        "media.video",
      ]),
    ]),
  );
  assert.throws(
    () =>
      mediaPlayer.openNetworkReference({
        component_id: "yichen.test_component",
        instance_id: "test-1",
        provider_id: "bilibili",
        provider_ref: "stream-01",
        kind: "video",
        display_name: "demo.mp4",
        mime_type: "video/mp4",
      }),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("author tool helpers reject unbound runtimes and undeclared packages", () => {
  const unbound = {
    componentId: "yichen.test_component",
    instanceId: "unbound",
  } as ComponentAuthorRuntimePort;
  assert.throws(
    () => requireStandardFilePickerTool(unbound),
    /component\.standard_tool_runtime_unbound/u,
  );

  const runtime = boundRuntime([
    requirement("yichen.system_file_picker", ["file_picker.files"]),
  ]);
  assert.throws(
    () => requireStandardDocumentIoTool(runtime),
    /component\.standard_tool_package_not_authorized/u,
  );
});

test("file picker checks mode, multiplicity, reads, and saves before dispatch", () => {
  const picker = requireStandardFilePickerTool(
    boundRuntime([
      requirement("yichen.system_file_picker", ["file_picker.files"]),
    ]),
  );
  const request = {
    request_id: "request-1",
    mode: "directories" as const,
    multiple: false,
    recursive: false,
    title: null,
    filters: [],
    purpose: "yichen.test.pick",
  };
  assert.throws(
    () => picker.select(request),
    /component\.standard_tool_feature_not_authorized/u,
  );
  assert.throws(
    () => picker.readFile("opaque-reference"),
    /component\.standard_tool_feature_not_authorized/u,
  );
  assert.throws(
    () =>
      picker.saveFile({
        suggested_name: "test.txt",
        format: "plain_text",
        mime_type: "text/plain",
        bytes: [1],
      }),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("document, collection, feedback, and media facades reject undeclared slices", () => {
  const documentIo = requireStandardDocumentIoTool(
    boundRuntime([requirement("yichen.document_io", ["document.import"])]),
  );
  assert.throws(
    () => (documentIo.exportDocument as unknown as () => unknown)(),
    /component\.standard_tool_feature_not_authorized/u,
  );

  const collection = requireStandardCollectionTool(
    boundRuntime([requirement("yichen.collection", ["collection.list"])]),
  );
  assert.throws(
    () =>
      collection.changeQuery(collection.createQuery(), {
        sorts: [],
      }),
    /component\.standard_tool_feature_not_authorized/u,
  );

  const feedback = requireStandardFeedbackTool(
    boundRuntime([
      requirement("yichen.operation_feedback", ["feedback.empty"]),
    ]),
  );
  assert.throws(
    () => (feedback.confirmation as unknown as () => unknown)(),
    /component\.standard_tool_feature_not_authorized/u,
  );

  const media = requireStandardMediaPlayerTool(
    boundRuntime([requirement("yichen.media_player", ["media.lifecycle"])]),
  );
  assert.throws(
    () => media.create(),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("document IO guards every export entry and does not share grants between callers", async () => {
  const importOnly = requireStandardDocumentIoTool(
    boundRuntime([requirement("yichen.document_io", ["document.import"])]),
  );
  const exportOnly = requireStandardDocumentIoTool(
    boundRuntime([requirement("yichen.document_io", ["document.export"])]),
  );
  for (const name of [
    "exportDocument", "exportTextDocument", "exportDocx",
    "exportNativeDocument", "inspectNativeExport",
    "exportPdfPages",
  ] as const) {
    assert.throws(
      () => (importOnly[name] as unknown as () => unknown)(),
      /component\.standard_tool_feature_not_authorized/u,
      name,
    );
  }
  for (const name of ["importBytes", "importFile"] as const) {
    assert.throws(
      () => (exportOnly[name] as unknown as () => unknown)(),
      /component\.standard_tool_feature_not_authorized/u,
      name,
    );
  }
  const document = newDocument("Shared document", {
    header: [], main: [{ id: "text-a", value: "Shared text" }], footer: [],
  });
  const original = structuredClone(document);
  assert.equal(exportOnly.inspectNativeExport(document, "plain_text").available, true);
  const text = await exportOnly.exportNativeDocument(document, "plain_text");
  assert.equal(new TextDecoder().decode(text.bytes), "Shared text");
  const docx = await exportOnly.exportDocx(document.content, document.page, document.title);
  assert.deepEqual(new Uint8Array(await docx.blob.arrayBuffer()).slice(0, 4), Uint8Array.of(80, 75, 3, 4));
  assert.deepEqual(document, original);
  assert.throws(
    () => importOnly.inspectNativeExport(document, "plain_text"),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("reader facade binds every session operation to its declared slice", async () => {
  const reader = requireStandardDocumentReaderTool(
    boundRuntime([
      requirement("yichen.document_reader", [
        "reader.lifecycle",
        "reader.open",
      ]),
    ]),
  );
  const session = await reader.open({
    operation: "open",
    source_bytes: new TextEncoder().encode("bounded document"),
    source_name: "reader.txt",
    mime_type: null,
  });
  assert.throws(
    () => session.read({ version: 1, kind: "section", index: 0 }),
    /component\.standard_tool_feature_not_authorized/u,
  );
  assert.throws(
    () => session.search("document"),
    /component\.standard_tool_feature_not_authorized/u,
  );
  await session.dispose();
  const protocol = reader.createProtocol();
  const malformed = await protocol.execute(null as never);
  assert.equal(malformed.status, "failed");
  assert.equal(
    (malformed.result as { code?: unknown }).code,
    "invalid_document",
  );
  await protocol.dispose();
});

test("reader facade shares one bounded session budget across direct and protocol opens", async () => {
  const reader = requireStandardDocumentReaderTool(
    boundRuntime([
      requirement("yichen.document_reader", [
        "reader.lifecycle",
        "reader.open",
        "reader.render",
        "reader.search",
      ]),
    ]),
  );
  const input = (index: number) => ({
    operation: "open" as const,
    source_bytes: new TextEncoder().encode(`document ${index}`),
    source_name: `reader-${index}.txt`,
    mime_type: null,
  });
  const directOpenings = Array.from(
    { length: DOCUMENT_READER_MAX_SESSIONS - 1 },
    (_, index) => reader.open(input(index)),
  );
  const protocol = reader.createProtocol();
  const protocolOpening = protocol.execute(input(100));

  await assert.rejects(
    reader.open(input(101)),
    (error: unknown) =>
      error instanceof DocumentReaderError && error.code === "capacity_reached",
  );
  const [directSessions, opened] = await Promise.all([
    Promise.all(directOpenings),
    protocolOpening,
  ]);
  assert.equal(opened.status, "opened");
  assert.ok(opened.session_id !== null);
  const protocolOverflow = await protocol.execute(input(103));
  assert.equal(protocolOverflow.status, "failed");
  assert.equal(
    (protocolOverflow.result as { code?: unknown }).code,
    "capacity_reached",
  );

  const closed = await protocol.execute({
    operation: "close",
    session_id: opened.session_id,
  });
  assert.equal(closed.status, "closed");
  const replacement = await reader.open(input(102));

  await replacement.dispose();
  await Promise.all(directSessions.map((session) => session.dispose()));
  await protocol.dispose();
});

test("timed-text and annotation facades cannot exceed their runtime grants", () => {
  const timed = requireStandardTimedTextTool(
    boundRuntime([requirement("yichen.timed_text", ["timed_text.parse"])]),
  );
  const parsed = timed.parse({
    bytes: new TextEncoder().encode("[00:01.00]Ready"),
    source_name: "ready.lrc",
    format: null,
  });
  assert.equal(parsed.cues[0]?.text, "Ready");

  const annotations = requireStandardAnnotationStoreTool(
    boundRuntime([
      requirement("yichen.annotation_store", ["annotation.records"]),
    ]),
  );
  assert.throws(
    () =>
      annotations.upsert({
        mutationId: "mutation-01",
        expectedRevision: 0,
        recordId: "note-01",
        recordType: "note",
        anchor: { version: 1, kind: "section", index: 0 },
        body: "blocked",
      }),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("spreadsheet facade exports bytes only with its declared slice", async () => {
  const spreadsheet = requireStandardSpreadsheetIoTool(
    boundRuntime([
      requirement("yichen.spreadsheet_io", ["spreadsheet.export.xlsx"]),
    ]),
  );
  const { bytes } = await spreadsheet.exportXlsx({
    sheetName: "Sheet",
    columns: [{ key: "value", label: "Value" }],
    rows: [{ cells: ["saved later by the file picker"] }],
  });
  assert.deepEqual([...bytes.subarray(0, 2)], [0x50, 0x4b]);
});

test("text and collection renderer configuration cannot exceed their grants", () => {
  const text = requireStandardTextEditorTool(
    boundRuntime([requirement("yichen.text_editor", ["text.plain"])]),
  );
  assert.throws(
    () =>
      renderToStaticMarkup(
        createElement(text.renderer, {
          configuration: {
            contract_version: 2,
            editor_id: "slice-test",
            format: "plain_text",
            read_only: false,
            enabled_features: ["selection"],
            max_content_bytes: 1_024,
          },
          initialContent: {
            format: "plain_text",
            text: "",
            rich_document: null,
          },
          label: "Slice test",
          onContentChange: () => undefined,
        }),
      ),
    /component\.standard_tool_feature_not_authorized/u,
  );

  const collection = requireStandardCollectionTool(
    boundRuntime([requirement("yichen.collection", ["collection.list"])]),
  );
  assert.throws(
    () =>
      renderToStaticMarkup(
        createElement(collection.renderer, {
          definition: {
            view_id: "slice-test",
            kind: "table",
            fields: [],
            selectable: false,
            multi_select: false,
          },
          query: collection.createQuery(),
          result: {
            query_id: "slice-test",
            view_id: "slice-test",
            revision: 1,
            parent_id: null,
            page: {
              protocol_version: { major: 1, minor: 0 },
              items: [],
              next_cursor: null,
            },
          },
          capabilities: {
            search: false,
            filter: false,
            sort: false,
            multiSelect: false,
          },
          selectedItemIds: [],
          onQuery: () => undefined,
          onSelectionChange: () => undefined,
        }),
      ),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("full text editor facade checks text.plain before creating a buffer", () => {
  const text = requireStandardTextEditorTool(
    boundRuntime([requirement("yichen.text_editor", ["text.rich"])]),
  );
  assert.throws(
    () =>
      text.createBuffer({
        editorId: "unauthorized-plain-buffer",
        maxContentBytes: 1_024,
      }),
    /component\.standard_tool_feature_not_authorized/u,
  );
});

test("legacy component text facade cannot reach host document factory or new source session controls",()=>{
  const text=requireStandardTextEditorTool(boundRuntime([requirement("yichen.text_editor",["text.plain"])]));
  assert.equal("createDocumentEditor" in text,false);
  const buffer=text.createBuffer({editorId:"legacy-component-buffer",initialText:"source",maxContentBytes:1024});
  assert.deepEqual(Object.keys(buffer).sort(),["getSnapshot","replaceText"]);
  assert.equal(buffer.replaceText("updated").content.text,"updated");
});

test("text editor formula renderer is granted by text.document without exposing the host factory", () => {
  const plain = requireStandardTextEditorTool(
    boundRuntime([requirement("yichen.text_editor", ["text.plain"])]),
  );
  assert.throws(
    () => plain.renderFormula("x^2"),
    /component\.standard_tool_feature_not_authorized/u,
  );

  const document = requireStandardTextEditorTool(
    boundRuntime([requirement("yichen.text_editor", ["text.document"])]),
  );
  assert.equal("createDocumentEditor" in document, false);
  const math = renderToStaticMarkup(document.renderFormula("x^2", true));
  assert.match(math, /<math[^>]*display="block"/u);
  assert.match(math, /<msup>/u);
});

test("text editor HTML handle methods reject before reaching the host handle", () => {
  const runtime = boundRuntime([
    requirement("yichen.text_editor", ["text.plain"]),
  ]);
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    "yichen.text_editor",
    ["text.plain", "text.rich", "text.selection"],
  );
  let htmlReads = 0;
  let htmlWrites = 0;
  const content = {
    format: "plain_text" as const,
    text: "",
    rich_document: null,
  };
  const hostHandle: TextEditorHandle = {
    focus: () => undefined,
    getContent: () => content,
    getHtml: () => {
      htmlReads += 1;
      return "<p>not reached</p>";
    },
    getSelection: () => null,
    getSnapshot: () => content,
    insertText: () => undefined,
    replaceContent: () => undefined,
    replaceDocument: () => undefined,
    replaceDocumentFromHtml: () => {
      htmlWrites += 1;
    },
    replaceSelection: () => undefined,
  };
  const facade = authorizeComponentTextEditorHandle(
    { current: hostHandle },
    authorization,
    {
      contract_version: 2,
      editor_id: "slice-test",
      format: "plain_text",
      read_only: false,
      enabled_features: [],
      max_content_bytes: 1_024,
    },
  );

  assert.throws(
    () => facade.getHtml(),
    /component\.standard_tool_feature_not_authorized/u,
  );
  assert.throws(
    () => facade.replaceDocumentFromHtml("<p>blocked</p>"),
    /component\.standard_tool_feature_not_authorized/u,
  );
  assert.equal(htmlReads, 0);
  assert.equal(htmlWrites, 0);
});

test("media handle methods reject before reaching undeclared side effects", () => {
  const runtime = boundRuntime([
    requirement("yichen.media_player", ["media.audio", "media.lifecycle"]),
  ]);
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    "yichen.media_player",
    [
      "media.audio",
      "media.events",
      "media.lifecycle",
      "media.playback",
      "media.seek",
      "media.source.bytes",
      "media.volume",
    ],
  );
  let sideEffects = 0;
  const hostHandle: MediaPlayerHandle = {
    currentTime: 0,
    duration: null,
    ended: false,
    error: null,
    load: async () => {
      sideEffects += 1;
    },
    play: async () => {
      sideEffects += 1;
    },
    pause: () => {
      sideEffects += 1;
    },
    seek: () => {
      sideEffects += 1;
    },
    setVolume: () => {
      sideEffects += 1;
    },
    setMuted: () => {
      sideEffects += 1;
    },
    snapshot: () => ({
      status: "idle",
      currentTime: 0,
      duration: null,
      volume: 1,
      muted: false,
      ended: false,
      error: null,
    }),
    subscribe: () => () => undefined,
    dispose: () => {
      sideEffects += 1;
    },
  };
  const facade = authorizeComponentMediaPlayerHandle(hostHandle, authorization);

  for (const operation of [
    () => facade.play(),
    () => facade.pause(),
    () => facade.seek(1),
    () => facade.setVolume(0.5),
    () => facade.setMuted(true),
    () => facade.snapshot(),
    () =>
      facade.load({
        kind: "bytes",
        bytes: new Uint8Array([1]),
        mimeType: "audio/mpeg",
      }),
  ]) {
    assert.throws(
      operation,
      /component\.standard_tool_feature_not_authorized/u,
    );
  }
  assert.equal(sideEffects, 0);
  facade.dispose();
  assert.equal(sideEffects, 1);
});

function requirement(
  packageId: string,
  featureSlices: ReadonlyArray<string>,
): ComponentStandardToolRequirement {
  return { packageId, featureSlices };
}

let runtimeSequence = 0;

function boundRuntime(
  requirements: ReadonlyArray<ComponentStandardToolRequirement>,
): ComponentAuthorRuntimePort {
  runtimeSequence += 1;
  const runtime = {
    componentId: "yichen.test_component",
    instanceId: `test-${runtimeSequence}`,
  } as ComponentAuthorRuntimePort;
  return bindComponentStandardToolRequirements(
    runtime,
    runtime.componentId,
    requirements,
  );
}

test("research reader stays independent of the optional feedback tool", () => {
  const manifest = JSON.parse(
    readFileSync(resolve(readerRoot, "component.json"), "utf8"),
  ) as {
    content: {
      surfaces: Array<{ tool_feature_slices: string[] }>;
      tool_requirements: Array<{ package_id: string }>;
    };
  };
  assert.equal(
    manifest.content.tool_requirements.some(
      (requirement) => requirement.package_id === "yichen.operation_feedback",
    ),
    false,
  );
  assert.equal(
    manifest.content.surfaces.some((surface) =>
      surface.tool_feature_slices.some((slice) =>
        slice.startsWith("feedback."),
      ),
    ),
    false,
  );

  for (const source of [
    "frontend/index.tsx",
    "frontend/controller.ts",
    "frontend/view.tsx",
  ]) {
    const contents = readFileSync(resolve(readerRoot, source), "utf8");
    assert.doesNotMatch(
      contents,
      /requireStandardFeedbackTool|yichen\.operation_feedback/u,
    );
  }
});
