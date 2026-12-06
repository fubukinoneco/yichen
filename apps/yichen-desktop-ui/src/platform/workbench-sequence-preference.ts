import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type SequencePreference = Readonly<{ enabled: boolean; revision: number }>;
export type SequencePreferenceRuntime = Readonly<{
  read: () => Promise<SequencePreference>;
  write: (enabled: boolean, expectedRevision: number) => Promise<SequencePreference>;
}>;
type Invoke = <Request>(name: string, operation: string, request: Request) => Promise<unknown>;
function checked(value: unknown): SequencePreference {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new DesktopRuntimeError("sequence.preference_unconfirmed", "");
  const item = value as Record<string, unknown>;
  if (typeof item.enabled !== "boolean" || !Number.isSafeInteger(item.revision) || (item.revision as number) < 0)
    throw new DesktopRuntimeError("sequence.preference_unconfirmed", "");
  return { enabled: item.enabled, revision: item.revision as number };
}
export function createSequencePreferenceRuntime(invoke: Invoke): SequencePreferenceRuntime {
  return {
    read: async () => checked(await invoke("conversation_framework_sequence_preferences_get", "conversation.framework.sequence.preferences.get", {})),
    write: async (enabled, expectedRevision) => {
      const result = checked(await invoke("conversation_framework_sequence_preferences_set", "conversation.framework.sequence.preferences.set",
        { enabled, expected_revision: expectedRevision }));
      if (result.enabled !== enabled || result.revision < expectedRevision || result.revision > expectedRevision + 1)
        throw new DesktopRuntimeError("sequence.preference_unconfirmed", "");
      return result;
    },
  };
}
export const sequencePreferenceRuntime = createSequencePreferenceRuntime(invokeDesktopCommand);
