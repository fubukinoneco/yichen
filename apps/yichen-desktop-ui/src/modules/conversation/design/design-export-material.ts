import { isDesignPublicSource } from "../../../platform/interactive-design-materials.js";
import { copyError } from "./design-export-errors.js";

export const designCopyVideoMime = "video/mp4";
export const designCopyImageMime = "image/png";
const maxImageBytes = 8 * 1024 * 1024;
const maxVideoBytes = 16 * 1024 * 1024;

export type DesignMaterialReader = (ref: string) => Promise<Readonly<{
  mime_type: typeof designCopyVideoMime | typeof designCopyImageMime;
  name: string;
  bytes: Uint8Array;
  source_url?: string | null;
}>>;

type CopyAsset = Readonly<{ name: string; bytes: Uint8Array; source: string | null }>;
export type CopyVideo = CopyAsset & Readonly<{ mime: typeof designCopyVideoMime; index: number }>;
export type CopyImage = CopyAsset & Readonly<{ mime: typeof designCopyImageMime; width: number; height: number }>;
export type CopyMaterial = CopyVideo | CopyImage;
export type CopyMaterials = ReadonlyMap<string, CopyMaterial>;

export const copyVideoFile = (video: CopyVideo) => `design-video-${video.index}.mp4`;
export const copyVideos = (materials: CopyMaterials): CopyVideo[] =>
  [...materials.values()].filter(material => material.mime === designCopyVideoMime);

export function fitCopyImage(image: CopyImage, availableWidth: number, availableHeight: number) {
  const scale = Math.min(availableWidth / image.width, availableHeight / image.height);
  return { width: image.width * scale, height: image.height * scale };
}

export function requireCopyMaterial(materials: CopyMaterials, ref: string): CopyMaterial {
  const material = materials.get(ref);
  if (!material) throw copyError("missingMaterial");
  return material;
}

function readSource(source: string | null | undefined): string | null {
  if (source == null) return null;
  if (!isDesignPublicSource(source)) throw copyError("invalidSource");
  return source;
}

function pngSize(bytes: Uint8Array): { width: number; height: number } {
  if (bytes.length < 45 || ![137, 80, 78, 71, 13, 10, 26, 10].every((byte, i) => bytes[i] === byte)) {
    throw copyError("invalidImage");
  }
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (data.getUint32(8) !== 13 || data.getUint32(12) !== 0x49484452) throw copyError("invalidImage");
  const width = data.getUint32(16);
  const height = data.getUint32(20);
  if (!width || !height) throw copyError("invalidImage");
  // The host admits decoded PNGs. Confirm a complete image and no APNG here;
  // the presented copy never starts animation merely by opening the file.
  let imageData = false;
  for (let offset = 33; offset + 12 <= bytes.length;) {
    const size = data.getUint32(offset);
    const kind = data.getUint32(offset + 4);
    if (size > bytes.length - offset - 12 || kind === 0x6163544c) break;
    offset += size + 12;
    if (kind === 0x49444154) imageData = true;
    if (kind === 0x49454e44) {
      if (size === 0 && offset === bytes.length && imageData) return { width, height };
      break;
    }
  }
  throw copyError("invalidImage");
}

export async function readCopyMaterials(refs: readonly string[], readMaterial: DesignMaterialReader | undefined,
  budget: number, format: "html" | "docx" | "pptx"): Promise<CopyMaterials> {
  const count = new Map<string, number>();
  for (const ref of refs) count.set(ref, (count.get(ref) ?? 0) + 1);
  const materials = new Map<string, CopyMaterial>();
  let videoIndex = 0;
  let total = 0;
  for (const [ref, appearances] of count) {
    if (!readMaterial) throw copyError("missingMaterial");
    let result: Awaited<ReturnType<DesignMaterialReader>>;
    try { result = await readMaterial(ref); } catch { throw copyError("missingMaterial"); }
    const mime = result?.mime_type;
    const bytes = result?.bytes;
    if (mime !== designCopyVideoMime && mime !== designCopyImageMime) throw copyError("unsupportedMaterial");
    if (!(bytes instanceof Uint8Array)) throw copyError(mime === designCopyVideoMime ? "invalidVideo" : "invalidImage");
    const isVideo = mime === designCopyVideoMime;
    if (bytes.length > (isVideo ? maxVideoBytes : maxImageBytes)) throw copyError(isVideo ? "videoLimit" : "imageLimit");
    const source = readSource(result.source_url);
    const label = isVideo ? "视频" : "图片";
    const leaf = typeof result.name === "string" ? result.name.split(/[\\/]/u).at(-1) ?? "" : "";
    const name = Array.from(leaf.replace(/[\p{Cc}\p{Cf}]/gu, " ").trim()).slice(0, 100).join("");
    const asset: CopyAsset = { name: name || label, bytes, source };
    if (mime === designCopyVideoMime) {
      if (bytes.length < 16 || ![0x66, 0x74, 0x79, 0x70].every((value, index) => bytes[4 + index] === value)) {
        throw copyError("invalidVideo");
      }
      materials.set(ref, { ...asset, mime, index: ++videoIndex });
    } else {
      materials.set(ref, { ...asset, mime, ...pngSize(bytes) });
    }
    const copies = isVideo || format === "docx" ? 1 : appearances;
    total += copies * (format === "html" ? 4 * Math.ceil(bytes.length / 3) : bytes.length);
    if (total > budget) throw copyError("mediaLimit");
  }
  return materials;
}

const dataUrls = new WeakMap<CopyMaterial, string>();

export function copyMaterialDataUrl(material: CopyMaterial): string {
  const previous = dataUrls.get(material);
  if (previous) return previous;
  const { bytes, mime } = material;
  // Every non-final chunk is a multiple of three so base64 padding occurs only at the end.
  const chunks = [];
  const size = 3 * 8_192;
  for (let offset = 0; offset < bytes.length; offset += size) {
    chunks.push(btoa(String.fromCharCode(...bytes.subarray(offset, offset + size))));
  }
  const result = `data:${mime};base64,${chunks.join("")}`;
  dataUrls.set(material, result);
  return result;
}
