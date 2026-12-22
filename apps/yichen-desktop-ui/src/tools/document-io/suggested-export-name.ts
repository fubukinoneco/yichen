import type { SystemSaveFileRequest } from "../../../../../.tmp/yichen-contracts/index.js";

const MAX_SUGGESTED_NAME_BYTES = 256;
const reservedWindowsStem = /^(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[1-9\u00b9\u00b2\u00b3]|LPT[1-9\u00b9\u00b2\u00b3])$/iu;

/** Build the hint only; the native picker still owns path selection and save validation. */
export function suggestedExportTarget(name: string, extension: string): Pick<SystemSaveFileRequest, "suggested_name" | "format"> {
  const format = extension.trim().replace(/^\./u, "").toLowerCase();
  if (!/^[a-z0-9]{1,24}$/u.test(format)) throw new Error("notebook.export_invalid_format");
  const suffix = `.${format}`;
  const safeName = name.replace(/[<>:"/\\|?*\p{Cc}\p{Cs}]/gu, "_").trim();
  let stem = (safeName.toLowerCase().endsWith(suffix) ? safeName.slice(0, -suffix.length) : safeName).replace(/[.\s]+$/u, "");
  if (reservedWindowsStem.test(stem.split(".", 1)[0]!.trimEnd())) stem = `_${stem}`;

  const encoder = new TextEncoder();
  let prefix = "";
  let remaining = MAX_SUGGESTED_NAME_BYTES - suffix.length;
  for (const codePoint of stem) {
    remaining -= encoder.encode(codePoint).length;
    if (remaining < 0 || prefix.length + codePoint.length + suffix.length > 255) break;
    prefix += codePoint;
  }
  prefix = prefix.replace(/[.\s]+$/u, "");
  return { suggested_name: `${prefix || "Document"}${suffix}`, format };
}
