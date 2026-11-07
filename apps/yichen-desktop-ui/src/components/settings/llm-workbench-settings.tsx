import {
  Activity,
  CheckCircle2,
  CircleAlert,
  Database,
  Eye,
  KeyRound,
  LoaderCircle,
  Plus,
  RefreshCw,
  Save,
  Search,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  Trash2,
  Wrench,
  X,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import {
  llmWorkbenchErrorText,
  runtimeErrorText,
} from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import "./llm-workbench-settings.css";
import {
  type LlmWorkbenchControlSettingsPatch,
  type LlmWorkbenchControlSnapshot,
  type LlmWorkbenchManagedCatalogSnapshot,
  type LlmWorkbenchModelOption,
  type LlmWorkbenchOcrCatalogSnapshot,
  type LlmWorkbenchOcrModelDescriptor,
  type LlmWorkbenchOcrSettings,
  type LlmWorkbenchProviderCatalogSnapshot,
  type LlmWorkbenchProviderChannel,
  type LlmWorkbenchProviderChannelProjection,
  type LlmWorkbenchProviderMutation,
  type LlmWorkbenchRoleModelDefaults,
  type LlmWorkbenchRuntimePort,
  type LlmWorkbenchToolDescriptor,
  type LlmWorkbenchWebManagementSnapshot,
  llmWorkbenchRuntime,
} from "../../platform/llm-workbench-runtime.js";
import {
  type LlmWorkbenchInitialLoadPhase,
  observeLlmWorkbenchInitialLoad,
} from "./llm-workbench-initial-load.js";
import { ModelConnectionTestButton } from "./model-connection-test.js";
import { SettingsDiagnostic, settingsDiagnosticCode } from "./settings-diagnostic.js";
import { hasOpenAIReasoningProfile, openAIReasoningOptions, readOpenAIReasoning, writeOpenAIReasoning } from "./openai-reasoning.js";

const ROLE_DEFINITIONS = [
  {
    key: "chat",
    label: "对话模型",
    operation: "chat",
    hint: "主智能体与普通对话",
  },
  {
    key: "vision",
    label: "视觉模型",
    operation: "chat",
    hint: "需要视觉输入能力",
  },
  {
    key: "embedding",
    label: "Embedding 模型",
    operation: "embedding",
    hint: "向量化与检索",
  },
  {
    key: "rerank",
    label: "Rerank 模型",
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

type LlmWorkbenchRole = (typeof ROLE_DEFINITIONS)[number]["key"];
type LlmWorkbenchSettingsSection =
  | "models"
  | "execution"
  | "tools"
  | "search"
  | "ocr";

type LegacyLlmWorkbenchSettingsSection =
  | LlmWorkbenchSettingsSection
  | "overview"
  | "routes"
  | "services";

const SETTINGS_SECTIONS: ReadonlyArray<{
  id: LlmWorkbenchSettingsSection;
  label: string;
  description: string;
  icon: typeof Activity;
}> = [
  {
    id: "models",
    label: "模型与渠道",
    description: "按类型管理默认模型与渠道",
    icon: SlidersHorizontal,
  },
  {
    id: "execution",
    label: "执行设置",
    description: "容量、子任务与生效边界",
    icon: Settings2,
  },
  {
    id: "tools",
    label: "工具目录",
    description: "当前注册表的只读目录",
    icon: Wrench,
  },
  {
    id: "search",
    label: "联网搜索",
    description: "搜索能力与默认边界",
    icon: Search,
  },
  {
    id: "ocr",
    label: "OCR",
    description: "图像文字识别开关",
    icon: Eye,
  },
];

function normalizeSettingsSection(
  section: LegacyLlmWorkbenchSettingsSection,
): LlmWorkbenchSettingsSection {
  if (
    section === "overview" ||
    section === "routes" ||
    section === "services"
  ) {
    return "models";
  }
  return section;
}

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
  roleDefaultModelRefs: LlmWorkbenchRoleModelDefaults;
  allowedChildModelRefs: ReadonlyArray<string>;
  childModelSelectionPolicy: "main-agent-choice" | "controller-preferred-order";
  defaultReasoningOptionRef: string;
  activeMainSlots: number;
  childSlotsPerMain: number;
  compressionTargetTokens: number;
  agentNameDisplayLocale: "zh-CN" | "en";
}>;

export function llmWorkbenchDraft(
  snapshot: LlmWorkbenchControlSnapshot,
): LlmWorkbenchSettingsDraft | null {
  if (snapshot.model_settings === null) return null;
  return {
    defaultMainModelRef: snapshot.model_settings.default_main_model_ref ?? "",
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
  section: "models" | "execution",
): LlmWorkbenchControlSettingsPatch {
  const { default_main_model_ref, role_default_model_refs, ...execution } =
    llmWorkbenchPatch(draft);
  return section === "models"
    ? {
        default_main_model_ref: draft.defaultMainModelRef || null,
        role_default_model_refs: draft.roleDefaultModelRefs,
      }
    : execution;
}

function roleSupportsOption(
  option: LlmWorkbenchModelOption,
  role: (typeof ROLE_DEFINITIONS)[number],
): boolean {
  if (!option.enabled || !option.selectable) return false;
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

function healthLabel(status: string): string {
  if (status === "healthy") return "健康";
  if (status === "main-exhausted") return "主名称已耗尽";
  if (status === "child-exhausted") return "子名称已耗尽";
  if (status === "exhausted") return "名称已耗尽";
  return "未返回";
}

function optionDisplayName(option: LlmWorkbenchModelOption): string {
  return option.display_name.trim() || option.model_option_ref;
}

function optionForSelection(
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

function ModelOptionHint({
  option,
}: Readonly<{ option: LlmWorkbenchModelOption }>) {
  return (
    <small className="llm-settings__option-hint">
      {statusLabel(option)} · {option.model_option_ref}
    </small>
  );
}

function UnavailableConfiguredOption({
  option,
}: Readonly<{ option: LlmWorkbenchModelOption }>) {
  return (
    <option value={option.model_option_ref} disabled>
      {optionDisplayName(option)}（{statusLabel(option)}）
    </option>
  );
}

function LlmSettingsNotice({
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

export function LlmWorkbenchSettingsPanel({
  runtime = llmWorkbenchRuntime,
  initialSnapshot,
  initialProviderSnapshot,
  initialSection = "models",
}: Readonly<{
  runtime?: LlmWorkbenchRuntimePort;
  initialSnapshot?: LlmWorkbenchControlSnapshot;
  initialProviderSnapshot?: LlmWorkbenchProviderCatalogSnapshot;
  initialSection?: LegacyLlmWorkbenchSettingsSection;
}>) {
  const [attempt, setAttempt] = useState(0);
  const [activeSection, setActiveSection] =
    useState<LlmWorkbenchSettingsSection>(() =>
      normalizeSettingsSection(initialSection),
    );
  const [snapshot, setSnapshot] = useState<LlmWorkbenchControlSnapshot | null>(
    initialSnapshot ?? null,
  );
  const [draft, setDraft] = useState<LlmWorkbenchSettingsDraft | null>(() =>
    initialSnapshot === undefined ? null : llmWorkbenchDraft(initialSnapshot),
  );
  const [loading, setLoading] = useState(initialSnapshot === undefined);
  const settingsBaseline = useRef({
    draft,
    revision: initialSnapshot?.settings.settings_revision ?? 0,
  });
  const settingsDirty = useRef(false);
  const loadEpoch = useRef(0);
  const [channelDirty, setChannelDirty] = useState(false);
  const [channelLocked, setChannelLocked] = useState(false);
  const onEditorState = useCallback((dirty: boolean, locked: boolean) => {
    setChannelDirty(dirty);
    setChannelLocked(locked);
  }, []);
  const hasSnapshot = useRef(initialSnapshot !== undefined);
  const [initialLoadPhase, setInitialLoadPhase] =
    useState<LlmWorkbenchInitialLoadPhase | null>(
      initialSnapshot === undefined ? "loading" : null,
    );
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Readonly<{
    kind: "error" | "info" | "success";
    text: string;
    code?: string | null;
  }> | null>(null);

  useEffect(() => {
    void attempt;
    let active = true;
    const epoch = ++loadEpoch.current;
    setLoading(true);
    setNotice(null);
    if (!hasSnapshot.current) {
      return observeLlmWorkbenchInitialLoad({
        load: () => runtime.snapshot(),
        phase: setInitialLoadPhase,
        ready: (next) => {
          hasSnapshot.current = true;
          setSnapshot(next);
          setDraft(llmWorkbenchDraft(next));
          settingsBaseline.current = {
            draft: llmWorkbenchDraft(next),
            revision: next.settings.settings_revision,
          };
          setInitialLoadPhase(null);
          setLoading(false);
        },
        failed: (error) => {
          setNotice({
            kind: "error",
            text: runtimeErrorText(error, "LLM 工作台设置暂时不可用"),
            code: settingsDiagnosticCode(error),
          });
          setInitialLoadPhase(null);
          setLoading(false);
        },
      });
    }
    void runtime
      .snapshot()
      .then((next) => {
        if (!active || epoch !== loadEpoch.current) return;
        setSnapshot(next);
        if (!settingsDirty.current) {
          const nextDraft = llmWorkbenchDraft(next);
          settingsBaseline.current = {
            draft: nextDraft,
            revision: next.settings.settings_revision,
          };
          setDraft(nextDraft);
        }
      })
      .catch((error: unknown) => {
        if (!active) return;
        setNotice({
          kind: "error",
          text: runtimeErrorText(error, "LLM 工作台设置暂时不可用"),
          code: settingsDiagnosticCode(error),
        });
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [attempt, runtime]);

  const updateDraft = (patch: Partial<LlmWorkbenchSettingsDraft>) => {
    settingsDirty.current = true;
    setDraft((current) =>
      current === null ? current : { ...current, ...patch },
    );
    setNotice(null);
  };

  const options = snapshot?.model_options?.options ?? [];
  const selectableChatOptions = useMemo(
    () =>
      options.filter(
        (option) =>
          option.enabled &&
          option.selectable &&
          option.operations.includes("chat"),
      ),
    [options],
  );
  const initial = settingsBaseline.current.draft;
  const dirty =
    draft !== null &&
    initial !== null &&
    JSON.stringify(draft) !== JSON.stringify(initial);
  settingsDirty.current = dirty;
  const sectionDirty = (section: "models" | "execution") =>
    draft !== null &&
    initial !== null &&
    JSON.stringify(llmWorkbenchSectionPatch(draft, section)) !==
      JSON.stringify(llmWorkbenchSectionPatch(initial, section));

  if (initialLoadPhase !== null && snapshot === null) {
    const busy =
      initialLoadPhase === "loading" || initialLoadPhase === "initializing";
    return (
      <div className="llm-settings__status" role="status" aria-live="polite">
        {busy ? (
          <LoaderCircle size={20} className="spin" aria-hidden="true" />
        ) : null}
        <span>
          {initialLoadPhase === "loading"
            ? "正在读取 LLM 工作台设置"
            : initialLoadPhase === "initializing"
              ? "LLM 工作台正在初始化"
              : initialLoadPhase === "pending"
                ? "仍在等待工作台响应"
                : "工作台尚未就绪，已暂停自动检查"}
        </span>
        {!busy ? (
          <button
            type="button"
            aria-label="重试读取 LLM 工作台设置"
            data-tooltip="重试"
            title="重试读取 LLM 工作台设置"
            disabled={initialLoadPhase === "pending"}
            onClick={() => setAttempt((value) => value + 1)}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw size={17} aria-hidden="true" />
          </button>
        ) : null}
      </div>
    );
  }

  if (snapshot === null || draft === null) {
    return (
      <div className="llm-settings__status" role="alert">
        <span>{notice?.text ?? "当前调用方无权读取模型设置"}</span>
        <button
          type="button"
          aria-label="重试读取 LLM 工作台设置"
          data-tooltip="重试"
          title="重试读取 LLM 工作台设置"
          onClick={() => setAttempt((value) => value + 1)}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={17} aria-hidden="true" />
        </button>
      </div>
    );
  }

  const updateRole = (role: LlmWorkbenchRole, value: string) => {
    settingsDirty.current = true;
    setDraft((current) =>
      current === null
        ? current
        : {
            ...current,
            roleDefaultModelRefs: {
              ...current.roleDefaultModelRefs,
              [role]: value || null,
            },
          },
    );
    setNotice(null);
  };

  const save = async (section: "models" | "execution") => {
    if (saving || !sectionDirty(section)) return;
    const patch = llmWorkbenchSectionPatch(draft, section);
    loadEpoch.current += 1;
    setSaving(true);
    setNotice(null);
    try {
      const result = await runtime.apply(
        settingsBaseline.current.revision,
        patch,
      );
      if (result.disposition === "rejected") {
        setNotice({
          kind: "error",
          text: llmWorkbenchErrorText(
            result.error?.code,
            "设置变更未通过校验，修改已保留，请检查输入后重试。",
          ),
          code: result.error?.code ?? null,
        });
        return;
      }
      setNotice({
        kind: "success",
        text:
          result.disposition === "no-change" ? "设置没有变化" : "设置已保存",
      });
      const previous = settingsBaseline.current.draft ?? draft;
      const committed =
        section === "models"
          ? {
              ...previous,
              defaultMainModelRef: draft.defaultMainModelRef,
              roleDefaultModelRefs: draft.roleDefaultModelRefs,
            }
          : {
              ...draft,
              defaultMainModelRef: previous.defaultMainModelRef,
              roleDefaultModelRefs: previous.roleDefaultModelRefs,
            };
      settingsBaseline.current = {
        draft: committed,
        revision: result.settings_revision,
      };
      settingsDirty.current =
        JSON.stringify(draft) !== JSON.stringify(committed);
      setAttempt((value) => value + 1);
    } catch (error: unknown) {
      setNotice({
        kind: "error",
        text: runtimeErrorText(error, "LLM 工作台设置保存失败"),
        code: settingsDiagnosticCode(error),
      });
    } finally {
      setSaving(false);
    }
  };

  const resetSettings = () => {
    if (
      typeof window !== "undefined" &&
      window.confirm("放弃尚未保存的默认模型和运行设置，使用最近读取的设置？")
    ) {
      const next = llmWorkbenchDraft(snapshot);
      settingsBaseline.current = {
        draft: next,
        revision: snapshot.settings.settings_revision,
      };
      settingsDirty.current = false;
      setDraft(next);
      setNotice(null);
    }
  };

  return (
    <section className="llm-settings" aria-label="LLM 工作台设置" data-settings-dirty={dirty || channelDirty} data-settings-pending={saving || channelLocked}>
      <header className="llm-settings__header">
        <div>
          <span className="llm-settings__eyebrow">LLM 工作台</span>
          <h2>
            {SETTINGS_SECTIONS.find((item) => item.id === activeSection)
              ?.label ?? "设置"}
          </h2>
          <p>设置只作用于后续任务；活动任务继续使用已冻结的运行参数。</p>
        </div>
        <button
          type="button"
          className="llm-settings__refresh"
          aria-label="刷新 LLM 工作台设置"
          data-tooltip="刷新"
          title="刷新 LLM 工作台设置"
          disabled={saving || loading}
          aria-busy={loading}
          onClick={() => setAttempt((value) => value + 1)}
          {...effectAttributes("press_feedback")}
        >
          {loading ? (
            <LoaderCircle size={16} className="spin" aria-hidden="true" />
          ) : (
            <RefreshCw size={16} aria-hidden="true" />
          )}
          刷新
        </button>
      </header>

      <div className="llm-settings__meta">
        <span>
          <strong>设置版本</strong> r{snapshot.settings.settings_revision}
        </span>
        <span>
          <strong>模型目录</strong>{" "}
          {snapshot.model_options === null
            ? "未授权"
            : `r${snapshot.model_options.catalog_revision}`}
        </span>
        <span>
          <strong>模型选项</strong> {options.length} 项 ·{" "}
          {selectableChatOptions.length} 项可用于对话
        </span>
      </div>

      <nav className="llm-settings__nav" aria-label="LLM 工作台设置页面">
        {SETTINGS_SECTIONS.map((item) => {
          const Icon = item.icon;
          return (
            <button
              key={item.id}
              type="button"
              aria-current={activeSection === item.id ? "page" : undefined}
              title={`${item.label}：${item.description}`}
              disabled={saving || channelLocked}
              onClick={(event) => {
                if (
                  item.id !== activeSection &&
                  (channelDirty || event.currentTarget.closest(".llm-settings")?.querySelector('.llm-settings__body [data-settings-dirty="true"]')) &&
                  typeof window !== "undefined" &&
                  !window.confirm(
                    "离开将放弃当前页面尚未保存的修改，确定继续？",
                  )
                )
                  return;
                setActiveSection(item.id);
              }}
              {...effectAttributes("press_feedback")}
            >
              <Icon size={16} aria-hidden="true" />
              <span>
                <strong>{item.label}</strong>
                <small>{item.description}</small>
              </span>
            </button>
          );
        })}
      </nav>

      <div className="llm-settings__body">
        {activeSection === "models" ? (
          <ModelsSection
            runtime={runtime}
            initialSnapshot={initialProviderSnapshot}
            refreshToken={attempt}
            draft={draft}
            options={options}
            snapshot={snapshot}
            saving={saving}
            onUpdate={updateDraft}
            onUpdateRole={updateRole}
            onProviderChanged={() => setAttempt((value) => value + 1)}
            onEditorState={onEditorState}
            settingsDirty={sectionDirty("models")}
            onSaveDefaults={() => void save("models")}
            onResetDefaults={resetSettings}
          />
        ) : activeSection === "execution" ? (
          <ExecutionSection
            draft={draft}
            options={options}
            saving={saving}
            onUpdate={updateDraft}
          />
        ) : activeSection === "tools" ? (
          <ToolsSection runtime={runtime} refreshToken={attempt} />
        ) : activeSection === "search" ? (
          <SearchSection runtime={runtime} refreshToken={attempt} />
        ) : (
          <OcrSection runtime={runtime} refreshToken={attempt} />
        )}
      </div>

      {notice === null ? null : (
        <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>{notice.text}</LlmSettingsNotice>
      )}
      {activeSection === "execution" ? (
        <footer className="llm-settings__savebar">
          <span>
            {sectionDirty("execution") ? "运行设置尚未保存" : "运行设置已保存"}
          </span>
          {sectionDirty("execution") ? (
            <button type="button" disabled={saving} onClick={resetSettings}>
              放弃修改
            </button>
          ) : null}
          <button
            type="button"
            disabled={!sectionDirty("execution") || saving}
            aria-busy={saving}
            onClick={() => void save("execution")}
            {...effectAttributes("press_feedback")}
          >
            {saving ? (
              <LoaderCircle size={16} className="spin" aria-hidden="true" />
            ) : (
              <Save size={16} aria-hidden="true" />
            )}
            {saving ? "正在保存" : "保存运行设置"}
          </button>
        </footer>
      ) : null}
    </section>
  );
}

function providerSupportsRole(
  projection: LlmWorkbenchProviderChannelProjection,
  role: (typeof ROLE_DEFINITIONS)[number],
): boolean {
  if (projection.channel.channel_role === role.key) return true;
  return projection.channel.models.some((model) => {
    if (!model.operations.includes(role.operation)) return false;
    return role.key !== "vision" || model.capabilities.includes("vision_input");
  });
}

const PROVIDER_INPUT_REJECTION_CODES = new Set(
  [
    "models_required",
    "model_invalid",
    "models_duplicate",
    "base_url_invalid",
    "base_url_insecure",
    "adapter_unsupported",
    "authentication_invalid",
    "concurrency_invalid",
    "channel_invalid",
    "credential_invalid",
    "credential_required",
    "credential_not_supported",
    "auth_kind_immutable",
    "system_managed",
    "channel_not_found",
    "receipt_capacity_exhausted",
  ].map((suffix) => `llm.workbench.providers.${suffix}`),
);

export class ProviderChannelEditSession {
  private listeners = new Set<() => void>();
  private readEpoch = 0;
  private pending: {
    revision: number;
    mutation: LlmWorkbenchProviderMutation;
    key: string;
  } | null = null;
  private state: {
    catalog: LlmWorkbenchProviderCatalogSnapshot | null;
    role: LlmWorkbenchRole;
    projection: LlmWorkbenchProviderChannelProjection | null;
    draft: ProviderChannelDraft | null;
    baselineRevision: number;
    editingNew: boolean;
    credentialValue: string;
    clearCredential: boolean;
    dirty: boolean;
    busy: boolean;
    locked: boolean;
    reconciliationRequired: boolean;
    error: string | null;
    diagnosticCode: string | null;
    notice: string | null;
  };

  constructor(catalog?: LlmWorkbenchProviderCatalogSnapshot) {
    this.state = {
      catalog: catalog ?? null,
      role: "chat",
      projection: null,
      draft: null,
      baselineRevision: catalog?.catalog_revision ?? 0,
      editingNew: false,
      credentialValue: "",
      clearCredential: false,
      dirty: false,
      busy: false,
      locked: false,
      reconciliationRequired: false,
      error: null,
      diagnosticCode: null,
      notice: null,
    };
    if (catalog) this.refresh(catalog);
  }

  getSnapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  private update(patch: Partial<typeof this.state>) {
    this.state = {
      ...this.state,
      ...(patch.error === null ? { diagnosticCode: null } : {}),
      ...patch,
    };
    for (const listener of this.listeners) listener();
  }
  private projectionFor(role: LlmWorkbenchRole, channelId?: string) {
    const definition =
      ROLE_DEFINITIONS.find((item) => item.key === role) ?? ROLE_DEFINITIONS[0];
    const channels =
      this.state.catalog?.channels.filter((item) =>
        providerSupportsRole(item, definition),
      ) ?? [];
    return (
      channels.find((item) => item.channel.channel_id === channelId) ??
      channels[0] ??
      null
    );
  }
  async load(runtime: LlmWorkbenchRuntimePort) {
    if (this.state.busy || this.pending !== null) return;
    const epoch = ++this.readEpoch;
    try {
      const catalog = await runtime.providerManagementSnapshot();
      if (epoch === this.readEpoch) this.refresh(catalog);
    } catch (error) {
      if (epoch === this.readEpoch) this.fail(error);
    }
  }
  refresh(catalog: LlmWorkbenchProviderCatalogSnapshot) {
    // A read racing a command must not undo its commit or reopen its draft.
    if (this.state.busy || this.pending !== null) return;
    if (catalog.catalog_revision < (this.state.catalog?.catalog_revision ?? 0))
      return;
    this.update({ catalog });
    if (this.state.dirty || this.state.editingNew) return;
    this.select(this.state.role, this.state.projection?.channel.channel_id);
  }
  select(role: LlmWorkbenchRole, channelId?: string) {
    if (this.state.busy || this.state.locked) return;
    const projection = this.projectionFor(role, channelId);
    this.update({
      role,
      projection,
      draft: projection ? providerChannelDraft(projection) : null,
      baselineRevision: this.state.catalog?.catalog_revision ?? 0,
      editingNew: false,
      credentialValue: "",
      clearCredential: false,
      dirty: false,
      error: null,
      notice: null,
    });
  }
  create() {
    if (this.state.busy || this.state.locked) return;
    this.update({
      projection: null,
      draft: emptyProviderChannelDraft(this.state.role),
      baselineRevision: this.state.catalog?.catalog_revision ?? 0,
      editingNew: true,
      credentialValue: "",
      clearCredential: false,
      dirty: true,
      error: null,
      notice: null,
    });
  }
  edit(draft: ProviderChannelDraft) {
    if (this.state.busy || this.state.locked) return;
    this.update({
      draft,
      dirty: true,
      error: null,
      notice: null,
      ...(draft.auth_kind === "none"
        ? { credentialValue: "", clearCredential: false }
        : {}),
    });
  }
  editCredential(value: string) {
    if (this.state.busy || this.state.locked) return;
    this.update({
      credentialValue: value,
      clearCredential: false,
      dirty: true,
      error: null,
      notice: null,
    });
  }
  toggleClearCredential() {
    if (this.state.busy || this.state.locked) return;
    this.update({
      clearCredential: !this.state.clearCredential,
      credentialValue: "",
      dirty: true,
      error: null,
      notice: null,
    });
  }
  fail(error: unknown) {
    this.update({
      error: providerErrorText(error),
      diagnosticCode: settingsDiagnosticCode(error),
    });
  }
  reload(catalog: LlmWorkbenchProviderCatalogSnapshot) {
    if (this.state.busy) return;
    this.pending = null;
    this.update({
      catalog,
      locked: false,
      reconciliationRequired: false,
      dirty: false,
      editingNew: false,
    });
    this.select(this.state.role, this.state.projection?.channel.channel_id);
  }
  async discardAndReload(runtime: LlmWorkbenchRuntimePort) {
    if (this.state.busy) return;
    this.readEpoch += 1;
    this.update({ busy: true });
    try {
      const catalog = await runtime.providerManagementSnapshot();
      if (
        catalog.catalog_revision < (this.state.catalog?.catalog_revision ?? 0)
      )
        throw new ProviderDraftValidationError(
          "读取到旧目录，草稿已保留，请稍后重试。",
        );
      this.update({ busy: false });
      this.reload(catalog);
    } catch (error) {
      this.update({ busy: false });
      this.fail(error);
    }
  }
  async save(runtime: LlmWorkbenchRuntimePort): Promise<boolean> {
    if (
      this.state.busy ||
      this.state.reconciliationRequired ||
      !this.state.draft
    )
      return false;
    if (this.pending === null) {
      try {
        const channel = providerChannelPayload(this.state.draft);
        validateProviderChannelInput(channel);
        const action = this.state.clearCredential
          ? "clear"
          : this.state.credentialValue.length > 0
            ? "set"
            : "keep";
        if (
          channel.enabled &&
          channel.auth_kind === "bearer" &&
          (action === "clear" ||
            (action === "keep" &&
              !this.state.projection?.credential?.credential_present))
        ) {
          throw new ProviderDraftValidationError(
            "当前渠道的模型需要 API 密钥；请填写密钥，或先移除模型后仅保存渠道信息。",
          );
        }
        if (
          action === "set" &&
          (/\s/u.test(this.state.credentialValue) ||
            Array.from(this.state.credentialValue).length > 8192)
        ) {
          throw new ProviderDraftValidationError(
            "API 密钥不能包含空白字符，且长度不能超过 8192 个字符。",
          );
        }
        this.pending = {
          revision: this.state.baselineRevision,
          key: `provider-save-${globalThis.crypto.randomUUID()}`,
          mutation: {
            mutation_kind: "put_channel",
            channel,
            credential_action: action,
            ...(action === "keep"
              ? {}
              : {
                  expected_credential_generation:
                    this.state.projection?.credential?.generation ?? 0,
                }),
            ...(action === "set"
              ? { credential_value: this.state.credentialValue }
              : {}),
          },
        };
      } catch (error) {
        this.fail(error);
        return false;
      }
    }
    return this.commit(runtime);
  }
  async remove(runtime: LlmWorkbenchRuntimePort): Promise<boolean> {
    if (
      this.state.busy ||
      this.state.locked ||
      !this.state.projection ||
      this.state.projection.channel.system_managed
    )
      return false;
    this.pending = {
      revision: this.state.baselineRevision,
      key: `provider-remove-${globalThis.crypto.randomUUID()}`,
      mutation: {
        mutation_kind: "remove_channel",
        channel_id: this.state.projection.channel.channel_id,
      },
    };
    return this.commit(runtime);
  }
  private async commit(runtime: LlmWorkbenchRuntimePort): Promise<boolean> {
    const request = this.pending;
    if (request === null) return false;
    this.readEpoch += 1;
    this.update({ busy: true, locked: true, error: null, notice: null });
    try {
      const result = await runtime.providerManagementApply(
        request.revision,
        request.mutation,
        request.key,
      );
      this.readEpoch += 1;
      const selectedId =
        request.mutation.mutation_kind === "put_channel"
          ? request.mutation.channel.channel_id
          : undefined;
      this.pending = null;
      this.update({
        catalog: result.catalog.snapshot,
        busy: false,
        locked: false,
        reconciliationRequired: false,
      });
      this.select(this.state.role, selectedId);
      this.update({
        notice:
          request.mutation.mutation_kind === "remove_channel"
            ? "渠道已删除"
            : "渠道已保存",
      });
      return true;
    } catch (error) {
      this.readEpoch += 1;
      const code =
        typeof error === "object" && error !== null && "code" in error
          ? String(error.code)
          : "";
      const replayConflict = code.endsWith(".idempotency_conflict");
      const reconciliationRequired =
        code.endsWith(".partial_commit") || replayConflict;
      // Only an explicit pre-commit rejection permits a new command. Lost replies
      // and publication failures must replay the exact same request and key.
      const rejected =
        /\.(revision_conflict|credential_conflict|settings_conflict|nonchat_unsupported|request_invalid|permission_denied|unauthorized)$/.test(
          code,
        ) || PROVIDER_INPUT_REJECTION_CODES.has(code);
      if (rejected) this.pending = null;
      this.update({
        busy: false,
        locked: !rejected,
        reconciliationRequired,
        diagnosticCode: settingsDiagnosticCode(error),
        error: replayConflict
          ? "保存请求与已提交记录或密钥版本冲突。输入已保留，请核对最新状态后重新载入。"
          : reconciliationRequired
            ? "保存可能已部分写入，尚未确认完整成功。输入已保留；请核对渠道与密钥状态，不要重复创建。"
            : rejected
              ? providerErrorText(error)
              : code === "llm.workbench.providers.rebuild_failed"
                ? llmWorkbenchErrorText(code, "渠道运行时发布失败")
                : code === "llm.workbench.providers.active_tasks"
                  ? "工作台仍有活动任务，保存结果尚未确认，输入已保留。任务结束后再次保存只会重试同一请求，请勿重复创建。"
                  : "保存结果尚未确认，输入已保留。再次保存只会重试同一请求，不会重复更新密钥。",
      });
      return false;
    }
  }
}

function ModelsSection({
  runtime,
  initialSnapshot,
  refreshToken,
  draft,
  options,
  snapshot,
  saving,
  onUpdate,
  onUpdateRole,
  onProviderChanged,
  onEditorState,
  settingsDirty,
  onSaveDefaults,
  onResetDefaults,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  initialSnapshot?: LlmWorkbenchProviderCatalogSnapshot | undefined;
  refreshToken: number;
  draft: LlmWorkbenchSettingsDraft;
  options: ReadonlyArray<LlmWorkbenchModelOption>;
  snapshot: LlmWorkbenchControlSnapshot;
  saving: boolean;
  onUpdate: (patch: Partial<LlmWorkbenchSettingsDraft>) => void;
  onUpdateRole: (role: LlmWorkbenchRole, value: string) => void;
  onProviderChanged: () => void;
  onEditorState: (dirty: boolean, locked: boolean) => void;
  settingsDirty: boolean;
  onSaveDefaults: () => void;
  onResetDefaults: () => void;
}>) {
  const [editor] = useState(
    () => new ProviderChannelEditSession(initialSnapshot),
  );
  const editState = useSyncExternalStore(
    editor.subscribe,
    editor.getSnapshot,
    editor.getSnapshot,
  );
  const {
    role: activeRole,
    catalog: providerSnapshot,
    projection: selectedProjection,
    draft: channelDraft,
    editingNew,
    credentialValue,
    busy: providerBusy,
    error: providerError,
    notice: providerNotice,
  } = editState;
  const [providerLoading, setProviderLoading] = useState(
    initialSnapshot === undefined,
  );
  const [providerAttempt, setProviderAttempt] = useState(0);
  const selectedChannelId = selectedProjection?.channel.channel_id ?? null;
  const role =
    ROLE_DEFINITIONS.find((item) => item.key === activeRole) ??
    ROLE_DEFINITIONS[0];
  const roleChannels =
    providerSnapshot?.channels.filter((item) =>
      providerSupportsRole(item, role),
    ) ?? [];

  useEffect(() => {
    void refreshToken;
    void providerAttempt;
    let active = true;
    setProviderLoading(true);
    void editor.load(runtime).finally(() => {
      if (active) setProviderLoading(false);
    });
    return () => {
      active = false;
    };
  }, [editor, providerAttempt, refreshToken, runtime]);

  useEffect(() => {
    onEditorState(
      editState.dirty || editingNew,
      providerBusy || editState.locked,
    );
    return () => onEditorState(false, false);
  }, [
    editState.dirty,
    editingNew,
    providerBusy,
    editState.locked,
    onEditorState,
  ]);

  const confirmDiscard = () =>
    (!editState.dirty && !editState.locked) ||
    (typeof window !== "undefined" &&
      window.confirm(
        editState.locked
          ? "上次保存可能已写入部分内容。放弃当前草稿并读取持久化状态？这不会撤销已经写入的内容。"
          : "放弃当前渠道尚未保存的修改？",
      ));
  const selectChannel = (channelId?: string) => {
    if (confirmDiscard()) editor.select(activeRole, channelId);
  };
  const saveChannel = async () => {
    if (saving) return;
    const current = editor.getSnapshot();
    const channel = current.draft;
    // Keep incomplete drafts compatible with legacy validators. This flag no
    // longer controls candidacy; actual model/credential configuration does.
    if (channel?.enabled && (channel.models.length === 0 ||
      (channel.auth_kind === "bearer" && (current.clearCredential ||
        (!current.credentialValue && !current.projection?.credential?.credential_present))))) {
      editor.edit({ ...channel, enabled: false });
    }
    if (await editor.save(runtime)) onProviderChanged();
  };
  const removeChannel = async () => {
    if (
      selectedProjection &&
      typeof window !== "undefined" &&
      window.confirm(
        `确定删除渠道“${selectedProjection.channel.channel_id}”？未保存修改将被放弃。`,
      )
    ) {
      if (await editor.remove(runtime)) onProviderChanged();
    }
  };
  const reloadChannel = async () => {
    if (!confirmDiscard()) return;
    await editor.discardAndReload(runtime);
  };

  const currentRoleRef =
    activeRole === "chat"
      ? draft.defaultMainModelRef || ""
      : (draft.roleDefaultModelRefs[activeRole] ?? "");
  const roleOptions = optionForSelection(options, currentRoleRef, role);
  const setRoleDefault = (value: string) => {
    onUpdateRole(activeRole, value);
    if (activeRole === "chat") onUpdate({ defaultMainModelRef: value });
  };

  return (
    <div className="llm-settings__sections llm-settings__model-page">
      <div
        className="llm-settings__model-tabs"
        role="tablist"
        aria-label="模型类型"
      >
        {ROLE_DEFINITIONS.map((item) => (
          <button
            key={item.key}
            type="button"
            role="tab"
            aria-selected={activeRole === item.key}
            disabled={providerBusy || editState.locked}
            onClick={() => {
              if (confirmDiscard()) editor.select(item.key);
            }}
            {...effectAttributes("press_feedback")}
          >
            {item.label}
          </button>
        ))}
      </div>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>{role.label}默认模型</h3>
            <p>只选择当前类型的模型；不可用引用仍保留并标明状态。</p>
          </div>
          <div>
            {settingsDirty ? (
              <button type="button" disabled={saving} onClick={onResetDefaults}>
                放弃修改
              </button>
            ) : null}
            <button
              type="button"
              disabled={
                !settingsDirty || saving || providerBusy || editState.locked
              }
              aria-busy={saving}
              onClick={onSaveDefaults}
              {...effectAttributes("press_feedback")}
            >
              <Save size={16} aria-hidden="true" />
              {saving ? "正在保存" : "保存默认模型"}
            </button>
          </div>
        </header>
        <div className="llm-settings__model-default">
          <label className="llm-settings__field">
            <span>渠道 / 模型</span>
            <select
              value={currentRoleRef}
              disabled={saving}
              onChange={(event) => setRoleDefault(event.target.value)}
            >
              <option value="">未配置</option>
              {roleOptions.map((option) =>
                roleSupportsOption(option, role) ? (
                  <option
                    key={option.model_option_ref}
                    value={option.model_option_ref}
                  >
                    {optionDisplayName(option)}
                  </option>
                ) : (
                  <UnavailableConfiguredOption
                    key={option.model_option_ref}
                    option={option}
                  />
                ),
              )}
            </select>
            {currentRoleRef === "" ? (
              <small>
                {activeRole === "chat"
                  ? "未配置对话默认模型。请添加渠道并选择默认模型。"
                  : "未设置时由工作台选择有效路由。"}
              </small>
            ) : (
              configuredOptionHint(roleOptions, currentRoleRef)
            )}
          </label>
          <div className="llm-settings__model-default-status">
            <span>目录</span>
            <strong>
              {snapshot.model_options === null
                ? "未授权"
                : `r${snapshot.model_options.catalog_revision}`}
            </strong>
            <small>{roleOptions.length} 个匹配选项</small>
          </div>
        </div>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>{role.label}渠道</h3>
            <p>渠道配置与默认模型分别保存，连接测试只使用已保存的配置。</p>
          </div>
          <KeyRound size={19} aria-hidden="true" />
        </header>
        {providerError === null ? null : (
          <LlmSettingsNotice kind="error" code={editState.diagnosticCode}>{providerError}</LlmSettingsNotice>
        )}
        {providerNotice === null ? null : (
          <LlmSettingsNotice kind="success">{providerNotice}</LlmSettingsNotice>
        )}
        {providerSnapshot === null ? (
          <div className="llm-settings__provider-empty" role="status">
            {providerLoading ? (
              <>
                <LoaderCircle size={17} className="spin" aria-hidden="true" />
                正在读取渠道目录
              </>
            ) : (
              <>
                <span>当前无法读取 V2 渠道目录。</span>
                <button
                  type="button"
                  aria-label="重试读取渠道目录"
                  title="重试读取渠道目录"
                  onClick={() => setProviderAttempt((value) => value + 1)}
                  {...effectAttributes("press_feedback")}
                >
                  <RefreshCw size={16} aria-hidden="true" />
                  重试
                </button>
              </>
            )}
          </div>
        ) : (
          <div className="llm-settings__channel-layout">
            <aside
              className="llm-settings__channel-list"
              aria-label={`${role.label}渠道列表`}
            >
              <div className="llm-settings__channel-list-header">
                <span>
                  {roleChannels.length} 个渠道 · r
                  {providerSnapshot.catalog_revision}
                </span>
                <button
                  type="button"
                  aria-label="新增渠道"
                  title="新增渠道"
                  onClick={() => {
                    if (confirmDiscard()) editor.create();
                  }}
                  disabled={providerBusy || editState.locked}
                  {...effectAttributes("press_feedback")}
                >
                  <Plus size={15} aria-hidden="true" />
                  新增
                </button>
              </div>
              {roleChannels.length === 0 ? (
                <p className="llm-settings__muted">尚未配置当前类型渠道。</p>
              ) : (
                <div className="llm-settings__channel-items">
                  {roleChannels.map((item) => (
                    <button
                      key={item.channel.channel_id}
                      type="button"
                      className="llm-settings__channel-item"
                      aria-current={
                        !editingNew &&
                        selectedChannelId === item.channel.channel_id
                          ? "true"
                          : undefined
                      }
                      onClick={() => {
                        selectChannel(item.channel.channel_id);
                      }}
                      disabled={providerBusy || editState.locked}
                      {...effectAttributes("press_feedback")}
                    >
                      <span>
                        <strong>{item.channel.channel_id}</strong>
                        <small>
                          {item.channel.provider_id} · {item.channel.adapter}
                        </small>
                      </span>
                      <small>
                        {item.channel.system_managed
                          ? "系统"
                          : item.channel.models.length ? "已配置" : "未配置模型"}
                      </small>
                    </button>
                  ))}
                </div>
              )}
            </aside>
            {channelDraft === null ? (
              <div className="llm-settings__provider-empty">
                <span>选择一个渠道，或新增渠道。</span>
              </div>
            ) : (
              <ProviderChannelEditor
                draft={channelDraft}
                projection={selectedProjection}
                busy={providerBusy || saving}
                locked={editState.locked}
                reconciliationRequired={editState.reconciliationRequired}
                dirty={editState.dirty}
                clearCredential={editState.clearCredential}
                editingNew={editingNew}
                credentialValue={credentialValue}
                activeRole={role}
                onTest={runtime.providerManagementTest}
                onChange={(next) => editor.edit(next)}
                onCredentialValue={(value) => editor.editCredential(value)}
                onSave={() => void saveChannel()}
                onDelete={() => void removeChannel()}
                onClearCredential={() => editor.toggleClearCredential()}
                onReload={() => void reloadChannel()}
                onCancelNew={() => {
                  selectChannel();
                }}
              />
            )}
          </div>
        )}
      </section>
    </div>
  );
}

const toolSourceLabels = {
  common: "内置工具",
  skill: "技能",
  mcp: "MCP 服务",
  tool_package: "工具包",
} as const;

const toolEffectLabels = {
  read_only: "只读",
  workbench_state: "修改工作台状态",
  external_effect: "外部操作",
} as const;

function ToolsSection({
  runtime,
  refreshToken,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  refreshToken: number;
}>) {
  const [snapshot, setSnapshot] =
    useState<LlmWorkbenchManagedCatalogSnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    void refreshToken;
    let active = true;
    setLoading(true);
    setError(null);
    void runtime
      .managedCatalogSnapshot()
      .then((next) => {
        if (active) setSnapshot(next);
      })
      .catch((cause: unknown) => {
        if (active) {
          setError(runtimeErrorText(cause, "工具目录读取失败"));
        }
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [refreshToken, runtime]);

  const runtimeByEntry = new Map(
    snapshot?.effective_runtime.entries.map((entry) => [
      entry.entry_ref,
      entry,
    ]) ?? [],
  );
  const descriptorByRef = new Map(
    snapshot?.descriptors.map((descriptor) => [
      descriptor.descriptor_ref,
      descriptor,
    ]) ?? [],
  );
  return (
    <div className="llm-settings__sections llm-settings__simple-page">
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>工具目录</h3>
            <p>只读显示当前易辰能力注册表中的工具。</p>
          </div>
          <Wrench size={19} aria-hidden="true" />
        </header>
        {error === null ? null : (
          <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
        )}
        {loading && snapshot === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取工具目录
          </div>
        ) : snapshot === null ? null : (
          <>
            <div className="llm-settings__catalog-summary">
              <span>目录 r{snapshot.catalog.catalog_revision}</span>
              <span>{snapshot.catalog.entries.length} 个托管条目</span>
              <span>{snapshot.descriptors.length} 个执行描述符</span>
            </div>
            <div className="llm-settings__catalog-list">
              {snapshot.catalog.entries.map((entry) => {
                const runtimeEntry = runtimeByEntry.get(entry.entry_ref);
                const descriptors = (runtimeEntry?.descriptor_refs ?? [])
                  .map((ref) => descriptorByRef.get(ref))
                  .filter(
                    (item): item is LlmWorkbenchToolDescriptor =>
                      item !== undefined,
                  );
                return (
                  <article
                    key={entry.entry_ref}
                    className="llm-settings__catalog-row"
                  >
                    <div>
                      <strong>
                        {entry.display_name ??
                          entry.package_id ??
                          entry.server_ref ??
                          entry.entry_ref}
                      </strong>
                      <small>{toolSourceLabels[entry.entry_kind]}</small>
                    </div>
                    <span data-state={runtimeEntry?.runtime_state ?? "dormant"}>
                      {runtimeEntry?.runtime_state === "available"
                        ? entry.entry_kind === "skill"
                          ? "材料已就绪"
                          : "运行中"
                        : runtimeEntry?.runtime_state === "degraded"
                          ? "降级"
                          : runtimeEntry?.runtime_state === "unavailable"
                            ? "不可用"
                            : "未激活"}
                    </span>
                    <div className="llm-settings__catalog-descriptors">
                      {descriptors.length === 0 ? (
                        <small>
                          {llmWorkbenchErrorText(
                            runtimeEntry?.reason_code,
                            entry.description ?? "无执行描述符",
                          )}
                        </small>
                      ) : (
                        descriptors.map((descriptor) => (
                          <div key={descriptor.descriptor_ref}>
                            <strong>{descriptor.display_name}</strong>
                            <span>{descriptor.description}</span>
                            <small>
                              {toolSourceLabels[descriptor.origin.source_kind]}{" "}
                              · {toolEffectLabels[descriptor.effect_class]} ·{" "}
                              {descriptor.timeout_ms.toLocaleString()} ms
                            </small>
                            <small>
                              受沙箱约束 ·{" "}
                              {descriptor.security.permission_refs.length}{" "}
                              项权限
                            </small>
                          </div>
                        ))
                      )}
                    </div>
                  </article>
                );
              })}
              {snapshot.descriptors
                .filter(
                  (descriptor) =>
                    !snapshot.effective_runtime.entries.some((entry) =>
                      entry.descriptor_refs.includes(descriptor.descriptor_ref),
                    ),
                )
                .map((descriptor) => (
                  <article
                    key={descriptor.descriptor_ref}
                    className="llm-settings__catalog-row"
                  >
                    <div>
                      <strong>{descriptor.display_name}</strong>
                      <small>运行时内置</small>
                    </div>
                    <span data-state={descriptor.health.state ?? "available"}>
                      {descriptor.health.state === "unavailable"
                        ? "不可用"
                        : "运行中"}
                    </span>
                    <div className="llm-settings__catalog-descriptors">
                      <span>{descriptor.description}</span>
                      <small>
                        {toolSourceLabels[descriptor.origin.source_kind]} ·{" "}
                        {toolEffectLabels[descriptor.effect_class]} ·{" "}
                        {descriptor.timeout_ms.toLocaleString()} ms
                      </small>
                      <small>
                        受沙箱约束 ·{" "}
                        {descriptor.security.permission_refs.length} 项权限
                      </small>
                    </div>
                  </article>
                ))}
            </div>
          </>
        )}
      </section>
    </div>
  );
}

type SearchDraft = Pick<
  LlmWorkbenchWebManagementSnapshot,
  | "backend"
  | "default_limit"
  | "default_region"
  | "default_safesearch"
  | "default_time_range"
  | "request_timeout_seconds"
>;

function searchDraft(snapshot: LlmWorkbenchWebManagementSnapshot): SearchDraft {
  return {
    backend: snapshot.backend,
    default_limit: snapshot.default_limit,
    default_region: snapshot.default_region,
    default_safesearch: snapshot.default_safesearch,
    default_time_range: snapshot.default_time_range,
    request_timeout_seconds: snapshot.request_timeout_seconds,
  };
}

const SEARCH_WRITE_REJECTIONS = new Set([
  "llm.workbench.web.settings_conflict",
  "llm.workbench.web.request_invalid",
  "llm.workbench.web.credential_conflict",
  "llm.workbench.web.credential_not_supported",
  "llm.workbench.web.active_tasks",
  "llm.workbench.web.rebuild_failed",
  "llm.workbench.web.unavailable",
]);

export function SearchSection({
  runtime,
  refreshToken,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  refreshToken: number;
}>) {
  const [snapshot, setSnapshot] =
    useState<LlmWorkbenchWebManagementSnapshot | null>(null);
  const [draft, setDraft] = useState<SearchDraft | null>(null);
  const [credential, setCredential] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Readonly<{
    kind: "error" | "success";
    text: string;
    code?: string | null;
  }> | null>(null);
  const [refreshRetainedDraft, setRefreshRetainedDraft] = useState(false);
  const [reconciliationRequired, setReconciliationRequired] = useState(false);
  const readEpoch = useRef(0);
  const applyInFlight = useRef(false);
  const mounted = useRef(true);
  const runtimeRef = useRef(runtime);
  runtimeRef.current = runtime;
  const currentSearch = useRef({ snapshot, draft, credential, reconciliationRequired });
  currentSearch.current = { snapshot, draft, credential, reconciliationRequired };
  const policyDirty = snapshot !== null && draft !== null &&
    JSON.stringify(draft) !== JSON.stringify(searchDraft(snapshot));
  const credentialDirty = draft?.backend === "deepseek_api" && credential.length > 0;

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    void refreshToken;
    let active = true;
    const epoch = ++readEpoch.current;
    if (applyInFlight.current) return;
    setLoading(true);
    if (!currentSearch.current.reconciliationRequired) setNotice(null);
    void runtime
      .webManagementSnapshot()
      .then((next) => {
        if (!active || epoch !== readEpoch.current) return;
        const current = currentSearch.current;
        if (current.reconciliationRequired || current.credential || (current.draft !== null && current.snapshot !== null &&
          JSON.stringify(current.draft) !== JSON.stringify(searchDraft(current.snapshot)))) {
          setRefreshRetainedDraft(true);
          return;
        }
        setSnapshot(next);
        setDraft(searchDraft(next));
        setCredential("");
        setRefreshRetainedDraft(false);
      })
      .catch((cause: unknown) => {
        if (active && epoch === readEpoch.current) {
          setNotice({
            kind: "error",
            text: runtimeErrorText(cause, "搜索设置读取失败"),
            code: settingsDiagnosticCode(cause),
          });
        }
      })
      .finally(() => {
        if (active && epoch === readEpoch.current) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [refreshToken, runtime]);

  const saveSearch = async (clear = false) => {
    if (snapshot === null || draft === null || applyInFlight.current || reconciliationRequired) return;
    const submitted = { ...draft };
    const submittedCredential = submitted.backend === "deepseek_api" ? credential : "";
    if (!clear && (!Number.isInteger(submitted.default_limit) || submitted.default_limit < 1 ||
      submitted.default_limit > 20 || !Number.isFinite(submitted.request_timeout_seconds) ||
      submitted.request_timeout_seconds < 2 || submitted.request_timeout_seconds > 60)) {
      setNotice({ kind: "error", text: "请检查结果数（1 到 20）和超时（2 到 60 秒）。" });
      return;
    }
    if (!clear && submittedCredential.length > 0 && !submittedCredential.trim()) {
      setNotice({ kind: "error", text: "API Key 不能只包含空白字符。" });
      return;
    }
    if (!clear && !policyDirty && !submittedCredential) return;
    applyInFlight.current = true;
    readEpoch.current += 1;
    setLoading(false);
    setSaving(true);
    setNotice(null);
    const isCurrent = () => mounted.current && runtimeRef.current === runtime;
    let confirmed = snapshot;
    let policySaved = false;
    let stage: "policy" | "credential" = clear || !policyDirty ? "credential" : "policy";
    const applyMutation = async (mutation: Parameters<LlmWorkbenchRuntimePort["webManagementApply"]>[1]) => {
      const result = await runtime.webManagementApply(confirmed.revision, mutation);
      if (!isCurrent()) return false;
      const next = result.snapshot;
      const expectedPolicy = mutation.mutation_kind === "replace_policy" ? submitted : searchDraft(confirmed);
      if (result.schema_version !== "1.0" || result.operation !== "llm.management.web.apply.result" ||
        !["applied", "no-change"].includes(result.disposition) || result.effect_boundary !== "zero-active-rebuild" ||
        !next || !Number.isSafeInteger(next.revision) || next.revision < confirmed.revision ||
        JSON.stringify(searchDraft(next)) !== JSON.stringify(expectedPolicy) ||
        (mutation.mutation_kind !== "replace_policy" &&
          (next.credential_present !== (mutation.mutation_kind === "set_credential") ||
            !Number.isSafeInteger(next.credential_generation) || next.credential_generation < confirmed.credential_generation))) {
        throw new Error("search-save-unconfirmed");
      }
      confirmed = next;
      return true;
    };
    try {
      if (clear) {
        if (!await applyMutation({ mutation_kind: "clear_credential", expected_credential_generation: confirmed.credential_generation })) return;
      } else {
        if (policyDirty) {
          if (!await applyMutation({ mutation_kind: "replace_policy", ...submitted })) return;
          policySaved = true;
        }
        if (submittedCredential) {
          stage = "credential";
          if (!await applyMutation({
            mutation_kind: "set_credential",
            expected_credential_generation: confirmed.credential_generation,
            credential_value: submittedCredential,
          })) return;
        }
      }
      setSnapshot(confirmed);
      if (!clear) setDraft(searchDraft(confirmed));
      if (clear || submittedCredential) setCredential("");
      setRefreshRetainedDraft(false);
      setNotice(!clear && confirmed.backend === "deepseek_api" && !confirmed.credential_present
        ? { kind: "error", text: "搜索设置已保存，但尚未配置 API Key；请输入后再保存。" }
        : { kind: "success", text: clear ? "搜索凭据已清除" : "搜索设置已保存" });
    } catch (cause: unknown) {
      if (!isCurrent()) return;
      const code = settingsDiagnosticCode(cause);
      const rejected = code !== null && SEARCH_WRITE_REJECTIONS.has(code);
      setSnapshot(confirmed);
      setReconciliationRequired(!rejected || code === "llm.workbench.web.settings_conflict" || code === "llm.workbench.web.credential_conflict");
      const partial = policySaved && stage === "credential";
      setNotice({
        kind: "error",
        text: rejected
          ? `${partial ? "搜索设置已保存，但凭据未保存。" : ""}${runtimeErrorText(cause, "搜索设置未保存，输入已保留。")}`
          : `${partial ? "搜索设置已保存，但凭据提交结果尚未确认。" : "提交结果尚未确认。"}请先核对保存状态；输入已保留，不会自动重提。`,
        code: rejected || code === "llm.workbench.web.persisted_rebuild_failed" || code === "llm.workbench.web.apply_failed" ? code : null,
      });
    } finally {
      applyInFlight.current = false;
      if (isCurrent()) setSaving(false);
    }
  };

  const reconcile = async () => {
    if (applyInFlight.current) return;
    applyInFlight.current = true;
    readEpoch.current += 1;
    setLoading(false);
    setSaving(true);
    const isCurrent = () => mounted.current && runtimeRef.current === runtime;
    try {
      const next = await runtime.webManagementSnapshot();
      if (!isCurrent()) return;
      setSnapshot(next);
      setReconciliationRequired(false);
      setRefreshRetainedDraft(false);
      setNotice({ kind: "success", text: "已读取当前设置，请核对保留的输入后再保存。" });
    } catch {
      if (isCurrent()) setNotice({ kind: "error", text: "保存状态读取失败，输入已保留；尚未确认的提交不会自动重提。" });
    } finally {
      applyInFlight.current = false;
      if (isCurrent()) setSaving(false);
    }
  };

  const selectBackend = (backend: SearchDraft["backend"]) => {
    if (draft === null || applyInFlight.current) return;
    setDraft({ ...draft, backend });
    if (!reconciliationRequired) setNotice(null);
  };

  const clearCredential = () => {
    if (
      snapshot === null ||
      applyInFlight.current || reconciliationRequired ||
      draft?.backend !== snapshot.backend ||
      snapshot.backend !== "deepseek_api" ||
      !snapshot.credential_present ||
      (typeof window !== "undefined" &&
        !window.confirm("确定清除当前搜索凭据吗？"))
    ) {
      return;
    }
    void saveSearch(true);
  };

  return (
    <div className="llm-settings__sections llm-settings__simple-page" data-settings-dirty={policyDirty || credential.length > 0 || reconciliationRequired}>
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>联网搜索</h3>
            <p>搜索请求仍通过易辰能力注册表的正式工具执行。</p>
          </div>
          <Search size={19} aria-hidden="true" />
        </header>
        {notice === null ? null : (
          <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>
            {notice.text}
          </LlmSettingsNotice>
        )}
        {refreshRetainedDraft ? (
          <LlmSettingsNotice kind="info">刷新没有替换未保存的搜索设置或密钥。保存时仍会校验原设置版本。</LlmSettingsNotice>
        ) : null}
        {loading && snapshot === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取搜索设置
          </div>
        ) : snapshot === null || draft === null ? null : (
          <div className="llm-settings__search-form">
            <fieldset className="llm-settings__choice-fieldset">
              <legend>搜索后端</legend>
              <div className="llm-settings__choice-grid">
                <label className="llm-settings__choice">
                  <input
                    type="radio"
                    name="search-backend"
                    checked={draft.backend === "local_no_api"}
                    disabled={saving}
                    onChange={() => selectBackend("local_no_api")}
                  />
                  <span>
                    <strong>360 搜索</strong>
                    <small>免 API Key，默认渠道</small>
                  </span>
                </label>
                <label className="llm-settings__choice">
                  <input
                    type="radio"
                    name="search-backend"
                    checked={draft.backend === "deepseek_api"}
                    disabled={saving}
                    onChange={() => selectBackend("deepseek_api")}
                  />
                  <span>
                    <strong>DeepSeek Search API</strong>
                    <small>使用自己的 API Key</small>
                  </span>
                </label>
              </div>
            </fieldset>
            <div className="llm-settings__form-grid">
              <label className="llm-settings__field">
                <span>默认结果数</span>
                <input
                  type="number"
                  min={1}
                  max={20}
                  value={draft.default_limit}
                  disabled={saving}
                  onChange={(event) => {
                    if (applyInFlight.current) return;
                    if (!reconciliationRequired) setNotice(null);
                    setDraft({ ...draft, default_limit: Number(event.target.value) });
                  }}
                />
              </label>
              <label className="llm-settings__field">
                <span>请求超时（秒）</span>
                <input
                  type="number"
                  min={2}
                  max={60}
                  step={1}
                  value={draft.request_timeout_seconds}
                  disabled={saving}
                  onChange={(event) => {
                    if (applyInFlight.current) return;
                    if (!reconciliationRequired) setNotice(null);
                    setDraft({ ...draft, request_timeout_seconds: Number(event.target.value) });
                  }}
                />
              </label>
            </div>
            {draft.backend === "deepseek_api" ? (
              <div className="llm-settings__credential-row">
                <label className="llm-settings__field">
                  <span>DeepSeek API Key</span>
                  <input
                    type="password"
                    value={credential}
                    disabled={saving}
                    placeholder="留空保留已保存的密钥"
                    autoComplete="off"
                    onChange={(event) => {
                      if (applyInFlight.current) return;
                      setCredential(event.target.value);
                      if (!reconciliationRequired) setNotice(null);
                    }}
                  />
                  <small>留空保留已保存的密钥；尚未配置时需填写</small>
                </label>
                <button
                  type="button"
                  disabled={saving || reconciliationRequired || snapshot.backend !== "deepseek_api" || !snapshot.credential_present}
                  aria-busy={saving}
                  onClick={clearCredential}
                >
                  <Trash2 size={15} aria-hidden="true" />
                  清除凭据
                </button>
              </div>
            ) : null}
            <div className="llm-settings__action-row">
              <span>
                设置版本 r{snapshot.revision} ·{" "}
                {reconciliationRequired ? "设置待核对" : policyDirty
                  ? draft.backend !== snapshot.backend ? "渠道待保存" : "搜索设置尚未保存"
                  : snapshot.availability === "available"
                    ? "可用"
                    : "待配置 API Key"}
              </span>
              {policyDirty || credential ? (
                <button type="button" className="llm-settings__secondary-action" disabled={saving}
                  onClick={() => {
                    setDraft(searchDraft(snapshot));
                    setCredential("");
                    if (!reconciliationRequired) setNotice(null);
                    setRefreshRetainedDraft(false);
                  }}>撤销修改</button>
              ) : null}
              {reconciliationRequired ? (
                <button type="button" className="llm-settings__secondary-action" disabled={saving} onClick={() => void reconcile()}>
                  <RefreshCw size={15} aria-hidden="true" />
                  核对保存状态
                </button>
              ) : null}
              <button
                type="button"
                disabled={saving || reconciliationRequired || (!policyDirty && !credentialDirty)}
                onClick={() => void saveSearch()}
                aria-busy={saving}
              >
                <Save size={15} aria-hidden="true" />
                保存搜索设置
              </button>
            </div>
          </div>
        )}
      </section>
    </div>
  );
}

function OcrSection({
  runtime,
  refreshToken,
}: Readonly<{
  runtime: LlmWorkbenchRuntimePort;
  refreshToken: number;
}>) {
  const [settings, setSettings] = useState<LlmWorkbenchOcrSettings | null>(
    null,
  );
  const [catalog, setCatalog] = useState<LlmWorkbenchOcrCatalogSnapshot | null>(
    null,
  );
  const [value, setValue] = useState<boolean | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const readEpoch = useRef(0);
  const savingRef = useRef(false);
  const ocrDraft = useRef({ settings, value });
  ocrDraft.current = { settings, value };

  useEffect(() => {
    void refreshToken;
    let active = true;
    const epoch = ++readEpoch.current;
    if (savingRef.current) return;
    setLoading(true);
    setError(null);
    void Promise.all([runtime.ocrSettings(), runtime.ocrCatalog()])
      .then(([next, nextCatalog]) => {
        if (!active || epoch !== readEpoch.current) return;
        const current = ocrDraft.current;
        if (current.settings === null || current.value === current.settings.enabled) {
          setSettings(next);
          setValue(next.enabled);
        }
        setCatalog(nextCatalog);
      })
      .catch((cause: unknown) => {
        if (!active || epoch !== readEpoch.current) return;
        setError(runtimeErrorText(cause, "OCR 设置读取失败"));
      })
      .finally(() => {
        if (active && epoch === readEpoch.current) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [refreshToken, runtime]);

  const save = async () => {
    if (
      settings === null ||
      value === null ||
      value === settings.enabled ||
      savingRef.current
    ) {
      return;
    }
    savingRef.current = true;
    readEpoch.current += 1;
    setLoading(false);
    setSaving(true);
    setError(null);
    try {
      const next = await runtime.updateOcrSettings(settings.revision, value);
      setSettings(next);
      setValue(next.enabled);
    } catch (cause: unknown) {
      setError(runtimeErrorText(cause, "OCR 设置保存失败"));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  return (
    <div className="llm-settings__sections llm-settings__simple-page" data-settings-dirty={settings !== null && value !== settings.enabled}>
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>OCR</h3>
            <p>开关来自 OCR 运行时设置；默认值以服务端读取结果为准。</p>
          </div>
          <Eye size={19} aria-hidden="true" />
        </header>
        {error === null ? null : (
          <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
        )}
        {loading && settings === null ? (
          <div className="llm-settings__placeholder" role="status">
            <LoaderCircle size={17} className="spin" aria-hidden="true" />
            正在读取 OCR 设置
          </div>
        ) : settings === null || value === null ? (
          <div className="llm-settings__placeholder" role="status">
            <strong>当前无法读取 OCR 设置</strong>
            <span>请稍后刷新。</span>
          </div>
        ) : (
          <div className="llm-settings__ocr-control">
            <label className="llm-settings__choice">
              <input
                type="checkbox"
                checked={value}
                disabled={saving}
                onChange={(event) => { setValue(event.target.checked); setError(null); }}
              />
              <span>
                <strong>启用 OCR</strong>
                <small>
                  {value !== settings.enabled ? "修改尚未保存" : value ? "当前已开启" : "当前已关闭"} · 设置版本 r
                  {settings.revision}
                </small>
              </span>
            </label>
            <button
              type="button"
              onClick={() => void save()}
              disabled={saving || value === settings.enabled}
              aria-busy={saving}
              {...effectAttributes("press_feedback")}
            >
              {saving ? (
                <LoaderCircle size={15} className="spin" aria-hidden="true" />
              ) : (
                <Save size={15} aria-hidden="true" />
              )}
              保存 OCR 设置
            </button>
          </div>
        )}
        {catalog === null ? null : (
          <div className="llm-settings__ocr-models">
            {catalog.models.map((model) => (
              <OcrModelPolicy
                key={model.model_id}
                model={model}
                runtime={runtime}
                onUpdated={(next) => {
                  readEpoch.current += 1;
                  setLoading(false);
                  setCatalog((current) => current === null ? current : ({
                    ...current,
                    models: current.models.map((item) =>
                      item.model_id === next.model_id ? next : item,
                    ),
                  }));
                }}
              />
            ))}
          </div>
        )}
      </section>
    </div>
  );
}

export function OcrModelPolicy({
  model,
  runtime,
  onUpdated,
}: Readonly<{
  model: LlmWorkbenchOcrModelDescriptor;
  runtime: LlmWorkbenchRuntimePort;
  onUpdated: (model: LlmWorkbenchOcrModelDescriptor) => void;
}>) {
  const [policy, setPolicy] = useState(model.policy);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const baseline = useRef(model.policy);
  const currentPolicy = useRef(policy);
  currentPolicy.current = policy;
  const [policyConflict, setPolicyConflict] = useState(false);
  const savingRef = useRef(false);
  useEffect(() => {
    if (savingRef.current) return;
    if (JSON.stringify(currentPolicy.current) !== JSON.stringify(baseline.current)) {
      setPolicyConflict(model.policy.policy_revision !== baseline.current.policy_revision);
      return;
    }
    baseline.current = model.policy;
    setPolicy(model.policy);
    setPolicyConflict(false);
  }, [model]);
  const save = async () => {
    if (savingRef.current || policyConflict) return;
    savingRef.current = true;
    setSaving(true);
    setError(null);
    try {
      const next = await runtime.updateOcrPolicy({
          model_id: model.model_id,
          expected_revision: baseline.current.policy_revision,
          timeout_ms: policy.timeout_ms,
          max_input_bytes: policy.max_input_bytes,
          max_output_bytes: policy.max_output_bytes,
          max_rss_bytes: policy.max_rss_bytes,
        });
      baseline.current = next.policy;
      setPolicy(next.policy);
      onUpdated(next);
    } catch (cause: unknown) {
      setError(runtimeErrorText(cause, "OCR 策略保存失败"));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const dirty = JSON.stringify(policy) !== JSON.stringify(baseline.current);
  return (
    <article className="llm-settings__ocr-model" data-settings-dirty={dirty}>
      <header>
        <div>
          <strong>{model.display_name}</strong>
          <small>
            {model.device.toUpperCase()} · r{model.policy.policy_revision}
          </small>
        </div>
        <span data-state={model.availability}>
          {model.availability === "available"
            ? "可用"
            : model.availability === "degraded"
              ? "降级"
              : "不可用"}
        </span>
      </header>
      <p>{llmWorkbenchErrorText(model.reason_code, model.detail)}</p>
      {error === null ? null : (
        <LlmSettingsNotice kind="error">{error}</LlmSettingsNotice>
      )}
      {policyConflict ? <LlmSettingsNotice kind="info">OCR 策略版本已变化，未覆盖当前草稿。请重新读取后再保存。</LlmSettingsNotice> : null}
      <div className="llm-settings__form-grid">
        <label className="llm-settings__field">
          <span>超时（毫秒）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_timeout_ms}
            value={policy.timeout_ms}
            disabled={saving}
            onChange={(event) =>
              setPolicy({ ...policy, timeout_ms: Number(event.target.value) })
            }
          />
        </label>
        <label className="llm-settings__field">
          <span>最大输入（字节）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_input_bytes}
            value={policy.max_input_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_input_bytes: Number(event.target.value),
              })
            }
          />
        </label>
        <label className="llm-settings__field">
          <span>最大输出（字节）</span>
          <input
            type="number"
            min={1}
            max={model.config.max_output_bytes}
            value={policy.max_output_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_output_bytes: Number(event.target.value),
              })
            }
          />
        </label>
        <label className="llm-settings__field">
          <span>最大内存（字节）</span>
          <input
            type="number"
            min={268435456}
            value={policy.max_rss_bytes}
            disabled={saving}
            onChange={(event) =>
              setPolicy({
                ...policy,
                max_rss_bytes: Number(event.target.value),
              })
            }
          />
        </label>
      </div>
      <div className="llm-settings__action-row">
        <span>{model.license_spdx}</span>
        {dirty || policyConflict ? <button type="button" className="llm-settings__secondary-action" disabled={saving} onClick={() => {
          baseline.current = model.policy;
          setPolicy(model.policy);
          setPolicyConflict(false);
          setError(null);
        }}>重新读取策略</button> : null}
        <button
          type="button"
          disabled={saving || policyConflict}
          aria-busy={saving}
          onClick={() => void save()}
        >
          {saving ? (
            <LoaderCircle size={15} className="spin" aria-hidden="true" />
          ) : dirty ? (
            <Save size={15} aria-hidden="true" />
          ) : (
            <RefreshCw size={15} aria-hidden="true" />
          )}
          {saving
            ? "正在检测，可能需要一些时间"
            : dirty
              ? "保存并检测"
              : "重新检测"}
        </button>
      </div>
    </article>
  );
}

function _OverviewSection({
  snapshot,
  draft,
  options,
  configuredMainModel,
  configuredChildCount,
  nameCatalog,
}: Readonly<{
  snapshot: LlmWorkbenchControlSnapshot;
  draft: LlmWorkbenchSettingsDraft;
  options: ReadonlyArray<LlmWorkbenchModelOption>;
  configuredMainModel: LlmWorkbenchModelOption | undefined;
  configuredChildCount: number;
  nameCatalog: LlmWorkbenchControlSnapshot["name_catalog"];
}>) {
  return (
    <div className="llm-settings__sections">
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>运行概况</h3>
            <p>
              这些信息来自当前 V2 Control snapshot，不代表渠道请求已经执行。
            </p>
          </div>
          <ShieldCheck size={22} aria-hidden="true" />
        </header>
        <dl className="llm-settings__metrics">
          <div>
            <dt>控制面</dt>
            <dd>V2 · 已读取</dd>
            <small>设置版本 r{snapshot.settings.settings_revision}</small>
          </div>
          <div>
            <dt>默认主模型</dt>
            <dd>
              {configuredMainModel === undefined
                ? "未配置"
                : optionDisplayName(configuredMainModel)}
            </dd>
            <small>{draft.defaultMainModelRef || "等待模型引用"}</small>
          </div>
          <div>
            <dt>子模型候选</dt>
            <dd>{configuredChildCount} 项</dd>
            <small>
              {draft.childModelSelectionPolicy === "main-agent-choice"
                ? "由主智能体选择"
                : "按允许列表顺序"}
            </small>
          </div>
          <div>
            <dt>模型目录</dt>
            <dd>{options.length} 项</dd>
            <small>
              {
                options.filter((option) => option.enabled && option.selectable)
                  .length
              }{" "}
              项可选
            </small>
          </div>
        </dl>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>当前执行边界</h3>
            <p>下一次任务会读取路由设置；正在运行的任务不会被当前页面改写。</p>
          </div>
          <Eye size={21} aria-hidden="true" />
        </header>
        <dl className="llm-settings__key-values">
          <div>
            <dt>主智能体并发</dt>
            <dd>{draft.activeMainSlots}</dd>
          </div>
          <div>
            <dt>每个主智能体的子任务并发</dt>
            <dd>{draft.childSlotsPerMain}</dd>
          </div>
          <div>
            <dt>上下文压缩目标</dt>
            <dd>{draft.compressionTargetTokens.toLocaleString()} tokens</dd>
          </div>
          <div>
            <dt>智能体名称语言</dt>
            <dd>
              {draft.agentNameDisplayLocale === "zh-CN" ? "中文" : "English"}
            </dd>
          </div>
        </dl>
      </section>

      <section className="llm-settings__section llm-settings__section--catalog">
        <header>
          <div>
            <h3>名称目录</h3>
            <p>名称分配属于 V2 运行时；这里只显示健康投影。</p>
          </div>
          <Database size={21} aria-hidden="true" />
        </header>
        {nameCatalog === undefined ? (
          <p className="llm-settings__muted">当前运行时未返回名称目录状态。</p>
        ) : (
          <dl className="llm-settings__key-values">
            <div>
              <dt>目录版本</dt>
              <dd>{nameCatalog.catalog_revision}</dd>
            </div>
            <div>
              <dt>可用主名称</dt>
              <dd>{nameCatalog.available_main_names}</dd>
            </div>
            <div>
              <dt>可用子名称</dt>
              <dd>{nameCatalog.available_child_names}</dd>
            </div>
            <div>
              <dt>状态</dt>
              <dd>{healthLabel(nameCatalog.status)}</dd>
            </div>
          </dl>
        )}
      </section>
    </div>
  );
}

function _RoutesSection({
  draft,
  options,
  selectableChatOptions,
  saving,
  onUpdate,
  onUpdateRole,
}: Readonly<{
  draft: LlmWorkbenchSettingsDraft;
  options: ReadonlyArray<LlmWorkbenchModelOption>;
  selectableChatOptions: ReadonlyArray<LlmWorkbenchModelOption>;
  saving: boolean;
  onUpdate: (patch: Partial<LlmWorkbenchSettingsDraft>) => void;
  onUpdateRole: (role: LlmWorkbenchRole, value: string) => void;
}>) {
  const mainRole = ROLE_DEFINITIONS[0];
  const mainOptions = optionForSelection(
    options,
    draft.defaultMainModelRef,
    mainRole,
  );

  return (
    <div className="llm-settings__sections">
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>主模型与子模型</h3>
            <p>模型引用来自公开模型目录；私有渠道绑定与凭据不会在这里回显。</p>
          </div>
          <SlidersHorizontal size={21} aria-hidden="true" />
        </header>
        <div className="llm-settings__form-grid">
          <label className="llm-settings__field">
            <span>默认主模型</span>
            <select
              value={draft.defaultMainModelRef}
              disabled={saving}
              onChange={(event) =>
                onUpdate({ defaultMainModelRef: event.target.value })
              }
            >
              <option value="">未配置</option>
              {mainOptions.map((option) =>
                roleSupportsOption(option, mainRole) ? (
                  <option
                    key={option.model_option_ref}
                    value={option.model_option_ref}
                  >
                    {optionDisplayName(option)}
                  </option>
                ) : (
                  <UnavailableConfiguredOption
                    key={option.model_option_ref}
                    option={option}
                  />
                ),
              )}
            </select>
            {draft.defaultMainModelRef === "" ? (
              <small>未设置时由工作台运行时选择有效路由。</small>
            ) : (
              configuredOptionHint(mainOptions, draft.defaultMainModelRef)
            )}
          </label>
          <label className="llm-settings__field">
            <span>子模型选择策略</span>
            <select
              value={draft.childModelSelectionPolicy}
              disabled={saving}
              onChange={(event) =>
                onUpdate({
                  childModelSelectionPolicy: event.target.value as
                    | "main-agent-choice"
                    | "controller-preferred-order",
                })
              }
            >
              <option value="main-agent-choice">由主智能体选择</option>
              <option value="controller-preferred-order">按允许列表顺序</option>
            </select>
            <small>该策略在下一次任务获取子模型时生效。</small>
          </label>
        </div>

        <fieldset className="llm-settings__choice-fieldset">
          <legend>允许的子模型</legend>
          <p>只允许选择当前目录声明为可用且支持对话操作的模型。</p>
          {selectableChatOptions.length === 0 ? (
            <p className="llm-settings__muted">当前没有可选的对话模型。</p>
          ) : (
            <div className="llm-settings__choice-grid">
              {selectableChatOptions.map((option) => {
                const checked = draft.allowedChildModelRefs.includes(
                  option.model_option_ref,
                );
                return (
                  <label
                    key={option.model_option_ref}
                    className="llm-settings__choice"
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={saving}
                      onChange={(event) =>
                        onUpdate({
                          allowedChildModelRefs: event.target.checked
                            ? [
                                ...draft.allowedChildModelRefs,
                                option.model_option_ref,
                              ]
                            : draft.allowedChildModelRefs.filter(
                                (value) => value !== option.model_option_ref,
                              ),
                        })
                      }
                    />
                    <span>
                      <strong>{optionDisplayName(option)}</strong>
                      <ModelOptionHint option={option} />
                    </span>
                  </label>
                );
              })}
            </div>
          )}
          {draft.allowedChildModelRefs.some(
            (ref) =>
              !selectableChatOptions.some(
                (option) => option.model_option_ref === ref,
              ),
          ) ? (
            <p className="llm-settings__warning">
              当前允许列表包含目录中不可选的引用；保存前请移除它们。
            </p>
          ) : null}
        </fieldset>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>八类角色默认模型</h3>
            <p>
              每个角色都遵循 V2 的操作与能力校验，视觉角色额外要求视觉输入。
            </p>
          </div>
          <Wrench size={21} aria-hidden="true" />
        </header>
        <div className="llm-settings__role-grid">
          {ROLE_DEFINITIONS.map((role) => {
            const currentRef = draft.roleDefaultModelRefs[role.key] ?? "";
            const roleOptions = optionForSelection(options, currentRef, role);
            return (
              <label className="llm-settings__field" key={role.key}>
                <span>{role.label}</span>
                <select
                  value={currentRef}
                  disabled={saving}
                  onChange={(event) =>
                    onUpdateRole(role.key, event.target.value)
                  }
                >
                  <option value="">未配置</option>
                  {roleOptions.map((option) =>
                    roleSupportsOption(option, role) ? (
                      <option
                        key={option.model_option_ref}
                        value={option.model_option_ref}
                      >
                        {optionDisplayName(option)}
                      </option>
                    ) : (
                      <UnavailableConfiguredOption
                        key={option.model_option_ref}
                        option={option}
                      />
                    ),
                  )}
                </select>
                <small>{role.hint}</small>
              </label>
            );
          })}
        </div>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>推理选项</h3>
            <p>V2 只保存推理选项引用，不在此页重复维护提供商的高级 JSON。</p>
          </div>
          <Settings2 size={21} aria-hidden="true" />
        </header>
        <label className="llm-settings__field llm-settings__field--wide">
          <span>默认推理选项引用</span>
          <input
            type="text"
            value={draft.defaultReasoningOptionRef}
            disabled={saving}
            onChange={(event) =>
              onUpdate({ defaultReasoningOptionRef: event.target.value })
            }
            spellCheck={false}
          />
          <small>例如 reasoning.standard；引用必须由 V2 配置校验。</small>
        </label>
      </section>
    </div>
  );
}

function configuredOptionHint(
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

function ExecutionSection({
  draft,
  options,
  saving,
  onUpdate,
}: Readonly<{
  draft: LlmWorkbenchSettingsDraft;
  options: ReadonlyArray<LlmWorkbenchModelOption>;
  saving: boolean;
  onUpdate: (patch: Partial<LlmWorkbenchSettingsDraft>) => void;
}>) {
  const selectableChatOptions = options.filter(
    (option) =>
      option.enabled && option.selectable && option.operations.includes("chat"),
  );
  const updateNumber = (
    field: "activeMainSlots" | "childSlotsPerMain" | "compressionTargetTokens",
    value: string,
  ) => {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) onUpdate({ [field]: parsed });
  };

  return (
    <div className="llm-settings__sections">
      <section className="llm-settings__section">
        <header>
          <div>
            <h3>执行容量</h3>
            <p>容量设置按照 V2 生命周期边界生效，不包含旧版固定尝试次数。</p>
          </div>
          <Settings2 size={21} aria-hidden="true" />
        </header>
        <div className="llm-settings__form-grid">
          <label className="llm-settings__field">
            <span>主智能体并发</span>
            <input
              type="number"
              min={1}
              value={draft.activeMainSlots}
              disabled={saving}
              onChange={(event) =>
                updateNumber("activeMainSlots", event.target.value)
              }
            />
            <small>下一次获取主智能体时生效。</small>
          </label>
          <label className="llm-settings__field">
            <span>每个主智能体的子任务并发</span>
            <input
              type="number"
              min={0}
              value={draft.childSlotsPerMain}
              disabled={saving}
              onChange={(event) =>
                updateNumber("childSlotsPerMain", event.target.value)
              }
            />
            <small>下一次获取主智能体时生效。</small>
          </label>
          <label className="llm-settings__field">
            <span>工作台上下文宽度</span>
            <input
              type="number"
              min={1}
              step={1000}
              value={draft.compressionTargetTokens}
              disabled={saving}
              onChange={(event) =>
                updateNumber("compressionTargetTokens", event.target.value)
              }
            />
            <small>
              下一次任务创建时读取；用于工作台压缩触发，不代表渠道输出上限。
            </small>
          </label>
          <label className="llm-settings__field">
            <span>智能体名称显示语言</span>
            <select
              value={draft.agentNameDisplayLocale}
              disabled={saving}
              onChange={(event) =>
                onUpdate({
                  agentNameDisplayLocale: event.target.value as "zh-CN" | "en",
                })
              }
            >
              <option value="zh-CN">中文</option>
              <option value="en">English</option>
            </select>
            <small>名称投影设置会立即影响新显示内容。</small>
          </label>
        </div>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>子任务模型</h3>
            <p>这些设置只影响下一次任务的子模型选择。</p>
          </div>
          <SlidersHorizontal size={19} aria-hidden="true" />
        </header>
        <div className="llm-settings__form-grid">
          <label className="llm-settings__field">
            <span>子模型选择策略</span>
            <select
              value={draft.childModelSelectionPolicy}
              disabled={saving}
              onChange={(event) =>
                onUpdate({
                  childModelSelectionPolicy: event.target.value as
                    | "main-agent-choice"
                    | "controller-preferred-order",
                })
              }
            >
              <option value="main-agent-choice">由主智能体选择</option>
              <option value="controller-preferred-order">按允许列表顺序</option>
            </select>
          </label>
          <label className="llm-settings__field">
            <span>默认推理选项引用</span>
            <input
              type="text"
              value={draft.defaultReasoningOptionRef}
              disabled={saving}
              onChange={(event) =>
                onUpdate({ defaultReasoningOptionRef: event.target.value })
              }
              spellCheck={false}
            />
          </label>
        </div>
        <fieldset className="llm-settings__choice-fieldset">
          <legend>允许的子模型</legend>
          {selectableChatOptions.length === 0 ? (
            <p className="llm-settings__muted">当前没有可选的对话模型。</p>
          ) : (
            <div className="llm-settings__choice-grid">
              {selectableChatOptions.map((option) => {
                const checked = draft.allowedChildModelRefs.includes(
                  option.model_option_ref,
                );
                return (
                  <label
                    className="llm-settings__choice"
                    key={option.model_option_ref}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={saving}
                      onChange={(event) =>
                        onUpdate({
                          allowedChildModelRefs: event.target.checked
                            ? [
                                ...draft.allowedChildModelRefs,
                                option.model_option_ref,
                              ]
                            : draft.allowedChildModelRefs.filter(
                                (value) => value !== option.model_option_ref,
                              ),
                        })
                      }
                    />
                    <span>
                      <strong>{optionDisplayName(option)}</strong>
                      <ModelOptionHint option={option} />
                    </span>
                  </label>
                );
              })}
            </div>
          )}
        </fieldset>
      </section>

      <section className="llm-settings__section">
        <header>
          <div>
            <h3>生效边界</h3>
            <p>页面不会重启工作台，也不会修改已经运行的任务。</p>
          </div>
          <Activity size={21} aria-hidden="true" />
        </header>
        <dl className="llm-settings__effect-list">
          <div>
            <dt>下一次任务</dt>
            <dd>模型路由、允许的子模型、推理选项与工作台上下文宽度</dd>
          </div>
          <div>
            <dt>下一次获取</dt>
            <dd>主智能体并发与子任务并发</dd>
          </div>
          <div>
            <dt>投影显示</dt>
            <dd>智能体名称语言</dd>
          </div>
        </dl>
      </section>
    </div>
  );
}

type ProviderModelDraft = Readonly<{
  draft_key: string;
  model_id: string;
  provider_model: string;
  operations: ReadonlyArray<string>;
  capabilitiesText: string;
  default_parameters: Readonly<Record<string, unknown>>;
  defaultParametersText: string;
}>;

type ProviderChannelDraft = Readonly<{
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

const CHANNEL_ROLE_OPTIONS = [
  ["chat", "对话"],
  ["vision", "视觉"],
  ["embedding", "嵌入"],
  ["rerank", "重排"],
  ["image_generation", "图像生成"],
  ["video_generation", "视频生成"],
  ["speech_to_text", "语音识别"],
  ["text_to_speech", "语音合成"],
] as const;

const MODEL_OPERATION_OPTIONS = [
  ["chat", "对话"],
  ["embedding", "嵌入"],
  ["rerank", "重排"],
  ["image_generation", "图像生成"],
  ["video_generation", "视频生成"],
  ["speech_to_text", "语音识别"],
  ["text_to_speech", "语音合成"],
] as const;

let providerModelDraftSequence = 0;

class ProviderDraftValidationError extends Error {}

function emptyProviderModelDraft(operation = "chat"): ProviderModelDraft {
  providerModelDraftSequence += 1;
  return {
    draft_key: `new-model-${providerModelDraftSequence}`,
    model_id: "",
    provider_model: "",
    operations: [operation],
    capabilitiesText: "",
    default_parameters: {},
    defaultParametersText: "{}",
  };
}

function formattedJsonObject(value: Readonly<Record<string, unknown>>): string {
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
    throw new ProviderDraftValidationError("Headers 的名称和值都必须是字符串");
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
      `${ignoredOutputLimit} 不属于工作台设置；请使用执行设置中的上下文宽度`,
    );
  }
  return parsed;
}

function providerModelSupportsRole(
  model: ProviderModelDraft,
  role: (typeof ROLE_DEFINITIONS)[number],
): boolean {
  if (model.draft_key.startsWith("new-model-")) return true;
  if (!model.operations.includes(role.operation)) return false;
  if (role.key !== "vision") return true;
  return model.capabilitiesText
    .split(",")
    .some((capability) => capability.trim() === "vision_input");
}

function providerChannelDraft(
  projection: LlmWorkbenchProviderChannelProjection,
): ProviderChannelDraft {
  return {
    ...projection.channel,
    headersText: formattedJsonObject(projection.channel.headers),
    optionsText: formattedJsonObject(projection.channel.options),
    models: projection.channel.models.map((model, index) => ({
      draft_key: `existing-${projection.channel.channel_id}-${index}`,
      ...model,
      capabilitiesText: model.capabilities.join(", "),
      defaultParametersText: formattedJsonObject(model.default_parameters),
    })),
  };
}

function emptyProviderChannelDraft(channelRole = "chat"): ProviderChannelDraft {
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

function providerChannelPayload(
  draft: ProviderChannelDraft,
): LlmWorkbenchProviderChannel {
  return {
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
      capabilities: model.capabilitiesText
        .split(",")
        .map((item) => item.trim())
        .filter(
          (item, index, values) =>
            item !== "" && values.indexOf(item) === index,
        ),
      default_parameters: parseProviderModelDefaultParameters(
        model.defaultParametersText,
      ),
    })),
    options: parseProviderJsonObject(draft.optionsText, "渠道 options"),
  };
}

function validateProviderChannelInput(
  channel: LlmWorkbenchProviderChannel,
): void {
  for (const [value, label] of [
    [channel.channel_id, "渠道 ID"],
    [channel.provider_id, "提供商 ID"],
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
    throw new ProviderDraftValidationError("请填写基础地址。");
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
      throw new ProviderDraftValidationError(`${label}没有填写提供商模型名。`);
    }
    if (Array.from(model.provider_model).length > 256) {
      throw new ProviderDraftValidationError(
        `${label}的提供商模型名不能超过 256 个字符。`,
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

function providerErrorText(error: unknown): string {
  const code =
    typeof error === "object" && error !== null && "code" in error
      ? String((error as { code?: unknown }).code ?? "")
      : "";
  if (error instanceof ProviderDraftValidationError) return error.message;
  return llmWorkbenchErrorText(code, "渠道操作失败，请核对当前状态后重试。");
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
      <span><strong>指定推理档位</strong><small>不接受推理档位的模型可关闭；关闭后不发送此参数。</small></span>
    </label>
    <label className="llm-settings__field"><span>推理强度</span>
      <select value={state.effort} disabled={unavailable || !state.enabled}
        onChange={event => onChange(writeOpenAIReasoning(text, true, event.target.value))}>
        {options.map(effort => <option key={effort} value={effort}>{effort}</option>)}
        {!options.includes(state.effort) ? <option value={state.effort}>当前值：{state.effort}</option> : null}
      </select>
      {state.error ? <small role="alert">{state.error}</small> : null}
      {state.enabled && unsupported ? <small role="alert">请改选此模型支持的档位，或关闭指定档位。</small> : null}
    </label>
  </div>;
}

function ProviderChannelEditor({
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
  activeRole?: (typeof ROLE_DEFINITIONS)[number];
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
  const hasOpenAIProtocol = draft.adapter.trim() === "openai" &&
    ["chat", "vision"].includes(draft.channel_role);
  let protocolOptions: Record<string, unknown> | null = null;
  if (hasOpenAIProtocol) {
    try { protocolOptions = parseProviderJsonObject(draft.optionsText, "渠道 options"); }
    catch { /* Preserve an incomplete advanced draft instead of replacing it. */ }
  }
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
        activeRole === undefined ||
        providerModelSupportsRole(model, activeRole),
    );

  return (
    <div className="llm-settings__channel-editor">
      <header className="llm-settings__channel-editor-header">
        <div>
          <h4>{editingNew ? "新增渠道" : draft.channel_id}</h4>
          <p>
            {readOnly
              ? "系统渠道只读；可查看公开模型与渠道 API 密钥（key）状态。"
              : "渠道配置用于后续创建的智能体；正在执行的步骤不会被中断。"}
          </p>
        </div>
        {editingNew ? (
          <button
            type="button"
            aria-label="取消新增渠道"
            title="取消新增渠道"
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
        <label className="llm-settings__field">
          <span>渠道 ID</span>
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
        <label className="llm-settings__field">
          <span>提供商 ID</span>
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
        <label className="llm-settings__field">
          <span>适配器</span>
          <input
            type="text"
            value={draft.adapter}
            disabled={disabled}
            onChange={(event) => setDraftValue("adapter", event.target.value)}
            spellCheck={false}
          />
        </label>
        <label className="llm-settings__field">
          <span>渠道角色</span>
          <select
            value={draft.channel_role}
            disabled={disabled}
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
        <label className="llm-settings__field llm-settings__field--wide">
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
          <label className="llm-settings__field">
            <span>API 类型</span>
            <select
              value={protocolValue}
              disabled={disabled || protocolOptions === null}
              title={protocolOptions === null ? "请先修正高级选项中的 JSON" : undefined}
              onChange={(event) => {
                if (protocolOptions === null) return;
                const options = { ...protocolOptions };
                if (event.target.value) options.api_variant = event.target.value;
                else delete options.api_variant;
                setDraftValue("optionsText", formattedJsonObject(options));
              }}
            >
              <option value="">自动（按渠道地址）</option>
              <option value="responses">Responses API</option>
              <option value="openai_chat_completions">Chat Completions API</option>
              {!["", "responses", "openai_chat_completions"].includes(protocolValue)
                ? <option value={protocolValue}>当前值：{protocolValue}</option> : null}
            </select>
            <small>OpenAI 官方默认使用 Responses；兼容服务按其支持的接口选择。</small>
          </label>
        ) : null}
        <label className="llm-settings__field">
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
        <label className="llm-settings__field">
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
              <h4>渠道 API 密钥（key）</h4>
              <p>
                同一渠道下的模型共用此密钥，不是单个模型的配置；仅写入安全存储。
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
              aria-label="渠道 API 密钥（key）"
              value={credentialValue}
              disabled={disabled}
              onChange={(event) => onCredentialValue(event.target.value)}
              placeholder={
                projection?.credential?.credential_present
                  ? "留空保留现有密钥"
                  : "输入渠道 API 密钥"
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
            <strong>允许原生搜索</strong>
            <small>仅保存渠道声明，不代表搜索请求已完成探测。</small>
          </span>
        </label>
      </div>

      <details className="llm-settings__advanced-editor">
        <summary>渠道高级选项</summary>
        <div className="llm-settings__advanced-grid">
          <label className="llm-settings__field">
            <span>Headers JSON</span>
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
            <small>认证、Cookie 和协议 framing headers 会被后端拒绝。</small>
          </label>
          <label className="llm-settings__field">
            <span>渠道 options JSON</span>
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
            <small>仅填写供应商要求的扩展选项；敏感字段会被后端拒绝。</small>
          </label>
        </div>
      </details>

      <section className="llm-settings__models-editor">
        <header>
          <div>
            <h4>渠道模型</h4>
            <p>
              {activeRole === undefined
                ? "保存后的模型自动进入可用目录，连接测试不创建对话或写入记忆。"
                : `仅显示${activeRole.label}支持的模型；保存后参与路由，测试不创建对话或写入记忆。`}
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
            {activeRole === undefined
              ? "尚未添加模型。"
              : `当前渠道尚未添加${activeRole.label}。`}
          </p>
        ) : (
          <div className="llm-settings__model-edit-list">
            {visibleModelEntries.map(({ model, index }, visibleIndex) => (
              <div className="llm-settings__model-edit" key={model.draft_key}>
                <div className="llm-settings__model-edit-header">
                  <strong>模型 {visibleIndex + 1}</strong>
                  <ModelConnectionTestButton
                    channelId={draft.channel_id} modelId={model.model_id}
                    disabled={busy || locked || dirty || editingNew || !model.model_id}
                    test={onTest}
                  />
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
                  <label className="llm-settings__field">
                    <span>模型 ID</span>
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
                  <label className="llm-settings__field">
                    <span>提供商模型名</span>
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
                </div>
                {hasOpenAIProtocol ? <OpenAIReasoningFields text={model.defaultParametersText}
                  model={model.provider_model} disabled={disabled}
                  onChange={text => updateModel(index, { defaultParametersText: text })} /> : null}
                <details className="llm-settings__model-details">
                  <summary>能力、操作与默认参数</summary>
                  <label className="llm-settings__field">
                    <span>能力引用</span>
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
                    {MODEL_OPERATION_OPTIONS.map(([value, label]) => {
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
                <label className="llm-settings__field llm-settings__model-parameters">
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
                    可设置 temperature、top_p 等 transport
                    参数；工作台不会发送输出 token 上限。
                  </small>
                </label>
                </details>
              </div>
            ))}
          </div>
        )}
      </section>

      <footer className="llm-settings__channel-savebar">
        <span className="llm-settings__channel-draft-status" role="status">
          {busy
            ? "正在保存渠道，输入暂不可修改"
            : reconciliationRequired
              ? "上次保存结果待核对，草稿已保留"
              : locked
                ? "上次保存结果未确认，草稿已保留"
                : dirty
                  ? "渠道修改尚未保存"
                  : readOnly
                    ? "系统渠道只读"
                    : "当前渠道配置已保存"}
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
            删除渠道
          </button>
        ) : (
          <span>{readOnly ? "系统渠道只读" : "新渠道尚未保存"}</span>
        )}
        {(dirty || locked) && !readOnly ? (
          <button
            type="button"
            onClick={onReload}
            disabled={busy}
            aria-busy={busy}
            title="放弃草稿并重新读取渠道"
          >
            <RefreshCw size={15} aria-hidden="true" />
            重新载入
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
              ? "重试保存"
              : "保存渠道"}
        </button>
      </footer>
    </div>
  );
}
