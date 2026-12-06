import { inspectComponentTaskPng, MAX_COMPONENT_TASK_IMAGE_BYTES } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/task-image.js";
import type { ComponentTaskImage, ComponentTaskImageRequest } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/task-image.js";
import type { ComponentWorkbenchTerminalReport, ComponentWorkbenchTerminalReportArtifact } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ReadingPackage, ReadingProjection } from "./domain/types.js";
import { MAX_PACKAGE_BYTES } from "./limits.js";

type Lineage = Readonly<{ executionRef: string; reportRef: string; artifactRef: string; sha256: string }>;
export type DeliveredReadingImage = Lineage & Readonly<{
  status: "available"; mime: "image/png"; dataBase64: string; byteLength: number; width: number; height: number;
}>;
export type UnavailableReadingImage = Readonly<{ status: "unavailable"; sha256: string; errorCode: string }>;
export type DeliveredReadingImages = Readonly<Record<string, DeliveredReadingImage | UnavailableReadingImage>>;
export type TaskImageReader = (request: ComponentTaskImageRequest) => Promise<ComponentTaskImage>;
export const getDeliveredReadingImage = (images: DeliveredReadingImages, assetId: string) => Object.entries(images).find(([id]) => id === assetId)?.[1];
const sha = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
export function projectDeliveredReadingImages(images: DeliveredReadingImages, projection: Pick<ReadingProjection, "meta">): DeliveredReadingImages {
  return Object.fromEntries(projection.meta.assets.flatMap(asset => {
    const image = getDeliveredReadingImage(images, asset.id);
    return image && image.sha256 === asset.artifactSha256 ? [[asset.id, image]] : [];
  }));
}
export function omitOptionalDeliveredReadingImages(images: DeliveredReadingImages, pkg: ReadingPackage): DeliveredReadingImages {
  return Object.fromEntries(Object.entries(images).map(([id, image]) => [id,
    image.status === "available" && !pkg.meta.assets.find(asset => asset.id === id)?.required
      ? { status: "unavailable", sha256: image.sha256, errorCode: "reader.image.package_budget_exceeded" } : image]));
}
function encode(bytes: Uint8Array): string {
  let text = "";
  for (let offset = 0; offset < bytes.length; offset += 0x8000) text += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
  return btoa(text);
}

export async function copyDeliveredTaskImage(report: Pick<ComponentWorkbenchTerminalReport, "execution_ref" | "report_ref">,
  artifact: ComponentWorkbenchTerminalReportArtifact, read?: TaskImageReader): Promise<DeliveredReadingImage> {
  if (!read) throw new Error("reader.image.reader_unavailable");
  if (artifact.size_bytes < 1 || artifact.size_bytes > MAX_COMPONENT_TASK_IMAGE_BYTES) throw new Error("component_image.image_too_large");
  const result = await read({ execution_ref: report.execution_ref, artifact_ref: artifact.artifact_ref });
  if (result.execution_ref !== report.execution_ref || result.report_ref !== report.report_ref
    || result.artifact_ref !== artifact.artifact_ref || result.sha256 !== artifact.sha256 || result.media_type !== "image/png"
    || result.size_bytes !== artifact.size_bytes || result.bytes.byteLength !== artifact.size_bytes) throw new Error("reader.image.delivery_mismatch");
  const dimensions = inspectComponentTaskPng(result.bytes);
  return { status: "available", mime: "image/png", dataBase64: encode(result.bytes), byteLength: result.bytes.byteLength,
    ...dimensions, executionRef: result.execution_ref, reportRef: result.report_ref, artifactRef: result.artifact_ref, sha256: result.sha256 };
}

/** Lineage here is saved description only; importing it never grants a native read. */
export function parseDeliveredReadingImages(value: unknown, pkg: ReadingPackage): DeliveredReadingImages {
  if (value === undefined) {
    if (pkg.meta.assets.some(asset => asset.artifactSha256 && asset.required)) throw new Error("reader.image.required_saved_image_missing");
    return {};
  }
  if (!object(value) || Object.keys(value).length > 16) throw new Error("reader.image.invalid_saved_images");
  const parsed: [string, DeliveredReadingImage | UnavailableReadingImage][] = [];
  let retained = 0;
  for (const [id, item] of Object.entries(value)) {
    const asset = pkg.meta.assets.find(asset => asset.id === id);
    if (!asset || !asset.artifactSha256 || !object(item) || item.sha256 !== asset.artifactSha256) throw new Error("reader.image.invalid_saved_images");
    if (item.status === "unavailable") {
      if (Object.keys(item).sort().join(",") !== "errorCode,sha256,status" || typeof item.errorCode !== "string"
        || !/^[a-z][a-z0-9_.]{0,127}$/u.test(item.errorCode)) throw new Error("reader.image.invalid_saved_images");
      parsed.push([id, item as UnavailableReadingImage]);
      continue;
    }
    if (Object.keys(item).sort().join(",") !== "artifactRef,byteLength,dataBase64,executionRef,height,mime,reportRef,sha256,status,width"
      || item.status !== "available" || item.mime !== "image/png" || !sha(item.sha256)
      || typeof item.executionRef !== "string" || !/^task:[0-9a-f]{64}$/u.test(item.executionRef)
      || typeof item.artifactRef !== "string" || !/^artifact:[0-9a-f]{64}$/u.test(item.artifactRef)
      || typeof item.reportRef !== "string" || !/^terminal-report:[0-9a-f]{64}$/u.test(item.reportRef)
      || !Number.isSafeInteger(item.byteLength) || (item.byteLength as number) < 1 || (item.byteLength as number) > MAX_COMPONENT_TASK_IMAGE_BYTES
      || typeof item.dataBase64 !== "string" || item.dataBase64.length !== 4 * Math.ceil((item.byteLength as number) / 3)
      || !/^[A-Za-z0-9+/]*={0,2}$/u.test(item.dataBase64)) throw new Error("reader.image.invalid_saved_images");
    retained += item.dataBase64.length;
    if (retained > MAX_PACKAGE_BYTES) throw new Error("reader.image.package_budget_exceeded");
    const decoded = atob(item.dataBase64);
    if (decoded.length !== item.byteLength) throw new Error("reader.image.invalid_saved_images");
    const dimensions = inspectComponentTaskPng(Uint8Array.from(decoded, char => char.charCodeAt(0)));
    if (dimensions.width !== item.width || dimensions.height !== item.height) throw new Error("reader.image.invalid_saved_images");
    parsed.push([id, item as DeliveredReadingImage]);
  }
  const result = Object.fromEntries(parsed);
  if (pkg.meta.assets.some(asset => asset.artifactSha256 && asset.required && getDeliveredReadingImage(result, asset.id)?.status !== "available")) throw new Error("reader.image.required_saved_image_missing");
  return result;
}

/** One read per unique actual tool SHA, selected only from the original public terminal report. */
export async function receiveDeliveredReadingImages(pkg: ReadingPackage,
  report: Pick<ComponentWorkbenchTerminalReport, "execution_ref" | "report_ref" | "artifacts">,
  read?: TaskImageReader): Promise<{ images: DeliveredReadingImages; missingRequired: boolean }> {
  const images: [string, DeliveredReadingImage | UnavailableReadingImage][] = [];
  const copies = new Map<string, Promise<DeliveredReadingImage>>();
  let missingRequired = false;
  for (const asset of pkg.meta.assets.filter(asset => asset.artifactSha256 !== undefined)) {
    const digest = asset.artifactSha256!;
    try {
      const matches = (report.artifacts ?? []).filter(item => item.sha256 === digest && item.media_type === "image/png");
      if (matches.length !== 1) throw new Error("reader.image.delivery_not_unique");
      const artifact = matches[0]!;
      let copy = copies.get(digest);
      if (!copy) {
        copy = copyDeliveredTaskImage(report, artifact, read);
        copies.set(digest, copy);
      }
      images.push([asset.id, await copy]);
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : "reader.image.read_failed";
      const errorCode = /^(?:reader\.image|component_image)\.[a-z0-9_.]{1,100}$/u.test(message) ? message : "reader.image.invalid_png";
      images.push([asset.id, { status: "unavailable", sha256: digest, errorCode }]);
      if (asset.required) missingRequired = true;
    }
  }
  return { images: Object.fromEntries(images), missingRequired };
}
