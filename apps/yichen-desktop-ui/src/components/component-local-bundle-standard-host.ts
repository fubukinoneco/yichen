import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import { requireStandardFilePickerTool } from "./component-standard-tools/system-file-picker.js";
import { requireStandardAnnotationStoreTool } from "./component-standard-tools/annotation-store.js";
import { requireStandardVideoTool } from "./component-standard-tools/video.js";
import { requireStandardMusicTool } from "./component-standard-tools/music.js";
import { requireStandardDocumentIoTool } from "./component-standard-tools/document-io.js";
import { requireStandardDocumentReaderTool } from "./component-standard-tools/document-reader.js";
import { requireComponentStandardToolAuthorization } from "./component-standard-tool-authority.js";
import { createLocalComponentStandardFileHost } from "./component-local-bundle-standard-file-host.js";
import { createLocalComponentStandardPdfHost } from "./component-local-bundle-standard-pdf-host.js";
import { createLocalComponentStandardPptxHost } from "./component-local-bundle-standard-pptx-host.js";
import { createLocalComponentStandardTaskImageHost } from "./component-local-bundle-standard-task-image-host.js";
import { createLocalComponentStandardReaderHost } from "./component-local-bundle-standard-reader-host.js";
import { TEXT_EDITOR_FRONTEND_FEATURE_SLICES, TEXT_EDITOR_FRONTEND_PACKAGE_ID, TEXT_EDITOR_FRONTEND_TOOL_IDS } from "../tools/standard-tools/text-editor-metadata.js";
import type { AnnotationAnchor, AnnotationObjectScope } from "../tools/annotation-store/index.js";
import type { MediaSourceOpenResult } from "../../../../.tmp/yichen-contracts/index.js";

const FILE_FEATURES = ["file_picker.directories", "file_picker.enumerate", "file_picker.files", "file_picker.files_and_directories",
  "file_picker.multiple", "file_picker.prepare_asset_reference", "file_picker.read_bytes", "file_picker.recursive",
  "file_picker.release", "file_picker.renew", "file_picker.save_destination", "file_picker.save_resource_data"];
const ANNOTATION_FEATURES = ["annotation.cas", "annotation.records"];
const DOCUMENT_FEATURES = ["document.export", "document.import"];
const READER_FEATURES = ["reader.lifecycle", "reader.open", "reader.render", "reader.search"];
const SPREADSHEET_FEATURES = ["spreadsheet.export.xlsx"];
const FEEDBACK_FEATURES = ["feedback.confirmation", "feedback.empty", "feedback.error", "feedback.form_validation", "feedback.task_progress"];
const TEXT_COMPONENT_FEATURES = ["text.code_block", "text.document", "text.document.deck", "text.document.exchange",
  "text.inline_code", "text.link", "text.list", "text.markdown", "text.media.audio", "text.media.gif", "text.media.image",
  "text.media.video", "text.plain", "text.presentation", "text.read_only", "text.rich", "text.selection", "text.table", "text.undo_redo"];
const VIDEO_FEATURES = ["video.danmaku.fetch", "video.danmaku.overlay", "video.danmaku.parse", "video.file_picker", "video.playback",
  "video.source.local", "video.source.network", "video.subtitle.overlay", "video.subtitle.parse"];
const MUSIC_FEATURES = ["music.file_picker", "music.lyrics.parse", "music.lyrics.sync", "music.playback", "music.source.local", "music.source.network"];
const mediaMethods = new Set(["localMediaOpen", "localMediaRelease", "localMediaFingerprint"]);
const annotationMethods = new Set(["annotationList", "annotationUpsert", "annotationDelete"]);
const fail = (code = "component.port_request_invalid") => Object.assign(new Error(code), { code });
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail();
}
const ref = (value: unknown): value is string => typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/u.test(value);

/** Main-window assembly only. No author-selected identity, native invoke or filesystem path. */
export function createLocalComponentBundleStandardHost(ports: Readonly<{
  runtime: ComponentAuthorRuntimePort;
  isCurrent: () => boolean;
  mediaProtocolAvailable?: boolean;
  notify?: (event: unknown) => void;
  tools?: Readonly<{
    file?: typeof requireStandardFilePickerTool;
    annotation?: typeof requireStandardAnnotationStoreTool;
    video?: typeof requireStandardVideoTool;
    music?: typeof requireStandardMusicTool;
    documentIo?: typeof requireStandardDocumentIoTool;
    documentReader?: typeof requireStandardDocumentReaderTool;
  }>;
}>) {
  const runtime = ports.runtime;
  const file = () => (ports.tools?.file ?? requireStandardFilePickerTool)(runtime);
  const annotations = (object: AnnotationObjectScope) => (ports.tools?.annotation ?? requireStandardAnnotationStoreTool)(runtime, object);
  const video = () => (ports.tools?.video ?? requireStandardVideoTool)(runtime);
  const music = () => (ports.tools?.music ?? requireStandardMusicTool)(runtime);
  let retired = false;
  const current = () => { if (retired || !ports.isCurrent()) throw fail("component.port_retired"); };
  const files = createLocalComponentStandardFileHost({ file, isCurrent: () => !retired && ports.isCurrent() });
  const pdf = createLocalComponentStandardPdfHost({ documentIo: () => (ports.tools?.documentIo ?? requireStandardDocumentIoTool)(runtime),
    isCurrent: () => !retired && ports.isCurrent() });
  const pptx = createLocalComponentStandardPptxHost({ runtime, isCurrent: () => !retired && ports.isCurrent() });
  const images = createLocalComponentStandardTaskImageHost({ runtime, isCurrent: () => !retired && ports.isCurrent() });
  const reader = createLocalComponentStandardReaderHost({
    reader: () => (ports.tools?.documentReader ?? requireStandardDocumentReaderTool)(runtime),
    ownerKey: `${runtime.componentId}/${runtime.instanceId}`,
    createSource: files.createReaderByteSource, ...(ports.notify === undefined ? {} : { notify: ports.notify }),
    isCurrent: () => !retired && ports.isCurrent(),
  });
  const sources = new Map<string, { kind: "audio" | "video"; result: MediaSourceOpenResult }>();
  const has = (packageId: string, features: readonly string[], slice: string) => {
    try { return requireComponentStandardToolAuthorization(runtime, packageId, features).hasFeatureSlice(slice); }
    catch { return false; }
  };
  const fileHas = (slice: string) => has("yichen.system_file_picker", FILE_FEATURES, slice);
  const annotationHas = (slice: string) => has("yichen.annotation_store", ANNOTATION_FEATURES, slice);
  const authorizeMedia = (kind: "video" | "audio") => {
    const prefix = kind === "video" ? "video" : "music";
    if (!has(`yichen.${prefix}`, kind === "video" ? VIDEO_FEATURES : MUSIC_FEATURES, `${prefix}.playback`)
      || !has(`yichen.${prefix}`, kind === "video" ? VIDEO_FEATURES : MUSIC_FEATURES, `${prefix}.source.local`))
      throw fail("component.standard_tool_feature_not_authorized");
  };
  const supportedToolIds = [
    ...([["file_picker.enumerate", "enumerate"], ["file_picker.prepare_asset_reference", "prepare_asset_reference"],
      ["file_picker.read_bytes", "read"], ["file_picker.release", "release"], ["file_picker.renew", "renew"],
      ["file_picker.save_destination", "save_destination"], ["file_picker.save_resource_data", "save_resource_data"]] as const)
      .filter(([slice]) => fileHas(slice)).map(([, operation]) => `yichen.system_file_picker.${operation}`),
    ...(["file_picker.files", "file_picker.directories", "file_picker.files_and_directories"].some(fileHas) ? ["yichen.system_file_picker.select"] : []),
    ...(annotationHas("annotation.records") ? ["yichen.annotation_store.list"] : []),
    ...(annotationHas("annotation.records") && annotationHas("annotation.cas") ? ["yichen.annotation_store.upsert", "yichen.annotation_store.delete"] : []),
    ...(DOCUMENT_FEATURES.some(slice => has("yichen.document_io", DOCUMENT_FEATURES, slice)) ? ["yichen.document_io.convert"] : []),
    ...(READER_FEATURES.some(slice => has("yichen.document_reader", READER_FEATURES, slice)) ? ["yichen.document_reader.session"] : []),
    ...(has("yichen.spreadsheet_io", SPREADSHEET_FEATURES, "spreadsheet.export.xlsx") ? ["yichen.spreadsheet_io.export_xlsx"] : []),
    ...["confirmation", "form_validation", "task_progress"].filter(operation =>
      has("yichen.operation_feedback", FEEDBACK_FEATURES, `feedback.${operation}`)).map(operation => `yichen.operation_feedback.${operation}`),
    ...(TEXT_COMPONENT_FEATURES.some(slice => has(TEXT_EDITOR_FRONTEND_PACKAGE_ID, TEXT_EDITOR_FRONTEND_FEATURE_SLICES, slice))
      ? TEXT_EDITOR_FRONTEND_TOOL_IDS : []),
  ];
  return Object.freeze({
    supportedToolIds: Object.freeze(supportedToolIds),
    supportsFeature: (packageId: string, slice: string): boolean => {
      if (packageId === "yichen.system_file_picker") return FILE_FEATURES.includes(slice);
      if (packageId === "yichen.annotation_store") return ANNOTATION_FEATURES.includes(slice);
      if (packageId === "yichen.document_io") return DOCUMENT_FEATURES.includes(slice);
      if (packageId === "yichen.document_reader") return READER_FEATURES.includes(slice);
      if (packageId === "yichen.spreadsheet_io") return SPREADSHEET_FEATURES.includes(slice);
      if (packageId === "yichen.operation_feedback") return FEEDBACK_FEATURES.includes(slice);
      if (packageId === TEXT_EDITOR_FRONTEND_PACKAGE_ID) return TEXT_COMPONENT_FEATURES.includes(slice);
      // Raw media playback has no unrestricted main-window protocol fallback.
      return ports.mediaProtocolAvailable === true && ((packageId === "yichen.video" && ["video.playback", "video.source.local"].includes(slice))
        || (packageId === "yichen.music" && ["music.playback", "music.source.local"].includes(slice)));
    },
    handles: (method: string) => files.handles(method) || pdf.handles(method) || pptx.handles(method) || images.handles(method) || reader.handles(method) || annotationMethods.has(method) || mediaMethods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      current();
      if (files.handles(method)) return files.dispatch(method, input);
      if (pdf.handles(method)) return pdf.dispatch(method, input);
      if (pptx.handles(method)) return pptx.dispatch(method, input);
      if (images.handles(method)) return images.dispatch(method, input);
      if (reader.handles(method)) return reader.dispatch(method, input);
      if (annotationMethods.has(method)) {
        exact(input, ["object", "input"]);
        exact(input.object, ["kind", "sha256"]);
        if (!["reader_document_sha256", "video_content_sha256"].includes(input.object.kind as string)
          || typeof input.object.sha256 !== "string" || !/^[0-9a-f]{64}$/u.test(input.object.sha256)) throw fail();
        const store = annotations(input.object as unknown as AnnotationObjectScope);
        if (method === "annotationList") {
          exact(input.input, ["cursor", "limit", "include_deleted"]);
          return store.list({ cursor: input.input.cursor as string | null, limit: input.input.limit as number,
            includeDeleted: input.input.include_deleted as boolean });
        }
        if (method === "annotationDelete") {
          exact(input.input, ["mutation_id", "expected_revision", "record_id"]);
          return store.deleteRecord({ mutationId: input.input.mutation_id as string, expectedRevision: input.input.expected_revision as number,
            recordId: input.input.record_id as string });
        }
        exact(input.input, ["mutation_id", "expected_revision", "record_id", "record_type", "anchor", "body"]);
        exact(input.input.anchor, ["version", "kind", "index"]);
        return store.upsert({ mutationId: input.input.mutation_id as string, expectedRevision: input.input.expected_revision as number,
          recordId: input.input.record_id as string, recordType: input.input.record_type as "note" | "bookmark",
          anchor: input.input.anchor as unknown as AnnotationAnchor, body: input.input.body as string });
      }
      if (!mediaMethods.has(method) || ports.mediaProtocolAvailable !== true) throw fail("component.tool_unsupported");
      exact(input, method === "localMediaOpen" ? ["component_id", "instance_id", "reference_id", "kind", "display_name", "mime_type"]
        : ["component_id", "instance_id", "source_id"]);
      if (input.component_id !== runtime.componentId || input.instance_id !== runtime.instanceId) throw fail("component.port_scope_invalid");
      if (method === "localMediaOpen") {
        if (!ref(input.reference_id) || !["audio", "video"].includes(input.kind as string) || typeof input.display_name !== "string"
          || typeof input.mime_type !== "string") throw fail();
        if (sources.size >= 128) throw fail("component.local_bundle.media_source_capacity");
        const kind = input.kind as "audio" | "video";
        authorizeMedia(kind);
        const result = await (kind === "video" ? video() : music()).openLocalReference({ component_id: runtime.componentId,
          instance_id: runtime.instanceId, reference_id: input.reference_id,
          display_name: input.display_name, mime_type: input.mime_type });
        sources.set(result.source_id, { kind, result: Object.freeze({ ...result }) });
        current(); return result;
      }
      if (!ref(input.source_id)) throw fail();
      const source = sources.get(input.source_id);
      if (!source) throw fail("media_source.reference_scope_mismatch");
      authorizeMedia(source.kind);
      if (method === "localMediaFingerprint") {
        const fingerprint = source.result.content_fingerprint;
        if (!fingerprint || !/^[0-9a-f]{64}$/u.test(fingerprint)) throw fail("media_source.fingerprint_unavailable");
        return { source_id: input.source_id, content_fingerprint: fingerprint };
      }
      const result = await (source.kind === "video" ? video() : music()).releaseReference({ component_id: runtime.componentId,
        instance_id: runtime.instanceId, source_id: input.source_id });
      if (result.released) sources.delete(input.source_id);
      current(); return result;
    },
    retire: async () => { retired = true; await Promise.all([files.retire(), pdf.retire(), pptx.retire(), images.retire(), reader.retire()]); sources.clear(); },
  });
}
