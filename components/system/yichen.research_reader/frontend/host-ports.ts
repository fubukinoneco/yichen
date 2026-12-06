import type { ComponentAuthorRuntimePort } from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import {
  createComponentRequestId,
  scheduleComponentTimeout,
  cancelComponentTimeout,
} from "../../../../apps/yichen-desktop-ui/src/components/component-host-api.js";
import { requireStandardFilePickerTool, type ComponentStandardFilePickerTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/system-file-picker.js";
import { requireStandardLlmWorkbenchTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import { requireComponentTaskImageReader } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/task-image.js";
import type { TaskImageReader, DeliveredReadingImage, DeliveredReadingImages } from "./delivered-images.js";
import { requireStandardDocumentReaderTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
import { collectUserDataDocumentOperationGarbage, componentUserDataDocumentRelativePath, createComponentUserDataDocumentStore, userDataDocumentSha256, withComponentUserDataDocumentOperation,
  type UserDataDocumentOperationPort, type UserDataDocumentStore } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.js";

import { MAX_PACKAGE_BYTES } from "./limits.js";
import type { SourceReadingControl } from "./source-reader.js";
import { prepareReadingTaskSource } from "./source-input.js";
import { requireStandardTextEditorTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/text-editor.js";
import { createCoursewareDeck } from "./courseware-export.js";
import type { ReadingProjection } from "./domain/types.js";

export interface SavedReadingPackage { relativePath: string; sha256: string }
export interface ReaderDocumentHost {
  store(namespace: string): UserDataDocumentStore;
  digest(bytes: Uint8Array): Promise<string>;
  relativePath(namespace: string): Promise<string>;
  collect(operation: UserDataDocumentStore): ReturnType<typeof collectUserDataDocumentOperationGarbage>;
  withGrantedPort<T>(namespace: string, port: UserDataDocumentOperationPort, work: (operation: UserDataDocumentStore) => Promise<T>): Promise<T>;
}

export async function saveReadingPackage(picker: Pick<ComponentStandardFilePickerTool, "saveResourceFile">, text: string): Promise<SavedReadingPackage | null> {
  const bytes = new TextEncoder().encode(text);
  if (bytes.byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.export.too_large");
  const result = await picker.saveResourceFile({ suggested_name: "reading-session.json", format: "json", mime_type: "application/json", bytes: Array.from(bytes) });
  if (result.file.status === "cancelled") return null;
  if (result.file.status !== "saved") throw new Error("reader.export.failed");
  if (result.file.size_bytes !== bytes.byteLength || !result.relative_path || !/^[0-9a-f]{64}$/u.test(result.sha256)) throw new Error("reader.export.invalid_receipt");
  return { relativePath: result.relative_path, sha256: result.sha256 };
}

export function createReaderHostPorts(runtime: ComponentAuthorRuntimePort) {
  const picker = requireStandardFilePickerTool(runtime);
  const workbench = requireStandardLlmWorkbenchTool(runtime);
  const reader = requireStandardDocumentReaderTool(runtime);
  const store = createComponentUserDataDocumentStore(runtime, "reading-session-v1");
  const documents: ReaderDocumentHost = Object.freeze({
    store: (namespace: string) => createComponentUserDataDocumentStore(runtime, namespace),
    digest: userDataDocumentSha256,
    relativePath: (namespace: string) => componentUserDataDocumentRelativePath(runtime, namespace),
    collect: collectUserDataDocumentOperationGarbage,
    withGrantedPort: <T>(namespace: string, port: UserDataDocumentOperationPort, work: (operation: UserDataDocumentStore) => Promise<T>) => withComponentUserDataDocumentOperation(runtime, namespace, port, work),
  });
  return Object.freeze({
    workbench,
    store,
    documents,
    requestId: createComponentRequestId,
    schedule: scheduleComponentTimeout,
    cancel: cancelComponentTimeout,
    prepareSource: (control: SourceReadingControl) => prepareReadingTaskSource(picker, reader, control, createComponentRequestId),
    async openPackage(): Promise<string | null> {
      const result = await picker.select({
        request_id: createComponentRequestId(), mode: "files", multiple: false,
        recursive: false, title: "导入阅读包或存档",
        filters: [{ name: "阅读包与存档", extensions: ["json"] }],
        purpose: "research_reader.package.import",
      });
      if (result.status === "cancelled") return null;
      const refs = result.items.map((item) => item.item_ref);
      try {
        if (result.items.length !== 1) throw new Error("reader.import.select_one");
        const item = result.items[0]!;
        if (item.size_bytes != null && item.size_bytes > MAX_PACKAGE_BYTES) {
          throw new Error("reader.import.too_large");
        }
        const bytes = await picker.readFile(item.item_ref, { maxBytes: MAX_PACKAGE_BYTES });
        if (bytes.byteLength > MAX_PACKAGE_BYTES) throw new Error("reader.import.too_large");
        return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      } finally {
        if (refs.length > 0) await picker.releaseReferences(refs);
      }
    },
    savePackage: (text: string) => saveReadingPackage(picker, text),
    renderFormula: (source: string, displayMode?: boolean) => requireStandardTextEditorTool(runtime).renderFormula(source, displayMode),
    renderImage: (source: string, alt: string, className?: string) => requireStandardTextEditorTool(runtime).renderImage(source, alt, className),
    readTaskImage: (request: Parameters<TaskImageReader>[0]) => requireComponentTaskImageReader(runtime)(request),
    async saveTaskImage(image: DeliveredReadingImage): Promise<void> {
      const bytes = Array.from(atob(image.dataBase64), value => value.charCodeAt(0));
      const result = await picker.saveResourceFile({ suggested_name: `reading-chart-${image.sha256.slice(0, 12)}.png`, format: "png", mime_type: "image/png", bytes });
      if (result.file.status !== "cancelled" && result.file.status !== "saved") throw new Error("reader.image.save_failed");
    },
    async saveCourseware(projection: ReadingProjection, images: DeliveredReadingImages = {}): Promise<SavedReadingPackage | null> {
      const office = requireStandardTextEditorTool(runtime);
      const deck = createCoursewareDeck(await office.loadOfficeDeck(), projection, images);
      const exported = await (await office.loadOfficeExchange()).exportPptx(deck);
      const result = await picker.saveResourceFile({ suggested_name: "reading-courseware.pptx", format: "pptx", mime_type: exported.mime, bytes: Array.from(exported.bytes) });
      if (result.file.status === "cancelled") return null;
      if (result.file.status !== "saved" || !result.relative_path || !result.sha256) throw new Error("reader.export.failed");
      return { relativePath: result.relative_path, sha256: result.sha256 };
    },
  });
}

export type ReaderHostPorts = Omit<ReturnType<typeof createReaderHostPorts>, "documents" | "saveCourseware" | "renderFormula" | "renderImage" | "readTaskImage" | "saveTaskImage"> & { documents?: ReaderDocumentHost; saveCourseware?: ReturnType<typeof createReaderHostPorts>["saveCourseware"]; renderFormula?: ReturnType<typeof createReaderHostPorts>["renderFormula"]; renderImage?: ReturnType<typeof createReaderHostPorts>["renderImage"]; readTaskImage?: TaskImageReader; saveTaskImage?: ReturnType<typeof createReaderHostPorts>["saveTaskImage"] };
