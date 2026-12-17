import { DesktopRuntimeError } from "./ipc-client.js";
import { projectPluginCommittedReceipt, type ProjectPluginCommittedReceipt } from "./project-plugin-receipt.js";

type SkillSlot = `skill-${1 | 2 | 3 | 4 | 5 | 6 | 7 | 8}`;
const registrationStates = ["current", "not_current", "unavailable"] as const;

export type ProjectPluginBoundSkill = Readonly<{
  slot: SkillSlot;
  name: string;
  bound: boolean;
  current: boolean;
  registration_status: typeof registrationStates[number];
  beichen_available: boolean;
  workbench_available: boolean;
}>;

type SkillMutation = Readonly<{ project_id: string; plugin_id: string; expected_revision: number; mutation_id: string }>;
export type ProjectPluginSkillOperation =
  | Readonly<{ action: "add"; request: SkillMutation }>
  | Readonly<{ action: "remove"; request: SkillMutation & Readonly<{ slot: SkillSlot }> }>;

type MutationOutcome = ProjectPluginCommittedReceipt | Readonly<{ status: "cancelled" }>;
type ReceiptOutcome = MutationOutcome | Readonly<{ status: "rejected" | "pending" | "unknown" }>;
type Invoke = <Request>(command: string, operation: string, request: Request) => Promise<unknown>;

const record = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const slot = (value: unknown): value is SkillSlot => typeof value === "string" && /^skill-[1-8]$/u.test(value);
const revision = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
function unconfirmed(): never {
  throw new DesktopRuntimeError("conversation.framework.project_plugin_archive_skill_response_unconfirmed", "");
}

export function readProjectPluginBoundSkills(value: unknown): readonly ProjectPluginBoundSkill[] {
  if (!Array.isArray(value) || value.length > 8) return unconfirmed();
  const seen = new Set<SkillSlot>();
  return value.map((entry: unknown) => {
    if (!record(entry) || !slot(entry.slot) || seen.has(entry.slot) || typeof entry.name !== "string" ||
      !entry.name.trim() || entry.name.includes("\0") || Array.from(entry.name).length > 128 ||
      typeof entry.bound !== "boolean" || typeof entry.current !== "boolean" || typeof entry.beichen_available !== "boolean" ||
      typeof entry.workbench_available !== "boolean") {
      return unconfirmed();
    }
    const registration_status = registrationStates.find((state) => state === entry.registration_status);
    if (!registration_status || entry.current !== (entry.bound && registration_status === "current") ||
      (!entry.current && (entry.workbench_available || entry.beichen_available))) return unconfirmed();
    seen.add(entry.slot);
    return { slot: entry.slot, name: entry.name, bound: entry.bound, current: entry.current, registration_status,
      beichen_available: entry.beichen_available, workbench_available: entry.workbench_available };
  });
}

export function readProjectPluginSkillPending(value: unknown, projectId: string, pluginId: string): ProjectPluginSkillOperation {
  if (!record(value) || !record(value.request)) return unconfirmed();
  const { action, request } = value;
  if (request.project_id !== projectId || request.plugin_id !== pluginId || typeof request.mutation_id !== "string" ||
    !/^[a-f0-9]{32}$/u.test(request.mutation_id) || !revision(request.expected_revision)) return unconfirmed();
  const base = { project_id: projectId, plugin_id: pluginId, mutation_id: request.mutation_id, expected_revision: request.expected_revision };
  if (action === "add" && Object.keys(request).length === 4) return { action, request: base };
  if (action === "remove" && Object.keys(request).length === 5 && slot(request.slot)) return { action, request: { ...base, slot: request.slot } };
  return unconfirmed();
}

function mutationOutcome(value: unknown, { action, request }: ProjectPluginSkillOperation): MutationOutcome {
  if (record(value)) {
    if (value.status === "cancelled") return { status: "cancelled" };
    if (value.status === "committed" && value.project_id === request.project_id && value.plugin_id === request.plugin_id &&
      value.mutation_id === request.mutation_id && revision(value.committed_revision) && value.committed_revision > request.expected_revision) {
      return projectPluginCommittedReceipt(action === "remove" ? value.private_material_cleanup : undefined);
    }
  }
  return unconfirmed();
}

export function createProjectPluginSkillRuntime(invoke: Invoke) {
  const call = (action: ProjectPluginSkillOperation["action"] | "receipt", request: object) =>
    invoke(`conversation_framework_project_plugin_skill_${action}`, `conversation.framework.project.plugin.skill.${action}`, request);
  return {
    mutate: async (operation: ProjectPluginSkillOperation): Promise<MutationOutcome> =>
      mutationOutcome(await call(operation.action, operation.request), operation),
    async receipt(operation: ProjectPluginSkillOperation): Promise<ReceiptOutcome> {
      const value = await call("receipt", operation);
      if (record(value) && (value.status === "unknown" || value.status === "pending" || value.status === "rejected")) {
        return { status: value.status };
      }
      return mutationOutcome(value, operation);
    },
  };
}

export type ProjectPluginSkillRuntime = ReturnType<typeof createProjectPluginSkillRuntime>;
