import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type ProjectPluginSkillLimit = Readonly<{ limit: number; revision: number; minimum: 1; maximum: 8 }>;
export type ProjectPluginSkillLimitRuntime = Readonly<{
  read(): Promise<ProjectPluginSkillLimit>;
  write(limit: number, expectedRevision: number): Promise<ProjectPluginSkillLimit>;
}>;
type Invoke = <Request>(command: string, operation: string, request: Request) => Promise<unknown>;

function unconfirmed(): never {
  throw new DesktopRuntimeError("conversation.framework.project_plugin_skill_limit_unconfirmed", "");
}
function checked(raw: unknown): ProjectPluginSkillLimit {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return unconfirmed();
  const { minimum, maximum, limit, revision } = raw as Record<string, unknown>;
  if (minimum !== 1 || maximum !== 8 || typeof limit !== "number" || !Number.isInteger(limit) ||
    limit < minimum || limit > maximum || typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 0) return unconfirmed();
  return { limit, minimum, maximum, revision };
}

export function createProjectPluginSkillLimitRuntime(invoke: Invoke): ProjectPluginSkillLimitRuntime {
  return {
    read: async () => checked(await invoke("conversation_framework_project_plugin_skill_limit_get",
      "conversation.framework.project.plugin.skill_limit.get", {})),
    async write(limit, expectedRevision) {
      if (!Number.isInteger(limit) || limit < 1 || limit > 8 || !Number.isSafeInteger(expectedRevision) || expectedRevision < 0) return unconfirmed();
      const next = checked(await invoke("conversation_framework_project_plugin_skill_limit_set",
        "conversation.framework.project.plugin.skill_limit.set", { limit, expected_revision: expectedRevision }));
      if (next.limit !== limit || next.revision < expectedRevision || next.revision > expectedRevision + 1) return unconfirmed();
      return next;
    },
  };
}

export const projectPluginSkillLimitRuntime = createProjectPluginSkillLimitRuntime(invokeDesktopCommand);
