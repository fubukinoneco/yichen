import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export const designClassroomTemplateId = "classroom-lesson";
export const designTemplateLimit = 16;
export const designTemplateNameLimit = 60;
export const designTemplatePromptLimit = 4096;
export const designRightWidthRange = { min: 20, max: 54 } as const;
export const designZoomPercentages = [80, 90, 100, 110, 125, 150] as const;

export type DesignZoomPercent = (typeof designZoomPercentages)[number];
export type DesignTemplate = Readonly<{ id: string; name: string; prompt: string }>;
export type DesignViewSettings = Readonly<{ right_width_percent: number; default_zoom_percent: DesignZoomPercent }>;
export const defaultDesignView: DesignViewSettings = { right_width_percent: 30, default_zoom_percent: 100 };
export type DesignSettingsValues = Readonly<{
  active_template_id: string;
  templates: readonly DesignTemplate[];
  view: DesignViewSettings;
}>;
export type DesignSettings = DesignSettingsValues & Readonly<{ revision: number }>;
export type DesignSettingsSnapshot = Readonly<{ settings: DesignSettings; default_template: DesignTemplate }>;
export type DesignSettingsRuntime = Readonly<{
  read: () => Promise<DesignSettingsSnapshot>;
  save: (expectedRevision: number, next: DesignSettingsValues) => Promise<DesignSettingsSnapshot>;
}>;

type Invoke = (command: string, operation: string, payload: unknown) => Promise<unknown>;
const templateId = /^(?:classroom-lesson|[a-f0-9]{32}|[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/u;
const invalidNameText = /[\u0000-\u001f\u007f\ud800-\udfff\ufeff]/u;
const invalidPromptText = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f\ud800-\udfff\ufeff]/u;
const utf8 = new TextEncoder();

export function normalizeDesignTemplateName(name: string): string {
  return name.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
}

export function designTemplateNameValid(name: string): boolean {
  const length = [...normalizeDesignTemplateName(name)].length;
  return length > 0 && length <= designTemplateNameLimit && !invalidNameText.test(name);
}

export function designTemplatePromptBytes(prompt: string): number {
  return utf8.encode(prompt).length;
}

export function designTemplatePromptValid(prompt: string): boolean {
  return prompt.length <= designTemplatePromptLimit && !invalidPromptText.test(prompt) &&
    designTemplatePromptBytes(prompt) <= designTemplatePromptLimit;
}

export function isDesignZoomPercent(value: unknown): value is DesignZoomPercent {
  return designZoomPercentages.some((zoom) => zoom === value);
}

export function sameDesignSettings(a: DesignSettingsValues, b: DesignSettingsValues): boolean {
  return a.active_template_id === b.active_template_id && a.view.right_width_percent === b.view.right_width_percent &&
    a.view.default_zoom_percent === b.view.default_zoom_percent && a.templates.length === b.templates.length &&
    a.templates.every((template, index) => {
      const other = b.templates[index];
      return other?.id === template.id && other.name === template.name && other.prompt === template.prompt;
    });
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function validRevision(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function readTemplate(value: unknown): DesignTemplate | null {
  return object(value) && typeof value.id === "string" && templateId.test(value.id) &&
    typeof value.name === "string" && designTemplateNameValid(value.name) &&
    typeof value.prompt === "string" && designTemplatePromptValid(value.prompt)
    ? { id: value.id, name: normalizeDesignTemplateName(value.name), prompt: value.prompt } : null;
}

function readValues(value: unknown): DesignSettingsValues | null {
  if (!object(value) || !Array.isArray(value.templates) || value.templates.length < 1 ||
      value.templates.length > designTemplateLimit || typeof value.active_template_id !== "string" ||
      !object(value.view)) return null;
  const { right_width_percent, default_zoom_percent } = value.view;
  if (typeof right_width_percent !== "number" || !Number.isInteger(right_width_percent) ||
      right_width_percent < designRightWidthRange.min || right_width_percent > designRightWidthRange.max ||
      !isDesignZoomPercent(default_zoom_percent)) return null;
  const templates: DesignTemplate[] = [];
  const ids = new Set<string>();
  for (const candidate of value.templates) {
    const template = readTemplate(candidate);
    if (template === null || ids.has(template.id)) return null;
    ids.add(template.id);
    templates.push(template);
  }
  if (!ids.has(designClassroomTemplateId) || !ids.has(value.active_template_id)) return null;
  return { templates, active_template_id: value.active_template_id, view: { right_width_percent, default_zoom_percent } };
}

function invalidResponse(): never {
  throw new DesktopRuntimeError("conversation.framework.design_settings_response_unconfirmed", "");
}

function checked(value: unknown): DesignSettingsSnapshot {
  if (!object(value) || !object(value.settings) || !validRevision(value.settings.revision)) return invalidResponse();
  const settings = readValues(value.settings);
  const original = readTemplate(value.default_template);
  if (settings === null || original?.id !== designClassroomTemplateId) return invalidResponse();
  return { settings: { ...settings, revision: value.settings.revision }, default_template: original };
}

export function createInteractiveDesignSettingsRuntime(invoke: Invoke): DesignSettingsRuntime {
  const request = async (action: "get" | "save", payload: unknown) => checked(
    await invoke(`conversation_framework_design_settings_${action}`, `conversation.framework.design.settings.${action}`, payload));
  return {
    read: () => request("get", {}),
    async save(expected_revision, next) {
      const values = readValues(next);
      if (!validRevision(expected_revision) || values === null) {
        throw new DesktopRuntimeError("conversation.framework.request_invalid", "");
      }
      const result = await request("save", { expected_revision, ...values });
      if (result.settings.revision < expected_revision || result.settings.revision > expected_revision + 1 ||
          !sameDesignSettings(result.settings, values)) return invalidResponse();
      return result;
    },
  };
}

export const interactiveDesignSettingsRuntime = createInteractiveDesignSettingsRuntime(invokeDesktopCommand);
