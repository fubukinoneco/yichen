import type { ElementData, FlowData, NotebookDocument } from "../document-core/contracts.js";
import { controlElements, elementText } from "../document-core/objects.js";
import { surfaceOf } from "../document-core/leaf-annotations.js";
import { validateDocument } from "../document-core/document-model.js";
import { exportDocx } from "./native-document-export.js";
import { DocumentIoError } from "./document-io.js";

export type NativeExportFormat = "docx" | "plain_text" | "markdown" | "html";
export type NativeExportLoss = Readonly<{
  objectId: string;
  field: string;
  disposition: "converted" | "removed";
  reason: string;
}>;
export type NativeExportPlan = Readonly<{
  format: NativeExportFormat;
  flowId: string;
  available: boolean;
  reason: string | null;
  losses: ReadonlyArray<NativeExportLoss>;
  summary: Readonly<{ convertedFields: number; removedFields: number; affectedObjects: number }>;
}>;
export type NativeDocumentExportResult = Readonly<{
  bytes: Uint8Array;
  mimeType: string;
  fileExtension: "docx" | "txt" | "md" | "html";
  lossReport: NativeExportPlan;
}>;

const docxFields = new Set(["value", "type", "bold", "italic", "strikeout", "underline", "color", "font", "size", "highlight", "level", "rowFlex", "rowMargin", "listType", "listStyle", "listId", "listLevel", "width", "height", "imgDisplay", "url", "checkbox", "colgroup", "borderType", "borderColor", "valueList", "trList", "control", "hide"]);
const standardElements = new Set(["text", "image", "latex", "table", "list", "hyperlink", "pageBreak", "separator", "tab", "checkbox", "superscript", "subscript"]);

export function inspectNativeExport(document: NotebookDocument, format: NativeExportFormat, flowId = "main"): NativeExportPlan {
  validateExportFormat(format);
  return inspectValidatedNativeExport(validateDocument(document), format, flowId);
}

function inspectValidatedNativeExport(document: NotebookDocument, format: NativeExportFormat, flowId: string): NativeExportPlan {
  const surface = surfaceOf(document, flowId);
  if (surface === undefined) return report(format, flowId, [], "surface_unavailable");
  if (surface.kind === "canvas" && format !== "plain_text") return report(format, flowId, [], "canvas_export_layout_undefined");
  const losses: NativeExportLoss[] = [];
  const add = (objectId: string, field: string, disposition: NativeExportLoss["disposition"], reason: string) => losses.push({ objectId, field, disposition, reason });
  const removeFields = (value: unknown, path: string, objectId: string, reason: string): void => {
    if (value !== null && typeof value === "object" && Object.keys(value).length) {
      for (const [key, child] of Object.entries(value)) removeFields(child, `${path}.${key}`, objectId, reason);
    } else add(objectId, path, "removed", reason);
  };
  const walk = (elements: ElementData[], path: string) => {
    elements.forEach((element, index) => {
      const location = `${path}[${index}]`;
      const objectId = element.id ?? location;
      const controlled = controlElements(element);
      if (element.hide || (element.control as { hide?: boolean } | undefined)?.hide) {
        removeFields(element, location, objectId, "hidden_content_omitted");
        return;
      }
      const supported = format === "docx" ? docxFields : new Set(["value", "type", "valueList", "trList", "control", "hide"]);
      for (const [key, value] of Object.entries(element)) {
        if (key === "extension") removeFields(value, `${location}.extension`, objectId, "native_payload_not_supported");
        else if (!supported.has(key)) removeFields(value, `${location}.${key}`, objectId, "field_not_mapped");
      }
      if (controlled !== undefined) {
        add(objectId, `${location}.control`, "converted", "control_flattened_to_visible_value");
        walk(controlled, `${location}.control.value`);
        const control = element.control as Record<string, unknown>;
        for (const [key, value] of Object.entries(control)) if (key !== "value" && !(format === "docx" && docxFields.has(key))) removeFields(value, `${location}.control.${key}`, objectId, "control_behavior_not_supported");
      } else if (element.type === "image" || element.type === "latex") {
        if (format === "plain_text" || format === "markdown" || format === "html") {
          add(objectId, `${location}.value`, "converted", "image_replaced_by_deterministic_text_fallback");
          if (!elementText([element])) add(objectId, `${location}.value`, "removed", "image_has_no_text_fallback_no_ocr_assumed");
        } else if (!/^data:image\/(?:png|jpe?g|gif|bmp);base64,/iu.test(element.value)) {
          add(objectId, `${location}.value`, "converted", "image_requires_verified_rasterization_or_text_fallback");
        }
      } else if (element.type && !standardElements.has(element.type)) add(objectId, `${location}.type`, "converted", "element_reduced_to_text");
      if (typeof element.url === "string" && !/^(?:https?:|mailto:)/iu.test(element.url)) add(objectId, `${location}.url`, "removed", "unsupported_link_target_label_only");
      if (format === "docx" && typeof element.imgDisplay === "string" && !["inline", "block"].includes(element.imgDisplay)) add(objectId, `${location}.imgDisplay`, "converted", "floating_image_reduced_to_block");
      if (format === "docx" && Array.isArray(element.colgroup)) element.colgroup.forEach((column: Record<string, unknown>, columnIndex: number) => {
        for (const [key, value] of Object.entries(column)) if (key !== "width") removeFields(value, `${location}.colgroup[${columnIndex}].${key}`, objectId, "column_field_not_mapped");
      });
      if (Array.isArray(element.valueList)) walk(element.valueList as ElementData[], `${location}.valueList`);
      if (Array.isArray(element.trList)) {
        const rows = element.trList as Array<Record<string, unknown> & { tdList: Array<Record<string, unknown> & { value: ElementData[] }> }>;
        rows.forEach((row, ri) => {
          for (const [key, value] of Object.entries(row)) if (key !== "tdList" && !(format === "docx" && ["height", "minHeight", "pagingRepeat"].includes(key))) removeFields(value, `${location}.trList[${ri}].${key}`, objectId, "table_field_not_mapped");
          row.tdList.forEach((cell, ci) => {
            const cellPath = `${location}.trList[${ri}].tdList[${ci}]`;
            for (const [key, value] of Object.entries(cell)) if (key !== "value" && !(format === "docx" && ["colspan", "rowspan", "backgroundColor", "verticalAlign"].includes(key))) removeFields(value, `${cellPath}.${key}`, objectId, "table_field_not_mapped");
            walk(cell.value, `${cellPath}.value`);
          });
        });
        if (format !== "docx") add(objectId, `${location}.trList`, "converted", "table_linearized_to_text_rows");
      }
    });
  };
  if (surface.kind === "canvas") {
    for (const [index, node] of (surface.canvas?.nodes ?? []).entries()) {
      for (const key of ["x", "y", "width", "height"] as const) add(node.id, `canvas.nodes[${index}].${key}`, "removed", "canvas_geometry_not_in_text");
      walk([node.content], `canvas.nodes[${index}].content`);
    }
  } else {
    for (const zone of ["header", "main", "footer"] as const) {
      if (format !== "docx" && zone !== "main" && surface.content[zone].length) removeFields(surface.content[zone], `content.${zone}`, surface.id, "header_footer_not_in_text_body");
      else walk(surface.content[zone], `content.${zone}`);
    }
    if (format !== "docx") removeFields(surface.page, "page", surface.id, "page_geometry_not_supported");
  }
  if ("templateStamp" in surface && surface.templateStamp !== undefined) removeFields(surface.templateStamp, "templateStamp", surface.id, "template_source_not_supported");
  if (surface.pageUnit !== undefined) removeFields(surface.pageUnit, "pageUnit", surface.id, "reusable_page_master_not_supported");
  for (const [key, value] of Object.entries(surface)) {
    if (["content", "page", "leaves", "notes", "templateStamp", "pageUnit", "canvas", "kind"].includes(key)) continue;
    if (key === "title" && format === "docx") continue;
    if (key === "references" || key === "parentFlowId" || key === "anchorElementId" || key === "anchor") removeFields(value, key, surface.id, "cross_surface_graph_not_supported");
    else removeFields(value, key, surface.id, "native_metadata_not_in_export");
  }
  if (flowId !== "main") {
    const leaf = document.leaves.find((candidate) => candidate.id === flowId);
    if (leaf?.references) removeFields(leaf.references, "references", leaf.id, "cross_surface_graph_not_supported");
  }
  for (const [index, note] of (document.notes ?? []).entries()) if (note.flowId === flowId) removeFields(note, `notes[${index}]`, note.id, "native_note_not_external_comment");
  return report(format, flowId, losses);
}

/** Export a detached copy. Neither conversion nor loss accounting mutates the authoritative document. */
export async function exportNativeDocument(document: NotebookDocument, format: NativeExportFormat, options: Readonly<{ flowId?: string }> = {}): Promise<NativeDocumentExportResult> {
  validateExportFormat(format);
  const copy = validateDocument(document);
  const flowId = options.flowId ?? "main";
  const plan = inspectValidatedNativeExport(copy, format, flowId);
  if (!plan.available) throw new Error(`document.export.${plan.reason}`);
  const surface = surfaceOf(copy, flowId)!;
  if (format === "docx") {
    const exported = await exportDocx(surface.content, surface.page, surface.title);
    return { bytes: new Uint8Array(await exported.blob.arrayBuffer()), mimeType: "application/vnd.openxmlformats-officedocument.wordprocessingml.document", fileExtension: "docx", lossReport: report(format, flowId, [...plan.losses, ...(exported.losses ?? [])]) };
  }
  const text = surface.kind === "canvas" ? (surface.canvas?.nodes ?? []).map((node) => visibleText([node.content])).join("\n") : visibleText(surface.content.main);
  const output = format === "html" ? `<!doctype html>\n<meta charset="utf-8">\n<title>${escapeHtml(surface.title)}</title>\n<pre>${escapeHtml(text)}</pre>`
    : format === "markdown" ? escapeMarkdown(text) : text;
  return {
    bytes: new TextEncoder().encode(output), mimeType: format === "html" ? "text/html;charset=utf-8" : format === "markdown" ? "text/markdown;charset=utf-8" : "text/plain;charset=utf-8",
    fileExtension: format === "html" ? "html" : format === "markdown" ? "md" : "txt", lossReport: plan,
  };
}

function report(format: NativeExportFormat, flowId: string, losses: ReadonlyArray<NativeExportLoss>, reason: string | null = null): NativeExportPlan {
  const unique = [...new Map(losses.map((loss) => [`${loss.objectId}:${loss.field}:${loss.disposition}:${loss.reason}`, loss])).values()];
  return Object.freeze({ format, flowId, available: reason === null, reason, losses: Object.freeze(unique), summary: Object.freeze({ convertedFields: unique.filter((loss) => loss.disposition === "converted").length, removedFields: unique.filter((loss) => loss.disposition === "removed").length, affectedObjects: new Set(unique.map((loss) => loss.objectId)).size }) });
}

function escapeHtml(text: string): string { return text.replace(/[&<>"']/gu, (character) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[character]!); }
function escapeMarkdown(text: string): string { return text.replace(/[\\`*_{}[\]()#+.!>|~-]/gu, "\\$&"); }

function validateExportFormat(format: NativeExportFormat): void {
  if (!["docx", "plain_text", "markdown", "html"].includes(format)) throw new DocumentIoError("unsupported_format", "This native export format has no implemented mapping.", { recoverable: true });
}

function visibleText(elements: ElementData[]): string {
  return elements.map((element) => {
    if (element.hide || (element.control as { hide?: boolean } | undefined)?.hide) return "";
    const controlled = controlElements(element);
    if (controlled !== undefined) return visibleText(controlled);
    if (Array.isArray(element.trList)) return (element.trList as Array<{ tdList: Array<{ value: ElementData[] }> }>).map((row) => row.tdList.map((cell) => visibleText(cell.value)).join("\t")).join("\n");
    if (Array.isArray(element.valueList) && element.extension === undefined) return visibleText(element.valueList as ElementData[]);
    return elementText([element]);
  }).join("");
}
