import type { ComponentAuthorRuntimePort } from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import {
  createComponentRequestId,
  publishNotification,
  scheduleComponentTimeout,
} from "../../../../apps/yichen-desktop-ui/src/components/component-host-api.js";
import { requireStandardLlmWorkbenchTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import { requireStandardSpreadsheetIoTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/spreadsheet-io.js";
import { requireStandardFilePickerTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/system-file-picker.js";
import type {
  ComponentHostPorts,
  ExportXlsxRequest,
  PromptImageAttachment,
  SaveAsRequest,
  SaveAsResult,
} from "./host-ports.js";
import { releasePromptImagePreviews } from "./host-ports.js";

const MAX_PROMPT_IMAGES_PER_SELECTION = 8;
const MAX_PROMPT_IMAGE_PREVIEW_BYTES = 20 * 1024 * 1024;
const IMAGE_EXTENSIONS = ["png", "jpg", "jpeg", "webp", "gif"] as const;

async function saveAs(
  filePicker: ReturnType<typeof requireStandardFilePickerTool>,
  request: SaveAsRequest,
): Promise<SaveAsResult> {
  const payload = {
    suggested_name: request.suggestedName,
    format: request.extension,
    mime_type: request.mimeType,
    bytes: Array.from(request.bytes),
  };
  if (request.destination !== "user_selected") {
    const result = await filePicker.saveResourceFile(payload);
    if (result.file.status !== "saved") return { status: "failed", code: "write_failed" };
    return { status: "saved", displayName: result.relative_path };
  }
  const result = await filePicker.saveFile(payload);
  if (result.status === "saved") {
    return {
      status: "saved",
      displayName: result.display_name ?? request.suggestedName,
    };
  }
  if (result.status === "cancelled") return { status: "cancelled" };
  return { status: "failed", code: result.failure ?? "write_failed" };
}

async function selectPromptImages(
  filePicker: ReturnType<typeof requireStandardFilePickerTool>,
): Promise<PromptImageAttachment[]> {
  const selection = await filePicker.select({
    request_id: createComponentRequestId(),
    mode: "files",
    multiple: true,
    recursive: false,
    title: "选择提示词图片",
    filters: [{ name: "图片", extensions: [...IMAGE_EXTENSIONS] }],
    purpose: "为灵感生成字段解释或额外提示词插入图片",
  });
  if (selection.status === "cancelled") return [];
  const references = selection.items.map((item) => item.item_ref);
  const attachments: PromptImageAttachment[] = [];
  try {
    if (selection.items.length > MAX_PROMPT_IMAGES_PER_SELECTION) {
      throw new Error(
        `一次最多选择 ${MAX_PROMPT_IMAGES_PER_SELECTION} 张提示词图片。`,
      );
    }
    for (const item of selection.items) {
      const binding = await filePicker.prepareAssetReference(
        createComponentRequestId(),
        item.item_ref,
      );
      let previewBytes: Uint8Array | null = null;
      try {
        const bytes = await filePicker.readFile(item.item_ref, {
          maxBytes: MAX_PROMPT_IMAGE_PREVIEW_BYTES,
        });
        previewBytes = Uint8Array.from(bytes);
      } catch {
        // Preview bytes are optional and never enter the persisted template or request.
      }
      attachments.push({
        binding,
        previewBytes,
      });
    }
  } catch (error) {
    releasePromptImagePreviews(attachments);
    if (references.length) {
      try {
        await filePicker.releaseReferences(references);
      } catch {
        // The original preparation failure remains authoritative.
      }
    }
    throw error;
  }
  if (references.length) {
    try {
      await filePicker.releaseReferences(references);
    } catch (error) {
      releasePromptImagePreviews(attachments);
      throw error;
    }
  }
  return attachments;
}

export function createComponentHostPorts(
  runtime: ComponentAuthorRuntimePort,
): ComponentHostPorts {
  const filePicker = requireStandardFilePickerTool(runtime);
  const workbench = requireStandardLlmWorkbenchTool(runtime);
  const spreadsheet = requireStandardSpreadsheetIoTool(runtime);
  return Object.freeze({
    workbench,
    ImagePreview: filePicker.ImagePreview,
    createRequestId: createComponentRequestId,
    exporter: Object.freeze({
      createXlsx: async (request: ExportXlsxRequest) =>
        (await spreadsheet.exportXlsx(request)).bytes,
      saveAs: (request: SaveAsRequest) => saveAs(filePicker, request),
    }),
    selectPromptImages: () => selectPromptImages(filePicker),
    wait: (delayMs: number) =>
      new Promise<void>((resolve) => {
        scheduleComponentTimeout(() => resolve(), delayMs);
      }),
    notify: (
      message: string,
      level: "info" | "success" | "warning" | "error" = "info",
    ) => {
      publishNotification({ source: "灵感生成组件", message, level });
    },
  });
}
