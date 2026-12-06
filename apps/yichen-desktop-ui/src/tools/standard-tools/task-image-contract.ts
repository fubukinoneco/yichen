export const MAX_COMPONENT_TASK_IMAGE_BYTES = 2 * 1024 * 1024;
export type ComponentTaskImageRequest = Readonly<{ execution_ref: string; artifact_ref: string }>;
export type ComponentTaskImageMetadata = Readonly<{
  execution_ref: string; report_ref: string; artifact_ref: string;
  sha256: string; media_type: "image/png"; size_bytes: number;
}>;
export type ComponentTaskImage = ComponentTaskImageMetadata & Readonly<{ bytes: Uint8Array }>;
export type ComponentTaskImageScope = Readonly<{ componentId: string; instanceId: string; sourcePersonId?: string }>;
export const componentTaskImageError = (code: string) => Object.assign(new Error(code), { code });

export function assertComponentTaskImageMetadata(value: unknown, request: ComponentTaskImageRequest): asserts value is ComponentTaskImageMetadata {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw componentTaskImageError("component_image.response_invalid");
  const item = value as Record<string, unknown>;
  if (item.execution_ref !== request.execution_ref || item.artifact_ref !== request.artifact_ref
    || typeof item.report_ref !== "string" || !/^terminal-report:[0-9a-f]{64}$/u.test(item.report_ref)
    || typeof item.sha256 !== "string" || !/^[0-9a-f]{64}$/u.test(item.sha256)
    || item.media_type !== "image/png" || !Number.isSafeInteger(item.size_bytes)
    || (item.size_bytes as number) < 1 || (item.size_bytes as number) > MAX_COMPONENT_TASK_IMAGE_BYTES) throw componentTaskImageError("component_image.response_invalid");
}

export function assertComponentTaskImageRequest(request: ComponentTaskImageRequest): void {
  if (!request || Object.keys(request).sort().join(",") !== "artifact_ref,execution_ref"
    || !/^task:[0-9a-f]{64}$/u.test(request.execution_ref) || !/^artifact:[0-9a-f]{64}$/u.test(request.artifact_ref)) throw componentTaskImageError("component_image.request_invalid");
}
