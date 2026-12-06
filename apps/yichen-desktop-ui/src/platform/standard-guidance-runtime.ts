import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const STANDARD_GUIDANCE_ROOT_IDS = [
  "beichen.sequence.authoring_guide",
  "beichen.hub.operating_guide",
  "yichen.framework.operating_guide",
] as const;
export type StandardGuidanceRootId = (typeof STANDARD_GUIDANCE_ROOT_IDS)[number];
export const YICHEN_GUIDANCE_ROOT_ID: StandardGuidanceRootId = "yichen.framework.operating_guide";

export type StandardGuidancePurpose = Readonly<{
  purpose: string;
  title: string;
  node_ids: ReadonlyArray<string>;
}>;
export type StandardGuidanceRoot = Readonly<{
  guide_id: StandardGuidanceRootId;
  guide_name: string;
  version: string;
  description: string;
  purposes: ReadonlyArray<StandardGuidancePurpose>;
}>;
export type StandardGuidanceCatalog = Readonly<{
  contract: "yichen.standard-guidance.catalog.v1";
  navigation_kind: "guide_navigation";
  roots: ReadonlyArray<StandardGuidanceRoot>;
  read_only: true;
}>;
export type StandardGuidanceReading = Readonly<{
  guide_id: StandardGuidanceRootId;
  guide_name: string;
  version: string;
  definition_hash: string;
  requested_locator: string;
  locator_kind: "root" | "guide_ref" | "handbook_ref" | "recovery_ref" | "manual_ref";
  requested_purpose: string | null;
  purpose: string;
  resolution: "index" | "known_purpose" | "unknown_purpose_index";
  included_nodes: ReadonlyArray<string>;
  content: string;
  complete: true;
  read_only: true;
}>;
export type StandardGuidanceRequest =
  | Readonly<{ operation: "catalog" }>
  | Readonly<{ operation: "read"; guide_id: string; purpose?: string }>;
export interface StandardGuidanceRuntimePort {
  catalog(): Promise<StandardGuidanceCatalog>;
  read(guideId: string, purpose?: string): Promise<StandardGuidanceReading>;
}
export type StandardGuidanceCommandPort = (request: StandardGuidanceRequest) => Promise<unknown>;

const purposePattern = /^[a-z][a-z0-9_]{0,127}$/u;
const locatorPattern = /^[A-Za-z][A-Za-z0-9._:/-]{0,511}$/u;
function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function exactKeys(value: Record<string, unknown>, keys: ReadonlyArray<string>): boolean {
  return Object.keys(value).length === keys.length && keys.every((key) => key in value);
}
function label(value: unknown, maxBytes: number): value is string {
  return typeof value === "string" && value.trim().length > 0 && !/[\u0000-\u001f\u007f]/u.test(value) && new TextEncoder().encode(value).byteLength <= maxBytes;
}
function nodes(value: unknown): value is string[] {
  return Array.isArray(value) && value.length > 0 && value.length <= 64 && new Set(value).size === value.length && value.every((item) => typeof item === "string" && purposePattern.test(item));
}
function isRoot(value: unknown): value is StandardGuidanceRootId {
  return typeof value === "string" && STANDARD_GUIDANCE_ROOT_IDS.some((id) => id === value);
}
function requireOutputBudget(value: unknown): void {
  if (new TextEncoder().encode(JSON.stringify(value)).byteLength > 24 * 1024) {
    throw new DesktopRuntimeError("guidance.output_too_large", "");
  }
}
function invalid(): never {
  throw new DesktopRuntimeError("guidance.response_invalid", "");
}

export function decodeStandardGuidanceCatalog(value: unknown): StandardGuidanceCatalog {
  requireOutputBudget(value);
  if (!record(value) || !exactKeys(value, ["contract", "navigation_kind", "roots", "read_only"]) ||
    value.contract !== "yichen.standard-guidance.catalog.v1" || value.navigation_kind !== "guide_navigation" ||
    value.read_only !== true || !Array.isArray(value.roots) || value.roots.length !== 3) invalid();
  for (const [index, root] of value.roots.entries()) {
    if (!record(root) || !exactKeys(root, ["guide_id", "guide_name", "version", "description", "purposes"]) ||
      root.guide_id !== STANDARD_GUIDANCE_ROOT_IDS[index] || !label(root.guide_name, 256) || !label(root.version, 128) ||
      !label(root.description, 2048) || !Array.isArray(root.purposes) || !root.purposes.length || root.purposes.length > 64) invalid();
    const seen = new Set<string>();
    for (const purpose of root.purposes) {
      if (!record(purpose) || !exactKeys(purpose, ["purpose", "title", "node_ids"]) || typeof purpose.purpose !== "string" ||
        !purposePattern.test(purpose.purpose) || seen.has(purpose.purpose) || !label(purpose.title, 512) || !nodes(purpose.node_ids)) invalid();
      seen.add(purpose.purpose);
    }
    if (!seen.has("index")) invalid();
  }
  return value as unknown as StandardGuidanceCatalog;
}

export function decodeStandardGuidanceReading(value: unknown, locator: string, purpose?: string): StandardGuidanceReading {
  requireOutputBudget(value);
  if (!record(value) || !exactKeys(value, ["guide_id", "guide_name", "version", "definition_hash", "requested_locator", "locator_kind", "requested_purpose", "purpose", "resolution", "included_nodes", "content", "complete", "read_only"]) ||
    !isRoot(value.guide_id) || !label(value.guide_name, 256) || !label(value.version, 128) ||
    typeof value.definition_hash !== "string" || !/^[0-9a-f]{64}$/u.test(value.definition_hash) ||
    value.requested_locator !== locator || value.requested_purpose !== (purpose ?? null) ||
    !["root", "guide_ref", "handbook_ref", "recovery_ref", "manual_ref"].includes(String(value.locator_kind)) ||
    typeof value.purpose !== "string" || !purposePattern.test(value.purpose) ||
    !["index", "known_purpose", "unknown_purpose_index"].includes(String(value.resolution)) ||
    !nodes(value.included_nodes) || typeof value.content !== "string" || !value.content.trim() ||
    value.complete !== true || value.read_only !== true || (value.resolution !== "known_purpose" && value.purpose !== "index")) invalid();
  return value as unknown as StandardGuidanceReading;
}

export function createStandardGuidanceRuntime(invoke: StandardGuidanceCommandPort = (payload) =>
  invokeDesktopCommand<StandardGuidanceRequest, unknown>("standard_guidance_read", "standard.guidance.read", payload),
): StandardGuidanceRuntimePort {
  return Object.freeze({
    catalog: async () => decodeStandardGuidanceCatalog(await invoke({ operation: "catalog" })),
    read: async (guideId: string, purpose?: string) => {
      if (!locatorPattern.test(guideId) || (purpose !== undefined && !purposePattern.test(purpose))) {
        throw new DesktopRuntimeError("guidance.request_invalid", "");
      }
      const request: StandardGuidanceRequest = { operation: "read", guide_id: guideId, ...(purpose === undefined ? {} : { purpose }) };
      return decodeStandardGuidanceReading(await invoke(request), guideId, purpose);
    },
  });
}

export const standardGuidanceRuntime = createStandardGuidanceRuntime();

export function standardGuidanceFailureMessage(error: unknown): string {
  const code = error instanceof DesktopRuntimeError ? error.code : "";
  if (code === "guidance.output_too_large") return "完整阅读块超过 24 KiB，请选择更具体的目的。没有返回部分正文。";
  if (code === "guidance.locator_unknown") return "此引用尚无已确认的指南定位。";
  if (code === "guidance.runtime_unavailable") return "同源指南运行文件不可用，请检查安装完整性。";
  return "指南暂时无法读取。";
}
