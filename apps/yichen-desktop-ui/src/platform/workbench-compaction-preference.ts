import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const DEFAULT_INTERACTIVE_OUTPUT_TOKENS = 32_000;
export type CompactionPreference = Readonly<{ retain_percent: number; max_output_tokens: number; revision: number }>;
export type CompactionPreferenceRuntime = Readonly<{
  read: () => Promise<CompactionPreference>;
  write: (retainPercent: number, maxOutputTokens: number, expectedRevision: number) => Promise<CompactionPreference>;
}>;
type Invoke = <Request>(name: string, operation: string, request: Request) => Promise<unknown>;

export function validCompactionRetention(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= 100;
}

export function validInteractiveOutputTokens(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= DEFAULT_INTERACTIVE_OUTPUT_TOKENS;
}

function unconfirmed() {
  return new DesktopRuntimeError("conversation.framework.compaction_preference_result_unknown", "");
}

function checked(value: unknown, allowLegacy = false): CompactionPreference {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw unconfirmed();
  const { retain_percent, revision, max_output_tokens } = value as Record<string, unknown>;
  const output = allowLegacy && max_output_tokens === undefined ? DEFAULT_INTERACTIVE_OUTPUT_TOKENS : max_output_tokens;
  if (!validCompactionRetention(retain_percent) || typeof revision !== "number" ||
      !Number.isSafeInteger(revision) || revision < 0 || !validInteractiveOutputTokens(output)) throw unconfirmed();
  return { retain_percent, max_output_tokens: output, revision };
}

export function createCompactionPreferenceRuntime(invoke: Invoke): CompactionPreferenceRuntime {
  return {
    read: async () => checked(await invoke("conversation_framework_compaction_preferences_get",
      "conversation.framework.compaction.preferences.get", {}), true),
    write: async (retainPercent, maxOutputTokens, expectedRevision) => {
      const result = checked(await invoke("conversation_framework_compaction_preferences_set",
        "conversation.framework.compaction.preferences.set",
        { retain_percent: retainPercent, max_output_tokens: maxOutputTokens, expected_revision: expectedRevision }));
      if (result.retain_percent !== retainPercent || result.max_output_tokens !== maxOutputTokens || result.revision < expectedRevision ||
          result.revision > expectedRevision + 1) throw unconfirmed();
      return result;
    },
  };
}

export const compactionPreferenceRuntime = createCompactionPreferenceRuntime(invokeDesktopCommand);
