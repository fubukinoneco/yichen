import type { DesignFile } from "../../../platform/interactive-design-runtime.js";
import { saveSystemFile } from "../../../tools/system-file-picker.js";
import { copyError } from "./design-export-errors.js";
import { type DesignMaterialReader, readCopyMaterials } from "./design-export-material.js";

export { designCopyFailure } from "./design-export-errors.js";
export type { DesignMaterialReader } from "./design-export-material.js";

export type DesignCopyFormat = "html" | "md" | "docx" | "pptx";

const mime: Record<DesignCopyFormat, string> = {
  html: "text/html", md: "text/markdown",
  docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  pptx: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
};
const maxSaveBytes = 32 * 1024 * 1024; // SystemSaveFileRequest bound.

function suggestedName(title: string, format: DesignCopyFormat): string {
  const name = Array.from(title.replace(/[<>:"/\\|?*\p{Cc}]/gu, "_").trim())
    .slice(0, 55).join("").replace(/[. ]+$/u, "") || "设计文档";
  // The picker rejects Windows device stems even when they have an extension.
  const reserved = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/iu.test(name);
  return `${reserved ? "_" : ""}${name} - 副本.${format}`;
}

const sourceHeading = (title: string) => title.replace(/\s+/gu, " ").trim().replace(/[\\*_[\]`<>&#~]/gu, "\\$&");

async function makeCopy(file: DesignFile, format: DesignCopyFormat, readMaterial?: DesignMaterialReader): Promise<Uint8Array> {
  if (!file.pages.length || file.pages.length !== file.page_count) throw copyError("incomplete");
  const title = file.title.trim() || "设计文档";
  if (format === "md") {
    const chapters = file.pages.map(page => (page.title.trim() ? `## ${sourceHeading(page.title)}\n\n` : "") + page.body);
    return new TextEncoder().encode(`# ${sourceHeading(title)}\n\n${chapters.join("\n\n---\n\n")}\n`);
  }
  const { readDesignCopyBody } = await import("./design-export-content.js");
  const pages = file.pages.map(page => ({ title: page.title, blocks: readDesignCopyBody(page.body) }));
  // Authorization and the media budget must succeed before opening the save picker.
  const refs = pages.flatMap(page => page.blocks.flatMap(block => block.kind === "media" ? [block.ref] : []));
  const materials = await readCopyMaterials(refs, readMaterial, maxSaveBytes, format);
  if (format === "html") {
    const { renderDesignHtml } = await import("./design-export-html.js");
    return new TextEncoder().encode(renderDesignHtml(title, pages, materials));
  }
  if (format === "docx") {
    const { writeDesignDocx } = await import("./design-export-office.js");
    return writeDesignDocx(title, pages, materials);
  }
  const { writeDesignPptx } = await import("./design-export-office-pptx.js");
  return writeDesignPptx(title, pages, materials);
}

// This path owns only an outbound copy. It has no design- or conversation-write port.
export async function exportDesignCopy(file: DesignFile, format: DesignCopyFormat,
  readMaterial?: DesignMaterialReader): Promise<"saved" | "cancelled"> {
  const bytes = await makeCopy(file, format, readMaterial);
  if (!bytes.length || bytes.length > maxSaveBytes) throw copyError("copyLimit");
  const result = await saveSystemFile({ suggested_name: suggestedName(file.title, format), format, mime_type: mime[format], bytes: Array.from(bytes) });
  if (result.status === "cancelled") return "cancelled";
  if (result.status !== "saved" || result.size_bytes !== bytes.length) throw copyError("saveUnknown");
  return "saved";
}
