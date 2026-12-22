import { Activity, CheckCircle2, CircleAlert } from "lucide-react";
import type { LlmWorkbenchModelOption, LlmWorkbenchProviderChannelProjection } from "../../../platform/llm-workbench-runtime.js";
import type { PermissionMode } from "../../../platform/workbench-permissions.js";
import { SettingsDiagnostic } from "../settings-diagnostic.js";

export const permissionModeLabels = {
  full: "完全允许操作",
  auto_review: "按风险辅助审批",
  user_approval: "由我审批",
  custom: "自定义",
} as const satisfies Readonly<Record<PermissionMode, string>>;

export const fullApprovalHostCommandNotice = "符合沙盒限制的项目命令可直接执行。沙盒不可用时，命令不会改到沙盒外运行。若明确要求在沙盒外运行，则按当前 Windows 用户权限执行，不再逐次确认。";

export const ROLE_DEFINITIONS = [
  {
    key: "chat",
    label: "对话模型",
    operation: "chat",
    hint: "主智能体与普通对话",
  },
  {
    key: "vision",
    label: "图像理解模型",
    operation: "chat",
    hint: "需要读取图片的任务",
  },
  {
    key: "embedding",
    label: "向量模型（Embedding）",
    operation: "embedding",
    hint: "向量化与检索",
  },
  {
    key: "rerank",
    label: "重排模型（Rerank）",
    operation: "rerank",
    hint: "检索结果重排",
  },
  {
    key: "image_generation",
    label: "图像生成",
    operation: "image_generation",
    hint: "图像生成任务",
  },
  {
    key: "video_generation",
    label: "视频生成",
    operation: "video_generation",
    hint: "视频生成任务",
  },
  {
    key: "speech_to_text",
    label: "语音识别",
    operation: "speech_to_text",
    hint: "语音转文字",
  },
  {
    key: "text_to_speech",
    label: "语音合成",
    operation: "text_to_speech",
    hint: "文字转语音",
  },
] as const;

export type LlmWorkbenchRole = (typeof ROLE_DEFINITIONS)[number]["key"];

export function isApprovalReviewOnly(option: LlmWorkbenchModelOption): boolean {
  return option.capabilities.includes("approval_review_only");
}

export function roleSupportsOption(
  option: LlmWorkbenchModelOption,
  role: (typeof ROLE_DEFINITIONS)[number],
): boolean {
  if (!option.enabled || !option.selectable || isApprovalReviewOnly(option)) return false;
  if (!option.operations.includes(role.operation)) return false;
  return role.key !== "vision" || option.capabilities.includes("vision_input");
}

function statusLabel(option: LlmWorkbenchModelOption): string {
  if (!option.enabled || !option.selectable) return "不可选";
  if (option.health === "healthy") return "可用";
  if (option.health === "degraded") return "降级";
  if (option.health === "unavailable") return "不可用";
  return "状态未知";
}

export function optionDisplayName(option: LlmWorkbenchModelOption): string {
  return option.display_name.trim() || option.model_option_ref;
}

export function optionForSelection(
  options: ReadonlyArray<LlmWorkbenchModelOption>,
  currentRef: string,
  role: (typeof ROLE_DEFINITIONS)[number],
): ReadonlyArray<LlmWorkbenchModelOption> {
  const candidates = options.filter((option) =>
    roleSupportsOption(option, role),
  );
  if (
    currentRef !== "" &&
    !candidates.some((option) => option.model_option_ref === currentRef)
  ) {
    const configured = options.find(
      (option) => option.model_option_ref === currentRef,
    );
    if (configured !== undefined) return [configured, ...candidates];
  }
  return candidates;
}

export function ModelOptionHint({
  option,
}: Readonly<{ option: LlmWorkbenchModelOption }>) {
  return (
    <small className="llm-settings__option-hint">
      {statusLabel(option)} · {option.model_option_ref}
    </small>
  );
}

export function UnavailableConfiguredOption({
  option,
}: Readonly<{ option: LlmWorkbenchModelOption }>) {
  return (
    <option value={option.model_option_ref} disabled>
      {optionDisplayName(option)}（{statusLabel(option)}）
    </option>
  );
}

export function LlmSettingsNotice({
  kind,
  children,
  code,
}: Readonly<{
  kind: "error" | "info" | "success";
  children: string;
  code?: string | null;
}>) {
  return (
    <div
      className={`llm-settings__notice llm-settings__notice--${kind}`}
      role={kind === "error" ? "alert" : "status"}
    >
      {kind === "error" ? (
        <CircleAlert size={15} aria-hidden="true" />
      ) : kind === "success" ? (
        <CheckCircle2 size={15} aria-hidden="true" />
      ) : (
        <Activity size={15} aria-hidden="true" />
      )}
      <div>
        <span>{children}</span>
        <SettingsDiagnostic code={code} />
      </div>
    </div>
  );
}

export function modelRoleDefinition(role: LlmWorkbenchRole) {
  return (
    ROLE_DEFINITIONS.find((item) => item.key === role) ?? ROLE_DEFINITIONS[0]
  );
}

export function providerSupportsRole(
  projection: LlmWorkbenchProviderChannelProjection,
  role: (typeof ROLE_DEFINITIONS)[number],
): boolean {
  if (projection.channel.channel_role === role.key) return true;
  return projection.channel.models.some((model) => {
    if (!model.operations.includes(role.operation)) return false;
    return role.key !== "vision" || model.capabilities.includes("vision_input");
  });
}

export function configuredOptionHint(
  options: ReadonlyArray<LlmWorkbenchModelOption>,
  currentRef: string,
) {
  const option = options.find(
    (candidate) => candidate.model_option_ref === currentRef,
  );
  return option === undefined ? (
    <small className="llm-settings__warning">
      当前引用未在模型目录中返回。
    </small>
  ) : (
    <ModelOptionHint option={option} />
  );
}
