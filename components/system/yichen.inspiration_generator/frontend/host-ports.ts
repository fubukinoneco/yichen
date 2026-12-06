import type { ReactNode } from "react";
import type {
  ComponentLlmWorkbenchTool,
  ComponentWorkbenchAssetBinding,
  ComponentWorkbenchTaskGetResponse,
  ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSummary,
  ComponentWorkbenchTerminalReport,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ComponentStandardFilePickerTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/system-file-picker.js";
import type { InspirationGeneratorController } from "./controller.js";
import type {
  InspirationInstanceStatePort,
  TemplateDefinition,
} from "./model.js";
import type {
  BatchPromptRequest,
  SingleRowPromptRequest,
} from "./prompt-builder.js";

export type WorkbenchTaskPort = Pick<
  ComponentLlmWorkbenchTool,
  | "taskSubmit"
  | "taskGet"
  | "taskCancel"
  | "terminalReportPull"
  | "terminalReportAck"
>;
export type WorkbenchTaskRef = Readonly<{ execution_ref: string }>;
export type WorkbenchTaskSnapshot = ComponentWorkbenchTaskSummary;
export type WorkbenchTaskGetResult = ComponentWorkbenchTaskGetResponse;
export type WorkbenchTaskRequest = ComponentWorkbenchTaskSubmitRequest;
export type WorkbenchTerminalReport = ComponentWorkbenchTerminalReport;

export type WorkbenchPromptRequest =
  | BatchPromptRequest
  | SingleRowPromptRequest;

export interface SaveAsRequest {
  suggestedName: string;
  mimeType: string;
  extension: "txt" | "xlsx";
  bytes: Uint8Array;
  destination?: "resource_data" | "user_selected";
}

export interface SpreadsheetColumn {
  key: string;
  label: string;
}

export interface ExportRow {
  cells: string[];
}

export interface ExportXlsxRequest {
  sheetName: string;
  columns: SpreadsheetColumn[];
  rows: ExportRow[];
}

export type SaveAsResult =
  | { status: "saved"; displayName: string }
  | { status: "cancelled" }
  | { status: "failed"; code: string };

export interface PromptImageAttachment {
  binding: ComponentWorkbenchAssetBinding;
  previewBytes: Uint8Array | null;
}

export function releasePromptImagePreviews(
  _images: readonly PromptImageAttachment[],
): void {
  void _images;
}

export interface ComponentExportPort {
  createXlsx(request: ExportXlsxRequest): Promise<Uint8Array>;
  saveAs(request: SaveAsRequest): Promise<SaveAsResult>;
}

export interface ComponentHostPorts {
  workbench: WorkbenchTaskPort;
  ImagePreview: ComponentStandardFilePickerTool["ImagePreview"];
  exporter: ComponentExportPort;
  createRequestId(): string;
  selectPromptImages(): Promise<PromptImageAttachment[]>;
  wait(delayMs: number): Promise<void>;
  notify(
    message: string,
    level?: "info" | "success" | "warning" | "error",
  ): void;
}

export interface InspirationGeneratorProps {
  host: ComponentHostPorts;
  initialTemplate?: TemplateDefinition;
  controller?: InspirationGeneratorController;
  statePort?: InspirationInstanceStatePort;
  requireProjectionCurrent?: (() => Promise<string>) | undefined;
  taskRecovery?: ReactNode;
}

export const EXPORT_LIMIT_BYTES = 33_554_432;
