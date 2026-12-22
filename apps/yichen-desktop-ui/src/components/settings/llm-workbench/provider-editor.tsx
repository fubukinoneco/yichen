import { KeyRound, LoaderCircle, Plus, RefreshCw, Save, Trash2, X } from "lucide-react";
import { useId } from "react";
import { effectAttributes } from "../../../design/effects.js";
import type { LlmWorkbenchProviderChannelProjection, LlmWorkbenchRuntimePort } from "../../../platform/llm-workbench-runtime.js";
import { ModelConnectionTestButton } from "../model-connection-test.js";
import { hasOpenAIReasoningProfile, openAIReasoningOptions, readOpenAIReasoning, writeOpenAIReasoning } from "../openai-reasoning.js";
import {
  BEICHEN_CONTEXT_WINDOW_MAX,
  BEICHEN_CONTEXT_WINDOW_MIN,
  CHANNEL_ROLE_OPTIONS,
  MODEL_OPERATION_OPTIONS,
  beichenContextWindowOptions,
  beichenContextWindowTextValue,
  beichenModelWindowValue,
  declaredProviderModelCapabilities,
  emptyProviderModelDraft,
  formattedJsonObject,
  parseProviderJsonObject,
  providerModelSupportsRole,
  structuredOutputControl,
  type ProviderChannelDraft,
  type ProviderModelDraft,
  type ProviderProfile,
} from "./provider-draft.js";

function BeichenModelContextWindow({ model, options, disabled, onChange }: Readonly<{
  model: ProviderModelDraft; options: ReturnType<typeof beichenContextWindowOptions>;
  disabled: boolean; onChange: (text: string) => void;
}>) {
  const id = useId();
  const value = beichenModelWindowValue(options.entries, model);
  const invalid = value.trim() !== "" && beichenContextWindowTextValue(value) === null;
  const inherited = options.inherited?.toLocaleString("zh-CN");
  const detail = options.entries === null ? "连接高级参数（JSON）中的模型上下文窗口配置不是可编辑的对象。"
    : invalid ? `请输入 ${BEICHEN_CONTEXT_WINDOW_MIN} 至 ${BEICHEN_CONTEXT_WINDOW_MAX.toLocaleString("zh-CN")} 的整数。`
      : value.trim() !== "" ? `只限制此连接中的模型，不更改对话窗口。${inherited ? `留空时沿用 ${inherited} Token。` : ""}`
        : inherited ? `沿用连接设置：${inherited} Token。`
          : "选填。已确认的连接上限仍有效；没有连接上限时按对话窗口规划。";
  return <label className="settings-field llm-settings__field llm-settings__field--wide">
    <span id={`${id}-label`}>上下文窗口（Token）</span>
    <input type="text" inputMode="numeric" value={value} placeholder={inherited ? "沿用连接设置" : "未设置"}
      disabled={disabled || options.entries === null} aria-invalid={invalid || undefined}
      aria-labelledby={`${id}-label`} aria-describedby={`${id}-description`}
      onChange={(event) => onChange(event.target.value)} />
    <small id={`${id}-description`}>{detail}</small>
  </label>;
}

function OpenAIReasoningFields({ text, model, disabled, onChange }: Readonly<{
  text: string; model: string; disabled: boolean; onChange: (text: string) => void;
}>) {
  const state = readOpenAIReasoning(text), options = openAIReasoningOptions(model);
  const unavailable = disabled || state.parameters === null;
  const unsupported = hasOpenAIReasoningProfile(model) && !options.includes(state.effort);
  return <div className="llm-settings__model-edit-fields">
    <label className="llm-settings__choice">
      <input type="checkbox" checked={state.enabled} disabled={unavailable}
        onChange={event => onChange(writeOpenAIReasoning(text, event.target.checked, state.effort))} />
      <span><strong>自定义推理强度</strong><small>如果模型不支持此选项，请关闭。关闭后不会发送推理强度参数。</small></span>
    </label>
    <label className="settings-field llm-settings__field"><span>推理强度</span>
      <select value={state.effort} disabled={unavailable || !state.enabled}
        onChange={event => onChange(writeOpenAIReasoning(text, true, event.target.value))}>
        {options.map(effort => <option key={effort} value={effort}>{effort}</option>)}
        {!options.includes(state.effort) ? <option value={state.effort}>当前值：{state.effort}</option> : null}
      </select>
      {state.error ? <small role="alert">{state.error}</small> : null}
      {state.enabled && unsupported ? <small role="alert">请选择此模型支持的推理强度，或关闭自定义推理强度。</small> : null}
    </label>
  </div>;
}

export function ProviderChannelEditor({
  draft,
  projection,
  busy,
  locked,
  reconciliationRequired,
  dirty,
  clearCredential,
  editingNew,
  credentialValue,
  activeRole,
  profile = "workbench",
  onChange,
  onCredentialValue,
  onSave,
  onDelete,
  onClearCredential,
  onReload,
  onCancelNew,
  onTest,
}: Readonly<{
  draft: ProviderChannelDraft;
  projection: LlmWorkbenchProviderChannelProjection | null;
  busy: boolean;
  locked: boolean;
  reconciliationRequired: boolean;
  dirty: boolean;
  clearCredential: boolean;
  editingNew: boolean;
  credentialValue: string;
  activeRole?: Readonly<{ key: string; label: string; operation: string }>;
  profile?: ProviderProfile;
  onChange: (draft: ProviderChannelDraft) => void;
  onCredentialValue: (value: string) => void;
  onSave: () => void;
  onDelete: () => void;
  onClearCredential: () => void;
  onReload: () => void;
  onCancelNew: () => void;
  onTest?: LlmWorkbenchRuntimePort["providerManagementTest"];
}>) {
  const readOnly = projection?.channel.system_managed ?? false;
  const disabled = busy || locked || readOnly;
  const beichen = profile === "beichen";
  const showContextWindow = beichen && draft.channel_role === "chat";
  const hasOpenAIProtocol = draft.adapter.trim() === "openai" &&
    ["chat", "vision"].includes(draft.channel_role);
  let protocolOptions: Record<string, unknown> | null = null;
  if (hasOpenAIProtocol || showContextWindow) {
    try { protocolOptions = parseProviderJsonObject(draft.optionsText, "连接高级参数"); }
    catch { /* Preserve an incomplete advanced draft instead of replacing it. */ }
  }
  const contextWindowOptions = showContextWindow ? beichenContextWindowOptions(protocolOptions) : null;
  const protocolValue = String(protocolOptions?.api_variant ?? "");
  const setDraftValue = <K extends keyof ProviderChannelDraft>(
    field: K,
    value: ProviderChannelDraft[K],
  ) => onChange({ ...draft, [field]: value });

  const updateModel = (index: number, patch: Partial<ProviderModelDraft>) => {
    onChange({
      ...draft,
      models: draft.models.map((model, modelIndex) =>
        modelIndex === index ? { ...model, ...patch } : model,
      ),
    });
  };

  const visibleModelEntries = draft.models
    .map((model, index) => ({ model, index }))
    .filter(
      ({ model }) =>
        beichen || activeRole === undefined ||
        providerModelSupportsRole(model, activeRole),
    );

  return (
    <div className="llm-settings__channel-editor">
      <header className="llm-settings__channel-editor-header">
        <div>
          <h4>{editingNew ? "新增服务连接" : draft.channel_id}</h4>
          <p>
            {readOnly
              ? "系统连接只读，可查看公开模型和连接的 API 密钥状态。"
              : beichen
                ? "连接测试只使用已保存的配置。"
                : "连接配置用于后续创建的智能体；正在执行的步骤不会被中断。"}
          </p>
        </div>
        {editingNew ? (
          <button
            type="button"
            aria-label="取消新增服务连接"
            title="取消新增服务连接"
            onClick={onCancelNew}
            disabled={disabled}
            {...effectAttributes("press_feedback")}
          >
            <X size={16} aria-hidden="true" />
          </button>
        ) : null}
      </header>

      <h4>连接信息</h4>
      <div className="llm-settings__channel-form">
        <label className="settings-field llm-settings__field">
          <span>连接 ID</span>
          <input
            type="text"
            value={draft.channel_id}
            disabled={disabled || !editingNew}
            onChange={(event) =>
              setDraftValue("channel_id", event.target.value)
            }
            spellCheck={false}
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>服务商 ID</span>
          <input
            type="text"
            value={draft.provider_id}
            disabled={disabled}
            onChange={(event) =>
              setDraftValue("provider_id", event.target.value)
            }
            spellCheck={false}
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>适配器</span>
          <input
            type="text"
            value={draft.adapter}
            disabled={disabled}
            onChange={(event) => setDraftValue("adapter", event.target.value)}
            spellCheck={false}
          />
        </label>
        <label className="settings-field llm-settings__field">
          <span>服务类型</span>
          <select
            value={draft.channel_role}
            disabled={disabled || beichen}
            onChange={(event) => {
              const channelRole = event.target.value;
              onChange({
                ...draft,
                channel_role: channelRole,
                ...(channelRole === "chat"
                  ? {}
                  : {
                      enabled: false,
                      native_web_search_enabled: false,
                    }),
              });
            }}
          >
            {CHANNEL_ROLE_OPTIONS.map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label className="settings-field llm-settings__field llm-settings__field--wide">
          <span>API 地址（Base URL）</span>
          <input
            type="url"
            value={draft.base_url}
            disabled={disabled}
            onChange={(event) => setDraftValue("base_url", event.target.value)}
            spellCheck={false}
          />
        </label>
        {hasOpenAIProtocol ? (
          <label className="settings-field llm-settings__field">
            <span>API 类型</span>
            <select
              value={protocolValue}
              disabled={disabled || protocolOptions === null}
              title={protocolOptions === null ? "请先修正连接高级参数中的 JSON" : undefined}
              onChange={(event) => {
                if (protocolOptions === null) return;
                const options = { ...protocolOptions };
                if (event.target.value) options.api_variant = event.target.value;
                else delete options.api_variant;
                setDraftValue("optionsText", formattedJsonObject(options));
              }}
            >
              <option value="">自动（按连接地址）</option>
              <option value="responses">Responses API</option>
              <option value="openai_chat_completions">Chat Completions API</option>
              {!["", "responses", "openai_chat_completions"].includes(protocolValue)
                ? <option value={protocolValue}>当前值：{protocolValue}</option> : null}
            </select>
            <small>OpenAI 官方默认使用 Responses；兼容服务按其支持的接口选择。</small>
          </label>
        ) : null}
        <label className="settings-field llm-settings__field">
          <span>认证方式</span>
          <select
            value={draft.auth_kind}
            disabled={disabled || !editingNew}
            onChange={(event) =>
              setDraftValue(
                "auth_kind",
                event.target.value as "none" | "bearer",
              )
            }
          >
            <option value="bearer">API 密钥（Bearer）</option>
            <option value="none">无需 API 密钥</option>
          </select>
        </label>
        <label className="settings-field llm-settings__field">
          <span>最大并发</span>
          <input
            type="number"
            min={1}
            max={32}
            step={1}
            value={draft.max_concurrent}
            disabled={disabled}
            onChange={(event) => {
              const value = Number(event.target.value);
              if (Number.isSafeInteger(value))
                setDraftValue("max_concurrent", value);
            }}
          />
        </label>
      </div>

      {draft.auth_kind === "bearer" ? (
        <section className="llm-settings__credential-editor">
          <header>
            <div>
              <h4>连接的 API 密钥</h4>
              <p>
                此连接下的模型共用同一个密钥。密钥仅写入安全存储，不属于单个模型配置。
              </p>
            </div>
            <KeyRound size={18} aria-hidden="true" />
          </header>
          <div className="llm-settings__credential-status">
            <span>
              {projection?.credential?.credential_present
                ? `已配置${projection.credential.masked_tail === null ? "" : ` · 末尾 ${projection.credential.masked_tail}`}`
                : "尚未配置"}
            </span>
            {clearCredential ? (
              <small>待清除</small>
            ) : credentialValue ? (
              <small>待更新</small>
            ) : null}
          </div>
          <div className="llm-settings__credential-form">
            <input
              type="password"
              aria-label="连接的 API 密钥"
              value={credentialValue}
              disabled={disabled}
              onChange={(event) => onCredentialValue(event.target.value)}
              placeholder={
                projection?.credential?.credential_present
                  ? "留空保留现有密钥"
                  : "输入连接的 API 密钥"
              }
              autoComplete="new-password"
            />
            {projection?.credential?.credential_present ? (
              <button
                type="button"
                onClick={onClearCredential}
                disabled={disabled}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={15} aria-hidden="true" />
                {clearCredential ? "保留现有密钥" : "清除密钥"}
              </button>
            ) : null}
          </div>
        </section>
      ) : null}

      <div className="llm-settings__channel-flags">
        <label className="llm-settings__choice">
          <input
            type="checkbox"
            checked={draft.native_web_search_enabled}
            disabled={disabled || draft.channel_role !== "chat"}
            onChange={(event) =>
              setDraftValue("native_web_search_enabled", event.target.checked)
            }
          />
          <span>
            <strong>使用模型服务自带的联网搜索</strong>
            <small>此处只记录设置，不会测试搜索是否可用。</small>
          </span>
        </label>
      </div>

      <details className="llm-settings__advanced-editor">
        <summary>连接高级选项</summary>
        <div className="llm-settings__advanced-grid">
          <label className="settings-field llm-settings__field">
            <span>请求头（Headers JSON）</span>
            <textarea
              value={draft.headersText}
              disabled={disabled}
              maxLength={32_768}
              rows={5}
              onChange={(event) =>
                setDraftValue("headersText", event.target.value)
              }
              spellCheck={false}
            />
            <small>不能在这里填写认证信息、Cookie 或控制消息长度和传输方式的请求头。</small>
          </label>
          <label className="settings-field llm-settings__field">
            <span>连接高级参数（JSON）</span>
            <textarea
              value={draft.optionsText}
              disabled={disabled}
              maxLength={32_768}
              rows={5}
              onChange={(event) =>
                setDraftValue("optionsText", event.target.value)
              }
              spellCheck={false}
            />
            <small>{showContextWindow ? "可填写连接扩展和本地规划参数，不可填写敏感信息。"
              : "仅填写服务商要求的扩展选项，不可填写敏感信息。"}</small>
          </label>
        </div>
      </details>

      <section className="llm-settings__models-editor">
        <header>
          <div>
            <h4>此连接下的模型</h4>
            <p>
              {beichen || activeRole === undefined
                ? "连接测试只使用已保存的配置。"
                : `仅显示${activeRole.label}对应的模型。`}
            </p>
          </div>
          <button
            type="button"
            onClick={() =>
              onChange({
                ...draft,
                models: [
                  ...draft.models,
                  emptyProviderModelDraft(activeRole?.operation),
                ],
              })
            }
            disabled={disabled}
            {...effectAttributes("press_feedback")}
          >
            <Plus size={15} aria-hidden="true" />
            添加模型
          </button>
        </header>
        {visibleModelEntries.length === 0 ? (
          <p className="llm-settings__muted">
            {beichen || activeRole === undefined
              ? "尚未添加模型。"
              : `此连接尚未添加${activeRole.label}。`}
          </p>
        ) : (
          <div className="llm-settings__model-edit-list">
            {visibleModelEntries.map(({ model, index }, visibleIndex) => (
              <div className="llm-settings__model-edit" key={model.draft_key}>
                <div className="llm-settings__model-edit-header">
                  <strong>模型 {visibleIndex + 1}</strong>
                  {beichen && onTest === undefined ? null : <ModelConnectionTestButton
                    channelId={draft.channel_id} modelId={model.model_id}
                    disabled={busy || locked || dirty || editingNew || !model.model_id}
                    test={onTest}
                  />}
                  <button
                    type="button"
                    aria-label={`移除模型 ${visibleIndex + 1}`}
                    title="移除模型"
                    onClick={() =>
                      onChange({
                        ...draft,
                        models: draft.models.filter(
                          (_model, modelIndex) => modelIndex !== index,
                        ),
                      })
                    }
                    disabled={disabled}
                    {...effectAttributes("press_feedback")}
                  >
                    <Trash2 size={15} aria-hidden="true" />
                  </button>
                </div>
                <div className="llm-settings__model-edit-fields">
                  <label className="settings-field llm-settings__field">
                    <span title="易辰在此连接中用来区分模型的唯一 ID">模型 ID</span>
                    <input
                      type="text"
                      value={model.model_id}
                      disabled={disabled}
                      onChange={(event) =>
                        updateModel(index, { model_id: event.target.value })
                      }
                      spellCheck={false}
                    />
                  </label>
                  <label className="settings-field llm-settings__field">
                    <span title="调用服务时使用的模型名称">服务商模型名</span>
                    <input
                      type="text"
                      value={model.provider_model}
                      disabled={disabled}
                      onChange={(event) =>
                        updateModel(index, {
                          provider_model: event.target.value,
                        })
                      }
                      spellCheck={false}
                    />
                  </label>
                  {contextWindowOptions !== null && model.operations.includes("chat") ? <BeichenModelContextWindow
                    model={model} options={contextWindowOptions} disabled={disabled}
                    onChange={(text) => updateModel(index, { contextWindowText: text })} /> : null}
                </div>
                {hasOpenAIProtocol ? <OpenAIReasoningFields text={model.defaultParametersText}
                  model={model.provider_model} disabled={disabled}
                  onChange={text => updateModel(index, { defaultParametersText: text })} /> : null}
                {model.operations.includes("chat") ? (
                  <label className="llm-settings__operation">
                    <input
                      type="checkbox"
                      checked={declaredProviderModelCapabilities(model).includes("structured_output")}
                      disabled={disabled}
                      onChange={(event) => updateModel(index, structuredOutputControl(model, event.target.checked))}
                    />
                    支持 JSON 输出
                  </label>
                ) : null}
                <details className="llm-settings__model-details">
                  <summary>能力、操作与默认参数</summary>
                  <label className="settings-field llm-settings__field">
                    <span>其他能力引用</span>
                    <input
                      type="text"
                      value={model.capabilitiesText}
                      disabled={disabled}
                      onChange={(event) =>
                        updateModel(index, {
                          capabilitiesText: event.target.value,
                        })
                      }
                      placeholder="vision_input"
                      spellCheck={false}
                    />
                    <small>多个能力以逗号分隔。</small>
                  </label>
                <fieldset className="llm-settings__operation-fieldset">
                  <legend>支持的操作</legend>
                  <div className="llm-settings__operation-grid">
                    {(beichen ? [...MODEL_OPERATION_OPTIONS, ["image_understanding", "图像理解"] as const] : MODEL_OPERATION_OPTIONS).map(([value, label]) => {
                      const checked = model.operations.includes(value);
                      return (
                        <label className="llm-settings__operation" key={value}>
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={disabled}
                            onChange={(event) =>
                              updateModel(index, {
                                operations: event.target.checked
                                  ? [...model.operations, value]
                                  : model.operations.filter(
                                      (operation) => operation !== value,
                                    ),
                              })
                            }
                          />
                          <span>{label}</span>
                        </label>
                      );
                    })}
                  </div>
                </fieldset>
                <label className="settings-field llm-settings__field llm-settings__model-parameters">
                  <span>模型默认参数 JSON</span>
                  <textarea
                    value={model.defaultParametersText}
                    disabled={disabled}
                    maxLength={32_768}
                    rows={5}
                    onChange={(event) =>
                      updateModel(index, {
                        defaultParametersText: event.target.value,
                      })
                    }
                    spellCheck={false}
                  />
                  <small>
                    {beichen ? "仅填写服务商和模型支持的默认参数。"
                      : "可设置 temperature、top_p 等请求参数；工作台不会发送输出 Token 上限。"}
                  </small>
                </label>
                </details>
              </div>
            ))}
          </div>
        )}
      </section>

      <footer className="settings-savebar llm-settings__channel-savebar">
        <span className="llm-settings__channel-draft-status" role="status">
          {busy
            ? "正在保存服务连接，输入暂不可修改"
            : reconciliationRequired
              ? "上次保存结果待核对，草稿已保留"
              : locked
                ? "上次保存结果未确认，草稿已保留"
                : dirty
                  ? "服务连接的修改尚未保存"
                  : readOnly
                    ? "系统连接只读"
                    : "当前连接配置已保存"}
        </span>
        {!editingNew && !readOnly ? (
          <button
            type="button"
            className="llm-settings__danger-button"
            onClick={onDelete}
            disabled={disabled}
            aria-busy={busy}
            {...effectAttributes("press_feedback")}
          >
            <Trash2 size={15} aria-hidden="true" />
            删除服务连接
          </button>
        ) : (
          <span>{readOnly ? "系统连接只读" : "新服务连接尚未保存"}</span>
        )}
        {(dirty || locked) && !readOnly ? (
          <button
            type="button"
            onClick={onReload}
            disabled={busy}
            aria-busy={busy}
            title="放弃草稿并重新读取服务连接"
          >
            <RefreshCw size={15} aria-hidden="true" />
            重新读取
          </button>
        ) : null}
        <button
          type="button"
          onClick={onSave}
          disabled={
            busy || readOnly || reconciliationRequired || (!dirty && !locked)
          }
          aria-busy={busy}
          {...effectAttributes("press_feedback")}
        >
          {busy ? (
            <LoaderCircle size={15} className="spin" aria-hidden="true" />
          ) : (
            <Save size={15} aria-hidden="true" />
          )}
          {busy
            ? "正在保存"
            : locked && !reconciliationRequired
              ? beichen ? "核对原操作" : "重试保存"
              : "保存服务连接"}
        </button>
      </footer>
    </div>
  );
}
