import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const workbenchVoiceRoles = ["speech_to_text", "text_to_speech"] as const;
export type WorkbenchVoiceRole = (typeof workbenchVoiceRoles)[number];
export type WorkbenchVoiceSwitches = Readonly<Record<WorkbenchVoiceRole, boolean>>;
export type WorkbenchVoiceModelChoices = Readonly<Partial<Record<WorkbenchVoiceRole, string | null>>>;
export type WorkbenchVoiceDefaultModelRefs = Readonly<Record<WorkbenchVoiceRole, string | null>>;

export type WorkbenchVoiceSettingsSnapshot = Readonly<{
  schema_version: "1.0";
  revision: number;
  enabled: WorkbenchVoiceSwitches;
  model_overrides: WorkbenchVoiceModelChoices;
  shared_model_refs: WorkbenchVoiceDefaultModelRefs;
}>;

export type WorkbenchVoiceSettingsRuntime = Readonly<{
  read: () => Promise<WorkbenchVoiceSettingsSnapshot>;
  save: (expectedRevision: number, enabled: WorkbenchVoiceSwitches, choices: WorkbenchVoiceModelChoices) =>
    Promise<WorkbenchVoiceSettingsSnapshot>;
}>;

type Invoke = (command: string, operation: string, payload: unknown) => Promise<unknown>;
const modelRef = /^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$/u;
const object = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const isRoleValue = (value: unknown): value is string | null =>
  value === null || (typeof value === "string" && modelRef.test(value));

function checked(value: unknown): WorkbenchVoiceSettingsSnapshot {
  if (object(value) && value.schema_version === "1.0" && typeof value.revision === "number" &&
      Number.isSafeInteger(value.revision) && value.revision >= 1 &&
      object(value.enabled) && Object.keys(value.enabled).length === 2 &&
      typeof value.enabled.speech_to_text === "boolean" && typeof value.enabled.text_to_speech === "boolean" &&
      object(value.model_overrides) && Object.entries(value.model_overrides).every(([key, ref]) =>
        (key === "speech_to_text" || key === "text_to_speech") && isRoleValue(ref)) &&
      object(value.shared_model_refs) && Object.keys(value.shared_model_refs).length === 2 &&
      isRoleValue(value.shared_model_refs.speech_to_text) && isRoleValue(value.shared_model_refs.text_to_speech)) {
    return {
      schema_version: "1.0", revision: value.revision,
      enabled: { speech_to_text: value.enabled.speech_to_text, text_to_speech: value.enabled.text_to_speech },
      model_overrides: value.model_overrides,
      shared_model_refs: { speech_to_text: value.shared_model_refs.speech_to_text, text_to_speech: value.shared_model_refs.text_to_speech },
    };
  }
  throw new DesktopRuntimeError("llm.interactive.voice.settings_response_unconfirmed", "");
}

export function createWorkbenchVoiceSettingsRuntime(invoke: Invoke): WorkbenchVoiceSettingsRuntime {
  const request = async (verb: "get" | "set", payload: unknown) => checked(
    await invoke(`llm_interactive_voice_settings_${verb}`, `llm.interactive.voice.settings.${verb}`, payload));
  return {
    read: () => request("get", {}),
    save: (expected_revision, enabled, model_overrides) => request("set", { expected_revision, enabled, model_overrides }),
  };
}

export const workbenchVoiceSettingsRuntime = createWorkbenchVoiceSettingsRuntime(invokeDesktopCommand);
