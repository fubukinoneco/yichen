import { llmWorkbenchErrorText } from "../../../core/runtime-error-text.js";
import type { LlmWorkbenchProviderChannel, LlmWorkbenchProviderChannelProjection } from "../../../platform/llm-workbench-runtime.js";

export type ProviderModelDraft = Readonly<{
  draft_key: string;
  model_id: string;
  provider_model: string;
  operations: ReadonlyArray<string>;
  structuredOutput: boolean;
  capabilitiesText: string;
  default_parameters: Readonly<Record<string, unknown>>;
  defaultParametersText: string;
  contextWindowText?: string;
  contextWindowSourceModelId?: string;
}>;

export type ProviderChannelDraft = Readonly<{
  channel_id: string;
  provider_id: string;
  adapter: string;
  channel_role: string;
  system_managed: boolean;
  enabled: boolean;
  native_web_search_enabled: boolean;
  base_url: string;
  auth_kind: "none" | "bearer";
  max_concurrent: number;
  headers: Readonly<Record<string, string>>;
  headersText: string;
  models: ReadonlyArray<ProviderModelDraft>;
  options: Readonly<Record<string, unknown>>;
  optionsText: string;
}>;

export const CHANNEL_ROLE_OPTIONS = [
  ["chat", "对话服务"],
  ["vision", "图像理解服务"],
  ["embedding", "向量化服务（Embedding）"],
  ["rerank", "搜索结果重排服务（Rerank）"],
  ["image_generation", "图像生成服务"],
  ["video_generation", "视频生成服务"],
  ["speech_to_text", "语音识别服务"],
  ["text_to_speech", "语音合成服务"],
] as const;

export type ProviderChannelRole = (typeof CHANNEL_ROLE_OPTIONS)[number][0] | "ocr";
export type ProviderProfile = "workbench" | "beichen";

export const MODEL_OPERATION_OPTIONS = [
  ["chat", "对话"],
  ["embedding", "向量化"],
  ["rerank", "重排"],
  ["image_generation", "图像生成"],
  ["video_generation", "视频生成"],
  ["speech_to_text", "语音识别"],
  ["text_to_speech", "语音合成"],
] as const;

let providerModelDraftSequence = 0;
const STRUCTURED_OUTPUT = "structured_output";

export function declaredProviderModelCapabilities(model: ProviderModelDraft): string[] {
  return [...new Set([
    ...model.capabilitiesText.split(",").map((value) => value.trim())
      .filter((value) => value !== "" && (value !== STRUCTURED_OUTPUT || model.operations.includes("chat"))),
    ...(model.structuredOutput ? [STRUCTURED_OUTPUT] : []),
  ])];
}

export function structuredOutputControl(model: ProviderModelDraft, enabled: boolean) {
  const tags = model.capabilitiesText.split(",");
  return {
    structuredOutput: enabled,
    capabilitiesText: tags.some((tag) => tag.trim() === STRUCTURED_OUTPUT)
      ? tags.map((tag) => tag.trim()).filter((tag) => tag && tag !== STRUCTURED_OUTPUT).join(", ")
      : model.capabilitiesText,
  };
}

export class ProviderDraftValidationError extends Error {}

const MODEL_CONTEXT_WINDOWS = "model_context_window_tokens";
export const BEICHEN_CONTEXT_WINDOW_MIN = 128;
export const BEICHEN_CONTEXT_WINDOW_MAX = 2_000_000;

function contextWindowTokens(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) &&
    value >= BEICHEN_CONTEXT_WINDOW_MIN && value <= BEICHEN_CONTEXT_WINDOW_MAX ? value : null;
}

export function beichenContextWindowTextValue(text: string): number | null {
  return /^\d+$/u.test(text.trim()) ? contextWindowTokens(Number(text)) : null;
}

export function beichenContextWindowOptions(options: Readonly<Record<string, unknown>> | null) {
  const windows = options?.[MODEL_CONTEXT_WINDOWS];
  const entries = options === null ? null : windows === undefined ? {} :
    typeof windows === "object" && windows !== null && !Array.isArray(windows)
      ? windows as Readonly<Record<string, unknown>> : null;
  const legacy = [options?.context_window_tokens, options?.context_window]
    .map(contextWindowTokens).filter((value) => value !== null);
  return { entries, inherited: legacy.length > 0 ? Math.min(...legacy) : null };
}

function configuredWindow(entries: Readonly<Record<string, unknown>>, id: string): number | null {
  return Object.hasOwn(entries, id) ? contextWindowTokens(entries[id]) : null;
}

export function beichenModelWindowValue(entries: Readonly<Record<string, unknown>> | null, model: ProviderModelDraft): string {
  if (model.contextWindowText !== undefined) return model.contextWindowText;
  if (entries === null) return "";
  const id = model.model_id.trim();
  const source = model.contextWindowSourceModelId;
  const saved = Object.hasOwn(entries, id) ? configuredWindow(entries, id) :
    source === undefined ? null : configuredWindow(entries, source);
  return saved === null ? "" : String(saved);
}

function applyBeichenContextWindows(options: Record<string, unknown>, models: readonly ProviderModelDraft[],
  previousModels: LlmWorkbenchProviderChannel["models"]) {
  const edits = models.filter((model) => model.operations.includes("chat"));
  const { entries } = beichenContextWindowOptions(options);
  if (entries === null) {
    if (edits.some((model) => model.contextWindowText !== undefined)) {
      throw new ProviderDraftValidationError("连接高级参数（JSON）中的模型上下文窗口配置不是对象。");
    }
    return;
  }
  const values = new Map(Object.entries(entries));
  const ids = new Set(models.map((model) => model.model_id.trim()));
  let changed = false;
  // Only remove an entry that belonged to a model removed or renamed in this draft.
  for (const model of previousModels) {
    if (model.operations.includes("chat") && !ids.has(model.model_id) && configuredWindow(entries, model.model_id) !== null) {
      changed = values.delete(model.model_id) || changed;
    }
  }
  for (const model of edits) {
    const id = model.model_id.trim();
    const text = model.contextWindowText;
    if (text !== undefined) {
      if (text.trim() === "") {
        changed = values.delete(id) || changed;
        continue;
      }
      if (!id) throw new ProviderDraftValidationError("请先为上下文窗口填写模型 ID。");
      const tokens = beichenContextWindowTextValue(text);
      if (tokens === null) {
        throw new ProviderDraftValidationError(`模型 ${id} 的上下文窗口必须是 ${BEICHEN_CONTEXT_WINDOW_MIN} 到 ${BEICHEN_CONTEXT_WINDOW_MAX} 之间的整数。`);
      }
      if (values.get(id) !== tokens) {
        values.set(id, tokens);
        changed = true;
      }
    } else if (id && model.contextWindowSourceModelId !== undefined && id !== model.contextWindowSourceModelId && !values.has(id)) {
      const tokens = configuredWindow(entries, model.contextWindowSourceModelId);
      if (tokens !== null) {
        values.set(id, tokens);
        changed = true;
      }
    }
  }
  if (changed) {
    if (values.size === 0) delete options[MODEL_CONTEXT_WINDOWS];
    else options[MODEL_CONTEXT_WINDOWS] = Object.fromEntries(values);
  }
}

export function emptyProviderModelDraft(operation = "chat"): ProviderModelDraft {
  providerModelDraftSequence += 1;
  return {
    draft_key: `new-model-${providerModelDraftSequence}`,
    model_id: "",
    provider_model: "",
    operations: [operation],
    structuredOutput: false,
    capabilitiesText: "",
    default_parameters: {},
    defaultParametersText: "{}",
  };
}

export function formattedJsonObject(value: Readonly<Record<string, unknown>>): string {
  return JSON.stringify(value, null, 2);
}

export function parseProviderJsonObject(
  value: string,
  label: string,
): Record<string, unknown> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    throw new ProviderDraftValidationError(`${label}必须是有效的 JSON 对象`);
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new ProviderDraftValidationError(`${label}必须是 JSON 对象`);
  }
  return parsed as Record<string, unknown>;
}

function parseProviderHeaders(value: string): Record<string, string> {
  const parsed = parseProviderJsonObject(value, "Headers");
  if (Object.values(parsed).some((item) => typeof item !== "string")) {
    throw new ProviderDraftValidationError("请求头的名称和值都必须是字符串");
  }
  return parsed as Record<string, string>;
}

const OUTPUT_LIMIT_PARAMETER_KEYS = new Set([
  "max_tokens",
  "max_completion_tokens",
  "max_output_tokens",
  "num_predict",
]);

export function parseProviderModelDefaultParameters(
  value: string,
): Record<string, unknown> {
  const parsed = parseProviderJsonObject(value, "模型默认参数");
  const ignoredOutputLimit = Object.keys(parsed).find((key) =>
    OUTPUT_LIMIT_PARAMETER_KEYS.has(key),
  );
  if (ignoredOutputLimit !== undefined) {
    throw new ProviderDraftValidationError(
      `${ignoredOutputLimit} 不属于工作台设置；上下文可在“运行与并发”中设置`,
    );
  }
  return parsed;
}

export function providerModelSupportsRole(
  model: ProviderModelDraft,
  role: Readonly<{ key: string; operation: string }>,
): boolean {
  if (model.draft_key.startsWith("new-model-")) return true;
  if (!model.operations.includes(role.operation)) return false;
  if (role.key !== "vision") return true;
  return model.capabilitiesText
    .split(",")
    .some((capability) => capability.trim() === "vision_input");
}

export function providerChannelDraft(
  projection: LlmWorkbenchProviderChannelProjection,
  profile: ProviderProfile = "workbench",
): ProviderChannelDraft {
  return {
    ...projection.channel,
    headersText: formattedJsonObject(projection.channel.headers),
    optionsText: formattedJsonObject(projection.channel.options),
    models: projection.channel.models.map((model, index) => ({
      draft_key: `existing-${projection.channel.channel_id}-${index}`,
      ...model,
      ...(profile === "beichen" && model.operations.includes("chat") ? { contextWindowSourceModelId: model.model_id } : {}),
      structuredOutput: model.capabilities.includes(STRUCTURED_OUTPUT),
      capabilitiesText: model.capabilities.filter((capability) => capability !== STRUCTURED_OUTPUT).join(", "),
      defaultParametersText: formattedJsonObject(model.default_parameters),
    })),
  };
}

export function emptyProviderChannelDraft(channelRole = "chat"): ProviderChannelDraft {
  return {
    channel_id: "",
    provider_id: "",
    adapter: "openai",
    channel_role: channelRole,
    system_managed: false,
    enabled: false,
    native_web_search_enabled: false,
    base_url: "",
    auth_kind: "bearer",
    max_concurrent: 1,
    headers: {},
    headersText: "{}",
    models: [],
    options: {},
    optionsText: "{}",
  };
}

export function providerChannelPayload(
  draft: ProviderChannelDraft,
  profile: ProviderProfile = "workbench",
  previousModels: LlmWorkbenchProviderChannel["models"] = [],
): LlmWorkbenchProviderChannel {
  const channel = {
    channel_id: draft.channel_id.trim(),
    provider_id: draft.provider_id.trim(),
    adapter: draft.adapter.trim(),
    channel_role: draft.channel_role,
    system_managed: draft.system_managed,
    enabled: draft.enabled,
    native_web_search_enabled: draft.native_web_search_enabled,
    base_url: draft.base_url.trim(),
    auth_kind: draft.auth_kind,
    max_concurrent: draft.max_concurrent,
    headers: parseProviderHeaders(draft.headersText),
    models: draft.models.map((model) => ({
      model_id: model.model_id.trim(),
      provider_model: model.provider_model.trim(),
      operations: model.operations,
      capabilities: declaredProviderModelCapabilities(model),
      default_parameters: profile === "beichen"
        ? parseProviderJsonObject(model.defaultParametersText, "模型默认参数")
        : parseProviderModelDefaultParameters(model.defaultParametersText),
    })),
    options: parseProviderJsonObject(draft.optionsText, "连接高级参数"),
  };
  if (profile === "beichen") {
    if (channel.channel_role === "chat") applyBeichenContextWindows(channel.options, draft.models, previousModels);
    return channel;
  }
  if (channel.adapter !== "openai") return channel;

  const variant = channel.options.api_variant;
  const automatic = variant === undefined || variant === null;
  if (!automatic && variant !== "responses" && variant !== "openai_chat_completions")
    return channel; // Let the authority reject invalid explicit values.

  // Match ChannelConfig's persisted form before the publication identity check.
  const endpoint = channel.base_url.replace(/\/+$/u, "").toLowerCase();
  if (endpoint === "https://ark.cn-beijing.volces.com/api/coding/v3") {
    channel.options.api_variant = "openai_chat_completions";
  } else if (automatic) {
    channel.options.api_variant = endpoint === "https://api.openai.com/v1"
      ? "responses"
      : "openai_chat_completions";
  }
  return channel;
}

export function validateProviderChannelInput(
  channel: LlmWorkbenchProviderChannel,
): void {
  for (const [value, label] of [
    [channel.channel_id, "连接 ID"],
    [channel.provider_id, "服务商 ID"],
  ] as const) {
    if (!value) throw new ProviderDraftValidationError(`请填写${label}。`);
    if (!/^[\x21-\x7e]{1,128}$/u.test(value)) {
      throw new ProviderDraftValidationError(
        `${label}必须是 1 到 128 个不含空格的 ASCII 字符。`,
      );
    }
  }
  if (!channel.adapter) {
    throw new ProviderDraftValidationError("请填写适配器。");
  }
  if (!channel.base_url) {
    throw new ProviderDraftValidationError("请填写 API 地址（Base URL）。");
  }
  let endpoint: URL;
  try {
    endpoint = new URL(channel.base_url);
  } catch {
    throw new ProviderDraftValidationError(
      llmWorkbenchErrorText("llm.workbench.providers.base_url_invalid", ""),
    );
  }
  if (
    Array.from(channel.base_url).length > 2048 ||
    !["http:", "https:"].includes(endpoint.protocol) ||
    !endpoint.hostname ||
    endpoint.username ||
    endpoint.password ||
    endpoint.search ||
    endpoint.hash
  ) {
    throw new ProviderDraftValidationError(
      llmWorkbenchErrorText("llm.workbench.providers.base_url_invalid", ""),
    );
  }
  if (
    channel.auth_kind === "bearer" &&
    endpoint.protocol !== "https:" &&
    endpoint.hostname !== "localhost" &&
    endpoint.hostname !== "[::1]" &&
    !/^127\.\d+\.\d+\.\d+$/u.test(endpoint.hostname)
  ) {
    throw new ProviderDraftValidationError(
      llmWorkbenchErrorText("llm.workbench.providers.base_url_insecure", ""),
    );
  }
  if (
    !Number.isSafeInteger(channel.max_concurrent) ||
    channel.max_concurrent < 1 ||
    channel.max_concurrent > 32
  ) {
    throw new ProviderDraftValidationError(
      llmWorkbenchErrorText("llm.workbench.providers.concurrency_invalid", ""),
    );
  }
  if (channel.enabled && channel.models.length === 0) {
    throw new ProviderDraftValidationError(
      llmWorkbenchErrorText("llm.workbench.providers.models_required", ""),
    );
  }
  const modelIds = new Set<string>();
  for (const [index, model] of channel.models.entries()) {
    const label = `模型 ${index + 1}`;
    if (!model.model_id) {
      throw new ProviderDraftValidationError(`${label}没有填写模型 ID。`);
    }
    if (!/^[\x21-\x7e]{1,128}$/u.test(model.model_id)) {
      throw new ProviderDraftValidationError(
        `${label}的模型 ID 必须是 1 到 128 个不含空格的 ASCII 字符。`,
      );
    }
    if (!model.provider_model) {
      throw new ProviderDraftValidationError(`${label}没有填写服务商模型名。`);
    }
    if (Array.from(model.provider_model).length > 256) {
      throw new ProviderDraftValidationError(
        `${label}的服务商模型名不能超过 256 个字符。`,
      );
    }
    if (model.operations.length === 0) {
      throw new ProviderDraftValidationError(
        `${label}至少需要选择一种支持的操作。`,
      );
    }
    if (modelIds.has(model.model_id)) {
      throw new ProviderDraftValidationError(
        llmWorkbenchErrorText("llm.workbench.providers.models_duplicate", ""),
      );
    }
    modelIds.add(model.model_id);
  }
}

export function providerErrorText(error: unknown): string {
  const code =
    typeof error === "object" && error !== null && "code" in error
      ? String((error as { code?: unknown }).code ?? "")
      : "";
  if (error instanceof ProviderDraftValidationError) return error.message;
  switch (code) {
    case "beichen.channels.revision_conflict": return "服务连接列表已更新，请核对当前配置后重新读取。";
    case "beichen.channels.credential_conflict": return "连接密钥已更新，请核对当前配置后重新读取。";
    case "beichen.channels.channel_operation_unsupported": return "适配器、模型操作或地址与当前服务类型不匹配。";
    case "beichen.channels.channel_invalid": return "服务连接配置无效，请检查地址、适配器和模型参数。";
    case "beichen.channels.credential_invalid": return "密钥格式无效。";
    case "beichen.channels.system_channel_read_only": return "系统连接由本机引擎管理。";
    case "beichen.channels.channel_not_found": return "服务连接已不存在，请重新读取。";
  }
  return llmWorkbenchErrorText(code, "服务连接操作失败，请核对当前状态后重试。");
}
