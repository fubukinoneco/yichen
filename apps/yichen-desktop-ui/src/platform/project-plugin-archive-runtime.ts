import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

type Part = Readonly<{ present: boolean; size_bytes: number | null }>;
export type ProjectPluginArchivePreview = Readonly<{
  status: "preview"; preview_ref: string; name: string; purpose: string;
  parts: Readonly<Record<"skill" | "folders" | "chats", Part>>;
  roots: readonly Readonly<{ slot: string; label: string }>[];
  presentations: Readonly<{ plugin: boolean; component: boolean }>;
}>;
type Cancelled = Readonly<{ status: "cancelled" }>;
type Saved = Readonly<{ status: "saved" }>;
export type ImportedProjectPlugin = Readonly<{ status: "imported"; project_id: string; plugin_id: string }>;
export type ProjectArchiveParts = Readonly<{ include_skill: boolean; include_folders: boolean; include_chats: boolean }>;
export type ProjectArchiveDestination = "default" | "choose" | "bind";
export type ArchivedProjectSkill = Readonly<{ status: "unverified"; summary: string; navigation: string }> | Readonly<{ status: "absent" }>;
type PreviewOutcome = ProjectPluginArchivePreview | Cancelled;
type Invoke = <Payload>(command: string, operation: string, payload: Payload) => Promise<unknown>;

const row = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const opaque = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
const display = (value: unknown, limit: number): value is string => typeof value === "string" && value.trim().length > 0 &&
  Array.from(value).length <= limit && !value.includes("\0");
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
  return { status: "preview", preview_ref: value.preview_ref, name: value.name, purpose: value.purpose, roots,
    parts: { skill: part(value.parts.skill), folders: part(value.parts.folders), chats: part(value.parts.chats) },
    presentations: { plugin: true, component: value.presentations.component } };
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
    async import(previewRef: string, destination: ProjectArchiveDestination): Promise<ImportedProjectPlugin | Cancelled> {
      const result = await call("import", { preview_ref: previewRef, destination });
      if (row(result) && result.status === "cancelled") return { status: "cancelled" };
      if (!row(result) || result.status !== "imported" || !opaque(result.project_id) || !opaque(result.plugin_id)) return unconfirmed();
      return { status: "imported", project_id: result.project_id, plugin_id: result.plugin_id };
    },
  };
}

export type ProjectPluginArchiveRuntime = ReturnType<typeof createProjectPluginArchiveRuntime>;
export const projectPluginArchiveRuntime = createProjectPluginArchiveRuntime(invokeDesktopCommand);
