import { ArrowRight, Database } from "lucide-react";
import { useId, type ReactNode } from "react";
import { effectAttributes } from "../../../design/effects.js";
import type { LlmWorkbenchControlSnapshot, LlmWorkbenchModelOption } from "../../../platform/llm-workbench-runtime.js";
import { SettingsGroup, SettingsSaveStatus } from "../shared/settings-primitives.js";
import type { LlmWorkbenchSettingsDraft } from "./control-draft.js";
import { ChildModelPermissions } from "./agents.js";
import type { ChildModelNotesEditor } from "./child-model-notes.js";
import type { WorkbenchVoiceRoleEditor } from "./voice-role-settings.js";
import { ROLE_DEFINITIONS, UnavailableConfiguredOption, configuredOptionHint, optionDisplayName, roleSupportsOption } from "./shared.js";

const bundledReviewerModelId = "qwen3_5_0_8b_q8_0";
const bundledReviewer = `model:local.${bundledReviewerModelId}`;
const bundledReviewerLabel = `内置 ${bundledReviewerModelId}`;
const isBundledReviewer = (option: LlmWorkbenchModelOption) =>
  option.model_option_ref === bundledReviewer && option.capabilities.includes("approval_review_only");
function reviewerIssue(option: LlmWorkbenchModelOption): string | null {
  if (!option.operations.includes("chat")) return "不是对话模型";
  if (option.model_option_ref === bundledReviewer && !isBundledReviewer(option)) return "与内置审批模型标识冲突";
  if (!option.enabled || !option.selectable) return "模型当前不可用";
  return null;
}
const reviewerOption = (option: LlmWorkbenchModelOption) => reviewerIssue(option) === null;
const voiceRoleKeys = ["speech_to_text", "text_to_speech"] as const;
const inheritedVoice = "inherit";

function ModelSetting({ label, options, current, accepts, saving, canClear, emptyLabel = "未配置", onChange, note,
  inheritedLabel, unavailableLabel, missingLabel = "不在目录中", selectionHint, describedBy, hideLabel = false }: Readonly<{
  label: string; options: readonly LlmWorkbenchModelOption[]; current: string;
  accepts: (option: LlmWorkbenchModelOption) => boolean; saving: boolean; canClear: boolean;
  emptyLabel?: string; onChange: (ref: string) => void; note?: string | undefined;
  inheritedLabel?: string;
  unavailableLabel?: (option: LlmWorkbenchModelOption) => string;
  missingLabel?: string;
  selectionHint?: ReactNode;
  describedBy?: string | undefined;
  hideLabel?: boolean;
}>) {
  const id = useId();
  const candidates = options.filter((option) => unavailableLabel !== undefined || accepts(option) || option.model_option_ref === current);
  const selected = current && !(inheritedLabel !== undefined && current === inheritedVoice) ? current : "";
  const hint = selectionHint ?? (selected ? configuredOptionHint(candidates, selected) : note ? <small>{note}</small> : null);
  return <div className="settings-field llm-settings__field llm-settings__model-role" data-compact={hideLabel}>
    <label htmlFor={id} className={hideLabel ? "visually-hidden" : undefined}>{label}</label>
    <div className="llm-settings__model-control">
      <select id={id} value={current} disabled={saving} aria-describedby={[hint === null ? null : `${id}-hint`, describedBy].filter(Boolean).join(" ") || undefined}
        onChange={(event) => onChange(event.target.value)}>
        <option value="" disabled={!canClear}>{emptyLabel}</option>
        {inheritedLabel === undefined ? null : <option value={inheritedVoice}>{inheritedLabel}</option>}
        {selected && !candidates.some((option) => option.model_option_ref === selected) ?
          <option value={selected} disabled>{selected}（{missingLabel}）</option> : null}
        {candidates.map((option) => accepts(option) ?
          <option key={option.model_option_ref} value={option.model_option_ref}>{isBundledReviewer(option)
            ? `${bundledReviewerLabel}（审批专用）` : optionDisplayName(option)}</option> :
          unavailableLabel === undefined ? <UnavailableConfiguredOption key={option.model_option_ref} option={option} /> :
            <option key={option.model_option_ref} value={option.model_option_ref} disabled>{unavailableLabel(option)}</option>)}
      </select>
      {hint === null ? null : <div id={`${id}-hint`}>{hint}</div>}
    </div>
  </div>;
}

export function ModelsSection({ draft, options, snapshot, saving, onUpdate,
  childNotes, voiceRoles, searchSettings, ocrSettings, actions, channelStatus, onOpenApprovalChannels }: Readonly<{
  draft: LlmWorkbenchSettingsDraft;
  options: ReadonlyArray<LlmWorkbenchModelOption>;
  snapshot: LlmWorkbenchControlSnapshot;
  saving: boolean;
  onUpdate: (patch: Partial<LlmWorkbenchSettingsDraft>) => void;
  childNotes?: ChildModelNotesEditor | undefined;
  voiceRoles?: WorkbenchVoiceRoleEditor | undefined;
  searchSettings: ReactNode;
  ocrSettings: ReactNode;
  channelStatus: ReactNode;
  actions: ReactNode;
  onOpenApprovalChannels?: (() => void) | undefined;
}>) {
  const chat = ROLE_DEFINITIONS[0];
  const reviewHelpId = useId();
  const blocked = saving;
  const canEditRoutes = !blocked && snapshot.model_settings !== null;
  const catalogAvailable = snapshot.model_options !== null;
  const reviewOptions = options.filter((option) => option.operations.includes("chat") || option.model_option_ref === draft.defaultApprovalModelRef);
  const selectedReviewer = reviewOptions.find((option) => option.model_option_ref === draft.defaultApprovalModelRef);
  const reviewHint = !catalogAvailable ? "审批模型目录未确认"
    : selectedReviewer !== undefined ? reviewerIssue(selectedReviewer) ?? "可用于审批"
      : draft.defaultApprovalModelRef ? "当前审批模型未在目录中返回"
        : reviewOptions.some(reviewerOption) ? null : "当前目录没有可选的审批模型";
  const showReviewHelp = !reviewOptions.some(reviewerOption);
  return <>
    <SettingsGroup title="工作台默认模型" actions={<div className="llm-settings__model-catalog">
      <Database size={15} aria-hidden="true" />
      {snapshot.model_options === null ? <span>模型目录未确认</span> : <>
        <span>模型设置（星核熔炉） <strong title="模型目录版本">r{snapshot.model_options.catalog_revision}</strong></span>
        <span>{options.filter((option) => roleSupportsOption(option, chat)).length} 个可选对话模型</span>
      </>}
    </div>}>
      <div className="llm-settings__model-default">
        <ModelSetting label="对话模型" options={options} current={draft.defaultMainModelRef} accepts={(option) => roleSupportsOption(option, chat)}
          saving={!canEditRoutes} canClear={false} note="未配置对话默认模型。"
          onChange={(value) => onUpdate({ defaultMainModelRef: value, roleDefaultModelRefs: { ...draft.roleDefaultModelRefs, chat: value || null } })} />
        <ModelSetting label="审批模型" options={reviewOptions}
          current={draft.defaultApprovalModelRef} accepts={reviewerOption}
          describedBy={showReviewHelp ? reviewHelpId : undefined}
          unavailableLabel={(option) => `${isBundledReviewer(option) ? bundledReviewerLabel : optionDisplayName(option)}（${reviewerIssue(option)}）`}
          missingLabel={catalogAvailable ? "不在目录中" : "目录未确认"}
          selectionHint={reviewHint === null ? null : <small className="llm-settings__option-hint">
            {reviewHint}{selectedReviewer === undefined ? "" : ` · ${selectedReviewer.model_option_ref}`}
          </small>}
          saving={!canEditRoutes} canClear emptyLabel="未配置（转人工）"
          onChange={(value) => onUpdate({ defaultApprovalModelRef: value })} />
        <p className="llm-settings__muted llm-settings__review-note">用于“按风险辅助审批”。必须本人批准的操作仍由本人确认。</p>
        {showReviewHelp ? <div className="llm-settings__review-note llm-settings__review-channel">
          <p id={reviewHelpId} className="llm-settings__muted">没有可用的对话模型时，审批由本人确认。</p>
          {onOpenApprovalChannels === undefined ? null : <button type="button" className="settings-button" disabled={blocked}
            onClick={onOpenApprovalChannels} {...effectAttributes("press_feedback")}>
            <ArrowRight size={15} aria-hidden="true" />查看对话服务
          </button>}
        </div> : null}
      </div>
      <div className="llm-settings__role-defaults">
        {ROLE_DEFINITIONS.filter((role) => role.key !== "chat" && (voiceRoles === undefined ||
          role.key !== "speech_to_text" && role.key !== "text_to_speech")).map((role) =>
          <ModelSetting key={role.key} label={role.label} options={options} current={draft.roleDefaultModelRefs[role.key] ?? ""}
            accepts={(option) => roleSupportsOption(option, role)} saving={!canEditRoutes} canClear note={role.hint}
            onChange={(value) => onUpdate({ roleDefaultModelRefs: { ...draft.roleDefaultModelRefs, [role.key]: value || null } })} />)}
      </div>
      {voiceRoles === undefined ? null : <div className="llm-settings__model-voice" role="group" aria-label="工作台语音">
        {voiceRoleKeys.map((key) => {
          const role = ROLE_DEFINITIONS.find((item) => item.key === key)!;
          const choice = voiceRoles.modelChoices[key];
          const stored = draft.roleDefaultModelRefs[key];
          const fallback = stored ?? voiceRoles.defaultModelRefs[key];
          const candidate = options.find((option) => option.model_option_ref === fallback);
          const inheritedHint = `${stored ? "沿用工作台设置" : "沿用模型设置（星核熔炉）"}：${
            !fallback ? "未配置" : !candidate || !roleSupportsOption(candidate, role) ? "当前不可用" : optionDisplayName(candidate)}`;
          const voiceBlocked = blocked || voiceRoles.saving || !voiceRoles.ready;
          return <div className="llm-settings__voice-model" key={key}>
            <label className="llm-settings__child-switch"><input type="checkbox" role="switch" checked={voiceRoles.values[key]}
              disabled={voiceBlocked} onChange={(event) => voiceRoles.update(key, event.target.checked)} />
              <span>启用{role.label}（{key === "speech_to_text" ? "STT" : "TTS"}）</span>
            </label>
            <ModelSetting label={`${role.label}模型`} hideLabel current={choice === undefined ? inheritedVoice : choice ?? ""} options={options}
              accepts={(option) => roleSupportsOption(option, role)} saving={voiceBlocked} canClear
              emptyLabel="不使用模型" inheritedLabel="跟随默认" note={choice === undefined ? inheritedHint : undefined}
              onChange={(value) => voiceRoles.updateModel(key, value === inheritedVoice ? undefined : (value || null))} />
          </div>;
        })}
        {voiceRoles.message === null ? null : <SettingsSaveStatus message={voiceRoles.message}>
          <button type="button" className="settings-button" disabled={blocked || voiceRoles.saving || voiceRoles.loading} onClick={voiceRoles.reload}>重新读取语音</button>
        </SettingsSaveStatus>}
      </div>}
      {ocrSettings}
      {searchSettings}
    </SettingsGroup>
    <SettingsGroup title="子智能体模型许可">
      <ChildModelPermissions {...{ draft, options, onUpdate }} saving={blocked} permissionsDisabled={!canEditRoutes}
        catalogAvailable={snapshot.model_options !== null} notes={childNotes} />
    </SettingsGroup>
    {actions}
    {channelStatus}
  </>;
}
