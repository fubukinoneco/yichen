import type { LlmWorkbenchControlSettingsPatch, LlmWorkbenchControlSnapshot, LlmWorkbenchRoleModelDefaults } from "../../../platform/llm-workbench-runtime.js";

const EMPTY_ROLE_DEFAULTS: LlmWorkbenchRoleModelDefaults = {
  chat: null,
  vision: null,
  embedding: null,
  rerank: null,
  image_generation: null,
  video_generation: null,
  speech_to_text: null,
  text_to_speech: null,
};

export type LlmWorkbenchSettingsDraft = Readonly<{
  defaultMainModelRef: string;
  defaultApprovalModelRef: string;
  roleDefaultModelRefs: LlmWorkbenchRoleModelDefaults;
  allowedChildModelRefs: ReadonlyArray<string>;
  childModelSelectionPolicy: "main-agent-choice" | "controller-preferred-order";
  defaultReasoningOptionRef: string;
  activeMainSlots: number;
  childSlotsPerMain: number;
  compressionTargetTokens: number;
  agentNameDisplayLocale: "zh-CN" | "en";
}>;

export type EditableSettingsSection = "models" | "execution" | "agents";

export function sameChildren(a: LlmWorkbenchSettingsDraft, b: LlmWorkbenchSettingsDraft): boolean {
  return a.allowedChildModelRefs.length === b.allowedChildModelRefs.length &&
    a.allowedChildModelRefs.every((ref, index) => ref === b.allowedChildModelRefs[index]);
}

const roles = Object.keys(EMPTY_ROLE_DEFAULTS) as Array<keyof LlmWorkbenchRoleModelDefaults>;
const sameRoles = (a: LlmWorkbenchSettingsDraft, b: LlmWorkbenchSettingsDraft) =>
  roles.every((role) => a.roleDefaultModelRefs[role] === b.roleDefaultModelRefs[role]);

export function isLlmWorkbenchSectionDirty(
  draft: LlmWorkbenchSettingsDraft,
  baseline: LlmWorkbenchSettingsDraft,
  section: EditableSettingsSection,
): boolean {
  if (section === "models") {
    return draft.defaultMainModelRef !== baseline.defaultMainModelRef ||
      draft.defaultApprovalModelRef !== baseline.defaultApprovalModelRef ||
      !sameChildren(draft, baseline) ||
      !sameRoles(draft, baseline);
  }
  if (section === "agents") {
    return draft.agentNameDisplayLocale !== baseline.agentNameDisplayLocale;
  }
  return draft.activeMainSlots !== baseline.activeMainSlots ||
    draft.childSlotsPerMain !== baseline.childSlotsPerMain ||
    draft.compressionTargetTokens !== baseline.compressionTargetTokens;
}

export function llmWorkbenchDraft(
  snapshot: LlmWorkbenchControlSnapshot,
): LlmWorkbenchSettingsDraft | null {
  if (snapshot.model_settings === null) return null;
  return {
    defaultMainModelRef: snapshot.model_settings.default_main_model_ref ?? "",
    defaultApprovalModelRef: snapshot.model_settings.default_approval_model_ref ?? "",
    roleDefaultModelRefs: {
      ...EMPTY_ROLE_DEFAULTS,
      ...snapshot.model_settings.role_default_model_refs,
    },
    allowedChildModelRefs: snapshot.model_settings.allowed_child_model_refs,
    childModelSelectionPolicy:
      snapshot.model_settings.child_model_selection_policy,
    defaultReasoningOptionRef:
      snapshot.model_settings.default_reasoning_option_ref,
    activeMainSlots: snapshot.settings.active_main_slots,
    childSlotsPerMain: snapshot.settings.child_slots_per_main,
    compressionTargetTokens: snapshot.settings.compression_target_tokens,
    agentNameDisplayLocale: snapshot.settings.agent_name_display_locale,
  };
}

export function llmWorkbenchPatch(
  draft: LlmWorkbenchSettingsDraft,
): LlmWorkbenchControlSettingsPatch {
  return {
    default_main_model_ref: draft.defaultMainModelRef || null,
    default_approval_model_ref: draft.defaultApprovalModelRef || null,
    role_default_model_refs: draft.roleDefaultModelRefs,
    allowed_child_model_refs: draft.allowedChildModelRefs,
    child_model_selection_policy: draft.childModelSelectionPolicy,
    default_reasoning_option_ref: draft.defaultReasoningOptionRef,
    active_main_slots: draft.activeMainSlots,
    child_slots_per_main: draft.childSlotsPerMain,
    compression_target_tokens: draft.compressionTargetTokens,
    agent_name_display_locale: draft.agentNameDisplayLocale,
  };
}

export function llmWorkbenchSectionPatch(
  draft: LlmWorkbenchSettingsDraft,
  section: EditableSettingsSection,
  baseline?: LlmWorkbenchSettingsDraft,
): LlmWorkbenchControlSettingsPatch {
  if (section === "models") return {
    ...(baseline?.defaultMainModelRef === draft.defaultMainModelRef
      ? {} : { default_main_model_ref: draft.defaultMainModelRef || null }),
    ...(baseline?.defaultApprovalModelRef === draft.defaultApprovalModelRef
      ? {} : { default_approval_model_ref: draft.defaultApprovalModelRef || null }),
    ...(baseline !== undefined && sameRoles(draft, baseline) ? {} : { role_default_model_refs: draft.roleDefaultModelRefs }),
    ...(baseline !== undefined && sameChildren(draft, baseline) ? {} : { allowed_child_model_refs: draft.allowedChildModelRefs }),
  };
  if (section === "agents") return {
    agent_name_display_locale: draft.agentNameDisplayLocale,
  };
  return {
    active_main_slots: draft.activeMainSlots,
    child_slots_per_main: draft.childSlotsPerMain,
    compression_target_tokens: draft.compressionTargetTokens,
  };
}

// An explicit reread keeps only the user's edits, not stale grants or roles from the old snapshot.
export function rebaseLlmWorkbenchDraft(
  draft: LlmWorkbenchSettingsDraft, before: LlmWorkbenchSettingsDraft, next: LlmWorkbenchSettingsDraft,
): LlmWorkbenchSettingsDraft {
  const roleDefaultModelRefs = { ...next.roleDefaultModelRefs };
  for (const role of roles) {
    if (draft.roleDefaultModelRefs[role] !== before.roleDefaultModelRefs[role]) roleDefaultModelRefs[role] = draft.roleDefaultModelRefs[role];
  }
  const previous = new Set(before.allowedChildModelRefs);
  const desired = new Set(draft.allowedChildModelRefs);
  const allowed = new Set(next.allowedChildModelRefs.filter((ref) => !previous.has(ref) || desired.has(ref)));
  for (const ref of desired) if (!previous.has(ref)) allowed.add(ref);
  return {
    ...next, roleDefaultModelRefs, allowedChildModelRefs: [...allowed],
    defaultMainModelRef: draft.defaultMainModelRef === before.defaultMainModelRef ? next.defaultMainModelRef : draft.defaultMainModelRef,
    defaultApprovalModelRef: draft.defaultApprovalModelRef === before.defaultApprovalModelRef ? next.defaultApprovalModelRef : draft.defaultApprovalModelRef,
    activeMainSlots: draft.activeMainSlots === before.activeMainSlots ? next.activeMainSlots : draft.activeMainSlots,
    childSlotsPerMain: draft.childSlotsPerMain === before.childSlotsPerMain ? next.childSlotsPerMain : draft.childSlotsPerMain,
    compressionTargetTokens: draft.compressionTargetTokens === before.compressionTargetTokens ? next.compressionTargetTokens : draft.compressionTargetTokens,
    agentNameDisplayLocale: draft.agentNameDisplayLocale === before.agentNameDisplayLocale ? next.agentNameDisplayLocale : draft.agentNameDisplayLocale,
  };
}

export function mergeLlmWorkbenchSection(
  base: LlmWorkbenchSettingsDraft,
  source: LlmWorkbenchSettingsDraft,
  section: EditableSettingsSection,
): LlmWorkbenchSettingsDraft {
  if (section === "models") return {
    ...base,
    defaultMainModelRef: source.defaultMainModelRef,
    defaultApprovalModelRef: source.defaultApprovalModelRef,
    roleDefaultModelRefs: source.roleDefaultModelRefs,
    allowedChildModelRefs: source.allowedChildModelRefs,
  };
  if (section === "agents") return {
    ...base,
    agentNameDisplayLocale: source.agentNameDisplayLocale,
  };
  return {
    ...base,
    activeMainSlots: source.activeMainSlots,
    childSlotsPerMain: source.childSlotsPerMain,
    compressionTargetTokens: source.compressionTargetTokens,
  };
}
