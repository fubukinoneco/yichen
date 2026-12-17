import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

type Part = Readonly<{ present: boolean; size_bytes: number | null }>;
export const PROJECT_BUNDLE_V2 = "yichen.project-plugin.distribution.v2" as const;
const PROJECT_BUNDLE_V1 = "yichen.project-plugin.distribution.v1";
type BundleSkill = Readonly<{ slot: string; name: string; sha256: string; size_bytes: number }>;
type BundlePage = Readonly<{ page_id: string; title: string; entry: string; asset_count: number; size_bytes: number }>;
export type ProjectPluginArchivePreview = Readonly<{
  status: "preview"; preview_ref: string; name: string; purpose: string;
  parts: Readonly<Record<"skill" | "folders" | "chats", Part> & { pages?: Part }>;
  roots: readonly Readonly<{ slot: string; label: string }>[];
  presentations: Readonly<{ plugin: boolean; component: boolean }>;
}> & (Readonly<{ format?: typeof PROJECT_BUNDLE_V1 }> | Readonly<{
  format: typeof PROJECT_BUNDLE_V2; skills: readonly BundleSkill[]; pages: readonly BundlePage[]; skill_limit?: number;
}>);
type Cancelled = Readonly<{ status: "cancelled" }>;
type Saved = Readonly<{ status: "saved" }>;
export type ImportedProjectPlugin = Readonly<{ status: "imported" | "already_imported"; project_id: string; plugin_id: string;
  counts?: Readonly<{ registered: number; bound: number; pages: number }> }>;
type Incomplete = Readonly<{status: "not_ready" | "unknown"; reason: string; phase: string; skill_limit?: number}>;
export type ProjectArchiveParts = Readonly<{ include_skill: boolean; include_folders: boolean; include_chats: boolean; include_pages?: boolean }>;
export type ProjectArchiveDestination = "default" | "choose" | "bind";
export type ArchivedProjectSkill = Readonly<{ status: "unverified"; summary: string; navigation: string }> | Readonly<{ status: "absent" }>;
type PreviewOutcome = ProjectPluginArchivePreview | Cancelled;
type Invoke = <Payload>(command: string, operation: string, payload: Payload) => Promise<unknown>;

const row = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const opaque = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
const display = (value: unknown, limit: number): value is string => typeof value === "string" && value.trim().length > 0 &&
  Array.from(value).length <= limit && !value.includes("\0");
const numberIn = (value: unknown, min: number, max = Number.MAX_SAFE_INTEGER): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= min && value <= max;
function unconfirmed(): never { throw new DesktopRuntimeError("conversation.framework.project_plugin_archive_response_unconfirmed", ""); }

function part(value: unknown): Part {
  if (!row(value) || typeof value.present !== "boolean" ||
    !(value.size_bytes === null || typeof value.size_bytes === "number" && Number.isSafeInteger(value.size_bytes) && value.size_bytes >= 0) ||
    (!value.present && value.size_bytes !== null && value.size_bytes !== 0)) return unconfirmed();
  return { present: value.present, size_bytes: value.size_bytes };
}

function preview(value: unknown): PreviewOutcome {
  if (!row(value)) return unconfirmed();
  if (value.status === "cancelled") return { status: "cancelled" };
  if (value.status !== "preview" || !opaque(value.preview_ref) || !display(value.name, 128) || !display(value.purpose, 1024) ||
    !row(value.parts) || !Array.isArray(value.roots) || value.roots.length === 0 || value.roots.length > 16 ||
    !row(value.presentations) || value.presentations.plugin !== true || typeof value.presentations.component !== "boolean") return unconfirmed();
  const slots = new Set<string>();
  const roots = value.roots.map((root) => {
    if (!row(root) || typeof root.slot !== "string" || !/^root-(?:[1-9]|1[0-6])$/u.test(root.slot) ||
      slots.has(root.slot) || !display(root.label, 260)) return unconfirmed();
    slots.add(root.slot);
    return { slot: root.slot, label: root.label };
  });
  const shared = { status: "preview" as const, preview_ref: value.preview_ref, name: value.name, purpose: value.purpose, roots,
    parts: { skill: part(value.parts.skill), folders: part(value.parts.folders), chats: part(value.parts.chats) },
    presentations: { plugin: true, component: value.presentations.component } };
  if (value.format === undefined || value.format === PROJECT_BUNDLE_V1) {
    if (value.skills !== undefined || value.pages !== undefined || value.parts.pages !== undefined) return unconfirmed();
    return value.format === undefined ? shared : { ...shared, format: PROJECT_BUNDLE_V1 };
  }
  if (value.format !== PROJECT_BUNDLE_V2 || !Array.isArray(value.skills) || value.skills.length > 8 ||
    !Array.isArray(value.pages) || value.pages.length > 8 || (value.skills.length === 0 && value.pages.length === 0) ||
    (value.skill_limit !== undefined && !numberIn(value.skill_limit, 1, 8))) return unconfirmed();
  const skills = value.skills.map((item: unknown, index: number): BundleSkill => {
    if (!row(item) || item.slot !== `skill-${index + 1}` || typeof item.name !== "string" || item.name.length > 64 ||
      !/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(item.name) || typeof item.sha256 !== "string" ||
      !/^[a-f0-9]{64}$/.test(item.sha256) || !numberIn(item.size_bytes, 1)) return unconfirmed();
    return { slot: item.slot, name: item.name, sha256: item.sha256, size_bytes: item.size_bytes };
  });
  const pages = value.pages.map((item: unknown): BundlePage => {
    if (!row(item) || typeof item.page_id !== "string" || !/^[a-z0-9][a-z0-9_-]{0,47}$/.test(item.page_id) ||
      item.page_id === "default-settings" || !display(item.title, 80) || item.title !== item.title.trim().normalize("NFC") ||
      item.title === "默认设置页" || !display(item.entry, 160) || !item.entry.toLowerCase().endsWith(".html") ||
      item.entry.split("/").length > 6 || item.entry.split("/").some(s => !/^[A-Za-z0-9_][A-Za-z0-9_.-]{0,62}$/.test(s) || s.endsWith(".")) ||
      !numberIn(item.asset_count, 1, 24) || !numberIn(item.size_bytes, 1, 1024 * 1024)) return unconfirmed();
    return { page_id: item.page_id, title: item.title, entry: item.entry, asset_count: item.asset_count, size_bytes: item.size_bytes };
  });
  const pagePart = part(value.parts.pages);
  if (new Set(pages.map(p => p.page_id)).size !== pages.length || shared.parts.skill.present !== (skills.length > 0) ||
    pagePart.present !== (pages.length > 0)) return unconfirmed();
  return { ...shared, format: PROJECT_BUNDLE_V2, skills, pages, parts: { ...shared.parts, pages: pagePart },
    ...(value.skill_limit === undefined ? {} : { skill_limit: value.skill_limit }) };
}

export function createProjectPluginArchiveRuntime(invoke: Invoke) {
  const call = (action: string, request: object) =>
    invoke(`conversation_framework_project_plugin_archive_${action}`, `conversation.framework.project.plugin.archive.${action}`, request);
  return {
    async previewExport(projectId: string, expectedRevision: number) {
      return preview(await call("preview_export", { project_id: projectId, expected_revision: expectedRevision }));
    },
    async previewImport() { return preview(await call("preview_import", {})); },
    async inspectSkill(projectId: string, expectedRevision: number): Promise<ArchivedProjectSkill> {
      const value = await call("inspect_skill", { project_id: projectId, expected_revision: expectedRevision });
      if (row(value) && value.status === "absent") return { status: "absent" };
      if (!row(value) || value.status !== "unverified" || !display(value.summary, 1024) || !display(value.navigation, 16384)) return unconfirmed();
      return { status: "unverified", summary: value.summary, navigation: value.navigation };
    },
    async save(previewRef: string, selection: ProjectArchiveParts): Promise<Saved | Cancelled> {
      const result = await call("export", { preview_ref: previewRef, ...selection });
      if (row(result) && result.status === "cancelled") return { status: "cancelled" };
      if (!row(result) || result.status !== "saved") return unconfirmed();
      return { status: "saved" };
    },
    async import(previewRef: string, destination: ProjectArchiveDestination): Promise<ImportedProjectPlugin | Cancelled | Incomplete> {
      const result = await call("import", { preview_ref: previewRef, destination });
      if (row(result) && result.status === "cancelled") return { status: "cancelled" };
      if (!row(result)) return unconfirmed();
      if (result.status === "not_ready" || result.status === "unknown") {
        if (typeof result.reason !== "string" || !/^[a-z][a-z0-9_]{0,63}$/.test(result.reason) ||
          typeof result.phase !== "string" || !/^[a-z][a-z0-9_]{0,31}$/.test(result.phase) ||
          (result.skill_limit !== undefined && !numberIn(result.skill_limit, 1, 8))) return unconfirmed();
        return { status: result.status, reason: result.reason, phase: result.phase,
          ...(result.skill_limit === undefined ? {} : { skill_limit: result.skill_limit }) };
      }
      if ((result.status !== "imported" && result.status !== "already_imported") || !opaque(result.project_id) || !opaque(result.plugin_id)) return unconfirmed();
      const base = { status: result.status, project_id: result.project_id, plugin_id: result.plugin_id } as const;
      const { registered_skill_count: registered, bound_skill_count: bound, page_count: pages } = result;
      if (registered === undefined && bound === undefined && pages === undefined && result.status === "imported") return base;
      if (!numberIn(registered, 0, 8) || registered !== bound || !numberIn(pages, 0, 8)) return unconfirmed();
      return { ...base, counts: { registered, bound, pages } };
    },
  };
}

export type ProjectPluginArchiveRuntime = ReturnType<typeof createProjectPluginArchiveRuntime>;
export const projectPluginArchiveRuntime = createProjectPluginArchiveRuntime(invokeDesktopCommand);
