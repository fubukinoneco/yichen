import { DesktopRuntimeError } from "./ipc-client.js";
import { createProjectPluginPagesRuntime, type ProjectPluginPagesRuntime } from "./project-plugin-pages-runtime.js";
import { projectPluginCommittedReceipt, type ProjectPluginCommittedReceipt } from "./project-plugin-receipt.js";
import {
  createProjectPluginSkillRuntime, readProjectPluginBoundSkills, readProjectPluginSkillPending,
  type ProjectPluginBoundSkill, type ProjectPluginSkillOperation, type ProjectPluginSkillRuntime,
} from "./project-plugin-skill-runtime.js";

export type ProjectPluginAccess = "read" | "read_write";
export type ProjectPluginMarker = Readonly<{ plugin_id: string; state: "prepared" | "active"; name?: string }>;
const skillCurrentReasons = ["skill_replaced_or_withdrawn", "workbench_use_disabled", "skill_not_loaded",
  "sequence_owner_unavailable", "skill_access_revision_changed"] as const;
export type ProjectPluginSkillCurrentReason = typeof skillCurrentReasons[number];
type ProjectPluginBinding = ProjectPluginMarker & Readonly<{
  purpose?: string; directory_access: Readonly<Record<string, ProjectPluginAccess>>; grants_complete: boolean;
  /** Present only when the owner has a persisted Skill registration. */
  skill_current?: boolean;
  skill_current_reason?: ProjectPluginSkillCurrentReason;
  archive_skills?: readonly ProjectPluginBoundSkill[];
  archive_draft_present?: boolean;
}>;
export type ProjectPluginView = Readonly<{
  project_id: string; revision: number; binding: ProjectPluginBinding | null;
  pending?: ProjectPluginOperation; skill_change_pending?: ProjectPluginSkillOperation;
}>;

type Mutation = Readonly<{ project_id: string; expected_revision: number; mutation_id: string }>;
type Details = Readonly<{ name?: string | null; purpose: string }>;
type SkillUpdate = Readonly<{ directory_access: Readonly<Record<string, ProjectPluginAccess>>; mode?: never }>;
type MetadataUpdate = Readonly<{ mode: "metadata_only"; directory_access?: never }>;
export type ProjectPluginOperation =
  | Readonly<{ action: "convert"; request: Mutation & Details & SkillUpdate }>
  | Readonly<{ action: "update"; request: Mutation & Details & Readonly<{ plugin_id: string }> & (SkillUpdate | MetadataUpdate) }>
  | Readonly<{ action: "release"; request: Mutation & Readonly<{ plugin_id: string }> }>
  | Readonly<{ action: "delete"; request: Mutation & Readonly<{ plugin_id: string; confirm_internal_only: true }> }>;

export type ProjectPluginRuntime = Readonly<{
  pages?: ProjectPluginPagesRuntime;
  create?: (request: ProjectPluginCreateRequest) => Promise<Extract<ProjectPluginOperation, { action: "update" }>>;
  skills?: ProjectPluginSkillRuntime;
  view: (projectId: string) => Promise<ProjectPluginView>;
  mutate: (operation: ProjectPluginOperation) => Promise<ProjectPluginCommittedReceipt>;
  receipt: (operation: ProjectPluginOperation) => Promise<ProjectPluginCommittedReceipt | Readonly<{ status: "pending" | "rejected" | "unknown" }>>;
}>;
export type ProjectPluginCreateRequest = Readonly<{
  mutation_id: string; title: string; purpose: string; directory_selections: Readonly<Record<string, ProjectPluginAccess>>;
  directory_order?: readonly string[];
}>;

type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;
const record = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const objectId = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{32}$/u.test(value);
const pluginId = (value: unknown): value is string => typeof value === "string" && /^[a-z0-9][a-z0-9_.-]{0,127}$/u.test(value);
const revision = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const text = (value: unknown): value is string => typeof value === "string" && value.trim() !== "" && !value.includes("\0");
function unconfirmed(): never { throw new DesktopRuntimeError("conversation.framework.project_plugin_response_unconfirmed", ""); }

export function readProjectPluginMarker(value: unknown): ProjectPluginMarker {
  if (!record(value) || !pluginId(value.plugin_id) || (value.state !== "prepared" && value.state !== "active") ||
    (value.name != null && !text(value.name))) return unconfirmed();
  return { plugin_id: value.plugin_id, state: value.state, ...(typeof value.name === "string" ? { name: value.name } : {}) };
}

function readAccess(value: unknown): Readonly<Record<string, ProjectPluginAccess>> {
  if (!record(value) || Object.keys(value).length > 16) return unconfirmed();
  return Object.fromEntries(Object.entries(value).map(([key, access]): [string, ProjectPluginAccess] => {
    if (!objectId(key) || (access !== "read" && access !== "read_write")) return unconfirmed();
    return [key, access];
  }));
}

function readPending(value: unknown, projectId: string): ProjectPluginOperation {
  if (!record(value) || !record(value.request)) return unconfirmed();
  const { operation, request } = value;
  if (request.project_id !== projectId || !objectId(request.mutation_id) || !revision(request.expected_revision) ||
    "mode" in request) return unconfirmed();
  const base = { project_id: projectId, mutation_id: request.mutation_id, expected_revision: request.expected_revision };
  if (operation === "convert" || operation === "update") {
    if ((request.name != null && !text(request.name)) || !text(request.purpose)) return unconfirmed();
    const details = { ...base, ...(request.name === undefined ? {} : { name: request.name as string | null }),
      purpose: request.purpose, directory_access: readAccess(request.directory_access) };
    if (operation === "convert") return { action: operation, request: details };
    if (pluginId(request.plugin_id)) return { action: operation, request: { ...details, plugin_id: request.plugin_id } };
  } else if (pluginId(request.plugin_id)) {
    const bound = { ...base, plugin_id: request.plugin_id };
    if (operation === "release") return { action: operation, request: bound };
    if (operation === "delete" && request.confirm_internal_only === true) return { action: operation, request: { ...bound, confirm_internal_only: true } };
  }
  return unconfirmed();
}

function readView(value: unknown, projectId: string): ProjectPluginView {
  if (!record(value) || value.project_id !== projectId || !revision(value.revision)) return unconfirmed();
  const base = { project_id: projectId, revision: value.revision,
    ...(value.pending == null ? {} : { pending: readPending(value.pending, projectId) }) };
  if (value.binding === null) return value.skill_change_pending == null ? { ...base, binding: null } : unconfirmed();
  const binding = value.binding;
  const marker = readProjectPluginMarker(binding);
  if (!record(binding) || typeof binding.grants_complete !== "boolean" ||
    (binding.skill_current !== undefined && typeof binding.skill_current !== "boolean") ||
    (binding.archive_draft_present !== undefined && typeof binding.archive_draft_present !== "boolean") ||
    (binding.purpose != null && !text(binding.purpose))) return unconfirmed();
  const reason = skillCurrentReasons.find((entry) => entry === binding.skill_current_reason);
  if (binding.skill_current_reason !== undefined && (reason === undefined || binding.skill_current !== false)) return unconfirmed();
  return { ...base, ...(value.skill_change_pending == null ? {} : {
    skill_change_pending: readProjectPluginSkillPending(value.skill_change_pending, projectId, marker.plugin_id),
  }), binding: { ...marker, directory_access: readAccess(binding.directory_access),
    grants_complete: binding.grants_complete, ...(binding.skill_current === undefined ? {} : { skill_current: binding.skill_current }),
    ...(reason === undefined ? {} : { skill_current_reason: reason }),
    ...(binding.archive_skills === undefined ? {} : { archive_skills: readProjectPluginBoundSkills(binding.archive_skills) }),
    ...(binding.archive_draft_present === undefined ? {} : { archive_draft_present: binding.archive_draft_present }),
    ...(typeof binding.purpose === "string" ? { purpose: binding.purpose } : {}) } };
}

export function createProjectPluginRuntime(invoke: Invoke): ProjectPluginRuntime {
  const call = (action: string, request: object) =>
    invoke(`conversation_framework_project_plugin_${action}`, `conversation.framework.project.plugin.${action}`, request);
  function committed(value: unknown, { action, request }: ProjectPluginOperation) {
    if (!record(value) || value.status !== "committed" || value.project_id !== request.project_id || value.mutation_id !== request.mutation_id ||
      !pluginId(value.plugin_id) || ("plugin_id" in request && value.plugin_id !== request.plugin_id) ||
      !revision(value.committed_revision) || value.committed_revision <= request.expected_revision) return unconfirmed();
    return projectPluginCommittedReceipt(action === "release" || action === "delete" ? value.private_material_cleanup : undefined);
  }
  return {
    pages: createProjectPluginPagesRuntime(invoke),
    skills: createProjectPluginSkillRuntime(invoke),
    async create(request) {
      const value = await call("create", request);
      if (!record(value) || value.mutation_id !== request.mutation_id || !objectId(value.project_id) ||
        !objectId(value.plugin_id) || !objectId(value.publish_mutation_id) || value.revision !== 1) return unconfirmed();
      const access = readAccess(value.directory_access);
      if (!Object.keys(access).length || Object.values(access).sort().join(",") !== Object.values(request.directory_selections).sort().join(",")) return unconfirmed();
      return { action: "update", request: { project_id: value.project_id, plugin_id: value.plugin_id,
        expected_revision: 1, mutation_id: value.publish_mutation_id, name: request.title,
        purpose: request.purpose, directory_access: access } };
    },
    async view(projectId) { return readView(await call("view", { project_id: projectId }), projectId); },
    async mutate(operation) { return committed(await call(operation.action, operation.request), operation); },
    async receipt(operation) {
      const value = await call("receipt", { operation: operation.action, request: operation.request });
      if (record(value) && (value.status === "unknown" || value.status === "pending" || value.status === "rejected")) {
        return { status: value.status };
      }
      return committed(value, operation);
    },
  };
}
