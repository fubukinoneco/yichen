import {
  requireStandardSpreadsheetIoTool as requireHostSpreadsheetIoTool,
  type StandardSpreadsheetIoTool,
} from "../../tools/standard-tools/spreadsheet-io.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  StandardSpreadsheetIoTool
>();

export function requireStandardSpreadsheetIoTool(
  runtime: ComponentAuthorRuntimePort,
): StandardSpreadsheetIoTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const host = requireHostSpreadsheetIoTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const tool: StandardSpreadsheetIoTool = Object.freeze({
    ...host,
    featureSlices: authorization.featureSlices,
    exportXlsx: (request) => {
      assertComponentStandardToolFeature(
        authorization,
        "spreadsheet.export.xlsx",
      );
      return host.exportXlsx(request);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  SpreadsheetColumn,
  SpreadsheetExportRow,
  SpreadsheetExportXlsxRequest,
  SpreadsheetExportXlsxResult,
} from "../../tools/spreadsheet-io/index.js";
export type { StandardSpreadsheetIoTool };
