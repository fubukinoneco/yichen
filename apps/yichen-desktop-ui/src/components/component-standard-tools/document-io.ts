import {
  requireStandardDocumentIoTool as requireHostDocumentIoTool,
  type StandardDocumentIoTool,
} from "../../tools/standard-tools/document-io.js";
import { exportComponentPdfPages } from "../../tools/document-io/pdf-page-export.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardDocumentIoTool
>();

export function requireStandardDocumentIoTool(
  runtime: ComponentAuthorRuntimePort,
): StandardDocumentIoTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const hostTool = requireHostDocumentIoTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    hostTool.packageId,
    hostTool.featureSlices,
  );
  const componentScope = Object.freeze({
    component_id: runtime.componentId,
    instance_id: runtime.instanceId,
  });
  const requireImport = () =>
    assertComponentStandardToolFeature(authorization, "document.import");
  const requireExport = () =>
    assertComponentStandardToolFeature(authorization, "document.export");
  const tool: StandardDocumentIoTool = Object.freeze({
    kind: hostTool.kind,
    packageId: hostTool.packageId,
    toolIds: hostTool.toolIds,
    version: hostTool.version,
    featureSlices: authorization.featureSlices,
    importBytes: (...args) => {
      requireImport();
      return hostTool.importBytes(...args);
    },
    importFile: (...args) => {
      requireImport();
      return hostTool.importFile(...args);
    },
    exportDocument: (...args) => {
      requireExport();
      return hostTool.exportDocument(...args);
    },
    exportTextDocument: (...args) => {
      requireExport();
      return hostTool.exportTextDocument(...args);
    },
    exportDocx: (...args) => {
      requireExport();
      return hostTool.exportDocx(...args);
    },
    exportNativeDocument: (...args) => {
      requireExport();
      return hostTool.exportNativeDocument(...args);
    },
    exportPdfPages: (pages, options) => {
      requireExport();
      return exportComponentPdfPages(pages, componentScope, options);
    },
    inspectNativeExport: (...args) => {
      requireExport();
      return hostTool.inspectNativeExport(...args);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  DocumentExportFormat,
  DocumentExportResult,
  DocumentFidelity,
  DocumentImportInput,
  DocumentIoErrorCode,
  DocumentIoOptions,
  DocumentIoWarning,
  DocumentPdfExportOptions,
  DocumentPdfExportResult,
  DocumentPdfPageInput,
  DocumentSourceFormat,
  DocumentTextExportFormat,
  SafeRichDocument,
} from "../../tools/document-io/index.js";
export type { StandardDocumentIoTool };
