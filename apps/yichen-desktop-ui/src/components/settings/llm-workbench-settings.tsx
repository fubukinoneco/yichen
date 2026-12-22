import { Bot, Database, LoaderCircle, Package, RefreshCw, Save, Settings2, ShieldCheck, SlidersHorizontal, Wrench } from "lucide-react";
import { isTauri } from "@tauri-apps/api/core";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

import { llmWorkbenchErrorText, runtimeErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import { beichenChannelsRuntime, type BeichenChannelsRuntime } from "../../platform/beichen-channels-runtime.js";
import { interactiveConversationRuntime } from "../../platform/interactive-conversation-runtime.js";
import type { InteractivePluginRuntime } from "../../platform/interactive-plugin-runtime.js";
import { workbenchChannelCacheRuntime, type WorkbenchChannelCacheRuntime } from "../../platform/llm-workbench-channel-cache.js";
import { workbenchPermissionRuntime, type WorkbenchPermissionRuntime } from "../../platform/workbench-permissions.js";
import { workbenchCommandStatusRuntime, type WorkbenchCommandStatusRuntime } from "../../platform/workbench-command-status.js";
import { compactionPreferenceRuntime, type CompactionPreferenceRuntime } from "../../platform/workbench-compaction-preference.js";
import { workbenchChildModelNotesRuntime, type ChildModelNotesRuntime } from "../../platform/workbench-child-model-notes.js";
import { workbenchVoiceSettingsRuntime, type WorkbenchVoiceSettingsRuntime } from "../../platform/workbench-voice-settings.js";
import {
  llmWorkbenchRuntime,
  type LlmWorkbenchControlSnapshot,
  type LlmWorkbenchRuntimePort,
} from "../../platform/llm-workbench-runtime.js";
import { observeLlmWorkbenchInitialLoad, type LlmWorkbenchInitialLoadPhase } from "./llm-workbench-initial-load.js";
import { useWorkbenchPrimarySearchSettings, WorkbenchPrimarySearchChannelSettings } from "./beichen/search-channel-settings.js";
import { AgentsSection } from "./llm-workbench/agents.js";
import { ChannelCacheSettings } from "./llm-workbench/channel-cache.js";
import { CompactionPreferenceSettings } from "./llm-workbench/compaction-preference.js";
import { useChildModelNotes } from "./llm-workbench/child-model-notes.js";
import { useWorkbenchVoiceRoleSettings } from "./llm-workbench/voice-role-settings.js";
import { SequencePreferenceSettings } from "./llm-workbench/sequence-preference.js";
import { sequencePreferenceRuntime, type SequencePreferenceRuntime } from "../../platform/workbench-sequence-preference.js";
import {
  isLlmWorkbenchSectionDirty,
  llmWorkbenchDraft,
  llmWorkbenchSectionPatch,
  mergeLlmWorkbenchSection,
  rebaseLlmWorkbenchDraft,
  sameChildren,
  type EditableSettingsSection,
  type LlmWorkbenchSettingsDraft,
} from "./llm-workbench/control-draft.js";
import { DiagnosticsSection } from "./llm-workbench/diagnostics.js";
import { ExecutionSection, validExecutionCapacity } from "./llm-workbench/execution.js";
import { ModelsSection } from "./llm-workbench/models.js";
import { PermissionSettings } from "./llm-workbench/permissions.js";
import { OcrSection, useWorkbenchOcrSettings } from "./llm-workbench/ocr.js";
import { WorkbenchPluginSettings } from "./llm-workbench/plugins.js";
import { projectPluginSkillLimitRuntime, type ProjectPluginSkillLimitRuntime } from "../../platform/project-plugin-skill-limit.js";
import { LlmSettingsNotice } from "./llm-workbench/shared.js";
import { ToolsSection, type ToolDirectoryPage } from "./llm-workbench/tools.js";
import { settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsNav, SettingsPageActions, SettingsSaveStatus } from "./shared/settings-primitives.js";

import "./llm-workbench-settings.css";

export { llmWorkbenchDraft, llmWorkbenchPatch, llmWorkbenchSectionPatch, type LlmWorkbenchSettingsDraft } from "./llm-workbench/control-draft.js";
export { OcrModelPolicy } from "./llm-workbench/ocr.js";
export { parseProviderJsonObject, parseProviderModelDefaultParameters } from "./llm-workbench/provider-draft.js";
export { ProviderChannelEditSession } from "./llm-workbench/provider-session.js";
export { SearchSection } from "./llm-workbench/search.js";

const SETTINGS_SECTIONS = [
  { id: "models", label: "工作台默认模型", icon: SlidersHorizontal },
  { id: "execution", label: "运行与并发", icon: Settings2, tone: "blue" },
  { id: "agents", label: "智能体", icon: Bot, tone: "violet" },
  { id: "permissions", label: "权限与审批", icon: ShieldCheck, tone: "amber" },
  { id: "tools", label: "工具与扩展", icon: Wrench, tone: "blue" },
  { id: "plugins", label: "插件", icon: Package, tone: "violet" },
  { id: "diagnostics", label: "数据与诊断", icon: Database },
] as const;

type SettingsSection = (typeof SETTINGS_SECTIONS)[number]["id"];
type ToolPage = ToolDirectoryPage;
type SettingsPage = SettingsSection | ToolPage;
type InitialSection = SettingsPage | "overview" | "routes" | "services" | "search" | "ocr";

const TOOL_PAGES: ReadonlyArray<{ id: ToolPage; label: string }> = [
  { id: "tools", label: "工具目录" },
  { id: "skills", label: "技能" },
  { id: "mcp", label: "MCP" },
];

const EDITABLE_SECTIONS = ["models", "execution", "agents"] as const;
const EMPTY_OPTIONS = [] as const;

function normalizeSettingsPage(section: InitialSection): SettingsPage {
  if (section === "overview" || section === "routes" || section === "services" || section === "search") return "models";
  if (section === "ocr") return "models";
  return section;
}

function isToolPage(page: SettingsPage): page is ToolPage {
  return TOOL_PAGES.some((item) => item.id === page);
}

type Notice = Readonly<{ kind: "error" | "info" | "success"; text: string; code?: string | null }>;
type ModelSaveStep = Readonly<{
  name: string; dirty: boolean; ready: boolean; save?: (() => Promise<boolean>) | undefined; requires?: string | undefined;
}>;

export function LlmWorkbenchSettingsPanel({
  runtime = llmWorkbenchRuntime,
  channelCache = workbenchChannelCacheRuntime,
  searchRuntime = beichenChannelsRuntime,
  sequencePreference = sequencePreferenceRuntime,
  permissionRuntime = workbenchPermissionRuntime,
  commandStatus = isTauri() ? workbenchCommandStatusRuntime : undefined,
  compactionPreference = isTauri() ? compactionPreferenceRuntime : undefined,
  pluginRuntime = isTauri() ? interactiveConversationRuntime.plugins : undefined,
  pluginSkillLimit = isTauri() ? projectPluginSkillLimitRuntime : undefined,
  childModelNotesRuntime = isTauri() ? workbenchChildModelNotesRuntime : undefined,
  voiceRoleSettingsRuntime = isTauri() ? workbenchVoiceSettingsRuntime : undefined,
  onOpenApprovalChannels,
  onOpenExternalCliSettings,
  initialSnapshot,
  initialSection = "models",
}: Readonly<{
  runtime?: LlmWorkbenchRuntimePort;
  channelCache?: WorkbenchChannelCacheRuntime;
  searchRuntime?: Pick<BeichenChannelsRuntime, "searchSnapshot" | "searchApply">;
  sequencePreference?: SequencePreferenceRuntime;
  permissionRuntime?: WorkbenchPermissionRuntime;
  commandStatus?: WorkbenchCommandStatusRuntime;
  compactionPreference?: CompactionPreferenceRuntime;
  pluginRuntime?: InteractivePluginRuntime;
  pluginSkillLimit?: ProjectPluginSkillLimitRuntime;
  childModelNotesRuntime?: ChildModelNotesRuntime;
  voiceRoleSettingsRuntime?: WorkbenchVoiceSettingsRuntime;
  onOpenApprovalChannels?: (() => void) | undefined;
  onOpenExternalCliSettings?: (() => void) | undefined;
  initialSnapshot?: LlmWorkbenchControlSnapshot;
  initialSection?: InitialSection;
}>) {
  const [readRequest, setReadRequest] = useState({ attempt: 0, rebase: false });
  const { attempt } = readRequest;
  const [pageRefresh, setPageRefresh] = useState<Partial<Record<SettingsPage, number>>>({});
  const [page, setPage] = useState<SettingsPage>(() => normalizeSettingsPage(initialSection));
  const [toolPage, setToolPage] = useState<ToolPage>(() => isToolPage(page) ? page : "tools");
  const [visited, setVisited] = useState<ReadonlySet<SettingsPage>>(() => new Set([page]));
  const pane = useRef<HTMLDivElement>(null);
  const activeSection = isToolPage(page) ? "tools" : page;
  const [snapshot, setSnapshot] = useState<LlmWorkbenchControlSnapshot | null>(initialSnapshot ?? null);
  const [draft, setDraft] = useState<LlmWorkbenchSettingsDraft | null>(() =>
    initialSnapshot === undefined ? null : llmWorkbenchDraft(initialSnapshot),
  );
  const [loading, setLoading] = useState(initialSnapshot === undefined);
  const settingsBaseline = useRef({ draft, revision: initialSnapshot?.settings.settings_revision ?? 0 });
  const currentDraft = useRef(draft);
  currentDraft.current = draft;
  const settingsDirty = useRef(false);
  const loadEpoch = useRef(0);
  const refreshControl = useCallback(() => setReadRequest((old) => ({ attempt: old.attempt + 1, rebase: false })), []);
  const hasSnapshot = useRef(initialSnapshot !== undefined);
  const [initialLoadPhase, setInitialLoadPhase] = useState<LlmWorkbenchInitialLoadPhase | null>(
    initialSnapshot === undefined ? "loading" : null,
  );
  const savingRef = useRef(false);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [modelsReport, setModelsReport] = useState<Notice | null>(null);
  const [modelsNeedRead, setModelsNeedRead] = useState(false);
  const [refreshingChannels, setRefreshingChannels] = useState(false);
  const [channelReadToken, setChannelReadToken] = useState(0);
  const onSearchCacheRefreshed = useCallback(() => {
    setChannelReadToken((value) => value + 1);
    refreshControl();
  }, [refreshControl]);
  const [sequencePending, setSequencePending] = useState(false);
  const modelsLoaded = visited.has("models") && snapshot?.model_settings != null;
  const childNotes = useChildModelNotes(childModelNotesRuntime, page === "models" && snapshot?.model_settings != null, attempt);
  const voiceRoles = useWorkbenchVoiceRoleSettings(voiceRoleSettingsRuntime, page === "models" && snapshot?.model_settings != null, attempt);
  const ocr = useWorkbenchOcrSettings(runtime, modelsLoaded, pageRefresh.models ?? 0);
  const search = useWorkbenchPrimarySearchSettings(searchRuntime, channelCache, modelsLoaded, pageRefresh.models ?? 0, onSearchCacheRefreshed);

  useLayoutEffect(() => {
    if (pane.current) pane.current.scrollTop = 0;
  }, [page]);

  useEffect(() => {
    let active = true;
    const epoch = ++loadEpoch.current;
    setLoading(true);
    const receive = (next: LlmWorkbenchControlSnapshot) => {
      if (!active || epoch !== loadEpoch.current || next.settings.settings_revision < settingsBaseline.current.revision) return;
      hasSnapshot.current = true;
      setSnapshot(next);
      const nextDraft = llmWorkbenchDraft(next);
      const previous = settingsBaseline.current.draft;
      if (!settingsDirty.current || readRequest.rebase || nextDraft === null) {
        const retained = readRequest.rebase && nextDraft && previous && currentDraft.current ?
          rebaseLlmWorkbenchDraft(currentDraft.current, previous, nextDraft) : nextDraft;
        settingsBaseline.current = { draft: nextDraft, revision: next.settings.settings_revision };
        setDraft(retained);
        if (readRequest.rebase) setModelsNeedRead(false);
      }
      setNotice((previous) => previous?.kind === "success" ? previous : null);
      setInitialLoadPhase(null);
    };
    const failed = (error: unknown) => {
      if (!active || epoch !== loadEpoch.current) return;
      setNotice({
        kind: "error",
        text: runtimeErrorText(error, "对话工作台设置暂时不可用"),
        code: settingsDiagnosticCode(error),
      });
      setInitialLoadPhase(null);
    };
    if (!hasSnapshot.current) {
      return observeLlmWorkbenchInitialLoad({
        load: () => runtime.snapshot(),
        phase: setInitialLoadPhase,
        ready: (next) => { receive(next); setLoading(false); },
        failed: (error) => { failed(error); setLoading(false); },
      });
    }
    void runtime.snapshot().then(receive, failed).finally(() => {
      if (active && epoch === loadEpoch.current) setLoading(false);
    });
    return () => { active = false; };
  }, [readRequest, runtime]);

  const options = snapshot?.model_options?.options ?? EMPTY_OPTIONS;
  const baseline = settingsBaseline.current.draft;
  const sectionDirty = (section: EditableSettingsSection) => draft !== null && baseline !== null &&
    isLlmWorkbenchSectionDirty(draft, baseline, section);
  const dirty = EDITABLE_SECTIONS.some(sectionDirty);
  settingsDirty.current = dirty;

  function pluginSettingsBusy() {
    const changed = ':is([data-settings-pending="true"],[data-settings-dirty="true"])';
    return Boolean(pane.current?.querySelector(`:is(.interactive-plugins--settings,[data-project-plugin-limit])${changed}, .interactive-plugins--settings ${changed}`));
  }

  function selectPage(next: SettingsPage) {
    if (next === page || savingRef.current || sequencePending) return;
    if (page === "plugins" && pluginSettingsBusy()) return;
    if (page === "permissions" && pane.current?.querySelector('.llm-permission-settings[data-settings-pending="true"]')) return;
    if (isToolPage(next)) setToolPage(next);
    setVisited((previous) => previous.has(next) ? previous : new Set([...previous, next]));
    setPage(next);
  }

  function refreshPage() {
    if (savingRef.current || sequencePending) return;
    if (page === "plugins" && pluginSettingsBusy()) return;
    if (page === "permissions" && pane.current?.querySelector('.llm-permission-settings:is([data-settings-pending="true"],[data-settings-dirty="true"])')) return;
    if (page === "execution" && pane.current?.querySelector('[data-workbench-compaction-preference][data-settings-pending="true"]')) return;
    const scope = isToolPage(page) ? "tools" : page;
    setPageRefresh((previous) => ({ ...previous, [scope]: (previous[scope] ?? 0) + 1 }));
    if (page === "models") {
      setModelsReport(null);
      if (childNotes?.dirty) childNotes.reload();
      if (voiceRoles?.dirty) voiceRoles.reload();
      setReadRequest((old) => ({ attempt: old.attempt + 1, rebase: true }));
    } else refreshControl();
  }

  function updateDraft(patch: Partial<LlmWorkbenchSettingsDraft>) {
    if (savingRef.current) return;
    settingsDirty.current = true;
    setDraft((current) => current === null ? null : { ...current, ...patch });
    setNotice(null);
  }

  async function commitControl(section: EditableSettingsSection): Promise<boolean> {
    if (draft === null || baseline === null || !sectionDirty(section)) return false;
    const expectedRevision = settingsBaseline.current.revision;
    const patch = llmWorkbenchSectionPatch(draft, section, baseline);
    loadEpoch.current += 1;
    try {
      const result = await runtime.apply(expectedRevision, patch);
      if (result.disposition === "rejected") {
        if (section === "models" && result.error?.code.endsWith("settings_revision_conflict")) setModelsNeedRead(true);
        setNotice({
          kind: "error",
          text: llmWorkbenchErrorText(result.error?.code, "修改未保存，草稿已保留。"),
          code: result.error?.code ?? null,
        });
        return false;
      }
      if (result.schema_version !== "2.0" || result.operation !== "llm.control.apply.result" ||
          result.expected_settings_revision !== expectedRevision || result.previous_settings_revision !== expectedRevision ||
          result.error !== null || !["applied", "no-change", "replayed"].includes(result.disposition) ||
          result.receipt?.replayed !== (result.disposition === "replayed") ||
          result.settings_revision !== expectedRevision + (result.changes.length ? 1 : 0) ||
          result.changes.some(({ field_name }) => !Object.hasOwn(patch, field_name)) ||
          (result.disposition !== "replayed" && (result.disposition === "applied") !== (result.changes.length > 0))) {
        throw new Error("unconfirmed-workbench-settings");
      }
      const committed = mergeLlmWorkbenchSection(baseline, draft, section);
      settingsBaseline.current = { draft: committed, revision: result.settings_revision };
      settingsDirty.current = EDITABLE_SECTIONS.some((candidate) =>
        isLlmWorkbenchSectionDirty(draft, committed, candidate),
      );
      if (section !== "models") setNotice({ kind: "success", text: result.disposition === "no-change" ? "设置没有变化" : "设置已保存" });
      return true;
    } catch (error: unknown) {
      if (section === "models") setModelsNeedRead(true);
      setNotice({
        kind: "error",
        text: runtimeErrorText(error, "保存结果未确认，请核对当前设置。草稿已保留。"),
        code: settingsDiagnosticCode(error),
      });
      return false;
    }
  }

  async function save(section: "agents" | "execution") {
    if (savingRef.current || !sectionDirty(section) || draft === null || (section === "execution" && !validExecutionCapacity(draft))) return;
    savingRef.current = true;
    setSaving(true);
    setNotice(null);
    try {
      if (await commitControl(section)) refreshControl();
    } finally {
      savingRef.current = false;
      setSaving(false);
      setLoading(false);
    }
  }

  function discard(section: EditableSettingsSection) {
    if (draft === null || baseline === null || savingRef.current) return;
    const retained = mergeLlmWorkbenchSection(draft, baseline, section);
    settingsDirty.current = EDITABLE_SECTIONS.some((candidate) => isLlmWorkbenchSectionDirty(retained, baseline, candidate));
    if (!settingsDirty.current && snapshot !== null && snapshot.settings.settings_revision >= settingsBaseline.current.revision) {
      const next = llmWorkbenchDraft(snapshot);
      settingsBaseline.current = { draft: next, revision: snapshot.settings.settings_revision };
      setDraft(next);
    } else {
      setDraft(retained);
    }
    setNotice(null);
  }

  if (initialLoadPhase !== null && snapshot === null) {
    const busy = initialLoadPhase === "loading" || initialLoadPhase === "initializing";
    return (
      <div className="llm-settings__status" role="status" aria-live="polite">
        {busy ? <LoaderCircle size={20} className="spin" aria-hidden="true" /> : null}
        <span>{initialLoadPhase === "loading" ? "正在读取对话工作台设置"
          : initialLoadPhase === "initializing" ? "对话工作台正在初始化"
            : initialLoadPhase === "pending" ? "仍在等待工作台响应" : "工作台尚未就绪"}</span>
        {!busy ? <button type="button" aria-label="重试读取对话工作台设置" title="重试读取"
          disabled={initialLoadPhase === "pending"} onClick={refreshControl}>
          <RefreshCw size={17} aria-hidden="true" />
        </button> : null}
      </div>
    );
  }

  if (snapshot === null || draft === null) {
    return (
      <div className="llm-settings__status" role="alert">
        <span>{notice?.text ?? "当前身份无权读取模型设置"}</span>
        <button type="button" aria-label="重试读取对话工作台设置" title="重试读取" onClick={refreshControl}>
          <RefreshCw size={17} aria-hidden="true" />
        </button>
      </div>
    );
  }

  const saveSection = page === "execution" || page === "agents" ? page : null;
  const modelSteps: ModelSaveStep[] = [
    { name: "模型与许可", dirty: sectionDirty("models"), ready: !modelsNeedRead && !(readRequest.rebase && loading),
      save: () => commitControl("models") },
    { name: "子智能体开关与备注", dirty: childNotes?.dirty === true, ready: childNotes?.canSave === true, save: childNotes?.save,
      requires: childNotes?.enabling && baseline && !sameChildren(draft, baseline) ? "模型与许可" : undefined },
    { name: "语音设置", dirty: voiceRoles?.dirty === true, ready: voiceRoles?.canSave === true, save: voiceRoles?.save },
    { name: "OCR 模型", dirty: ocr.modelDirty, ready: ocr.canSaveModel, save: ocr.saveModel },
    { name: "OCR 开关", dirty: ocr.enabledDirty, ready: ocr.canSaveEnabled, save: ocr.saveEnabled, requires: "OCR 模型" },
    { name: "主搜索服务", dirty: search.dirty, ready: search.canSave && !refreshingChannels, save: search.save },
  ];
  const pendingSteps = modelSteps.filter((step) => step.dirty);
  const modelsCanSave = pendingSteps.some((step) => step.ready && !pendingSteps.some((other) => other.name === step.requires && !other.ready));

  async function saveModels() {
    if (savingRef.current || !modelsCanSave) return;
    savingRef.current = true;
    setSaving(true);
    setModelsReport(null);
    setNotice(null);
    const confirmed: string[] = [];
    const unresolved: string[] = [];
    try {
      for (const step of pendingSteps) {
        const allowed = step.ready && (step.requires === undefined || !unresolved.includes(step.requires));
        const ok = allowed && await step.save?.().catch(() => false);
        (ok ? confirmed : unresolved).push(step.name);
      }
      setModelsReport(unresolved.length === 0 ? { kind: "success", text: `已保存：${confirmed.join("、")}。` } : {
        kind: "error", text: `${confirmed.length ? `已保存：${confirmed.join("、")}。` : ""}未保存或未确认：${unresolved.join("、")}。草稿已保留，请核对后再保存。`,
      });
      if (confirmed.includes("模型与许可")) refreshControl();
    } finally {
      savingRef.current = false;
      setSaving(false);
      if (pendingSteps.some((step) => step.name === "模型与许可" && step.ready)) setLoading(false);
    }
  }

  function discardModels() {
    if (savingRef.current) return;
    discard("models");
    childNotes?.discard();
    voiceRoles?.reset();
    ocr.discard();
    search.discard();
    setModelsReport(null);
  }

  const modelsFooter = <SettingsSaveStatus
    message={saving && page === "models" ? "正在保存本页修改" : modelsReport?.text ??
      (pendingSteps.length === 0 ? "没有待保存的修改" : `尚未保存：${pendingSteps.map((step) => step.name).join("、")}`)}
    {...(modelsReport?.kind === "success" || modelsReport?.kind === "error" ? { tone: modelsReport.kind } : {})}>
    {pendingSteps.length === 0 ? null : <button type="button" className="settings-button" disabled={saving} onClick={discardModels}>放弃本页修改</button>}
    <button type="button" className="settings-button" disabled={saving || !modelsCanSave} aria-busy={saving && page === "models"}
      onClick={() => void saveModels()} {...effectAttributes("press_feedback")}>
      {saving && page === "models" ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <Save size={16} aria-hidden="true" />}
      保存本页设置
    </button>
  </SettingsSaveStatus>;
  return (
    <section className="llm-settings settings-layout" aria-label="对话工作台设置"
      data-settings-dirty={dirty || pendingSteps.length > 0 || search.locked}
      data-settings-pending={saving || sequencePending}>
      <SettingsNav groups={[{ label: "运行", items: SETTINGS_SECTIONS.slice(0, 4) }, { label: "能力", items: SETTINGS_SECTIONS.slice(4) }]}
        selected={activeSection} label="对话工作台设置页面" onSelect={(id) => selectPage(id === "tools" ? toolPage : id)} />
      <div className="settings-page llm-settings__pane" ref={pane}>
        <SettingsPageActions>
          <button type="button" className="settings-icon-button" aria-label="刷新对话工作台设置" title="刷新"
            disabled={saving || loading}
            aria-busy={loading} onClick={refreshPage} {...effectAttributes("press_feedback")}>
            {loading ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <RefreshCw size={16} aria-hidden="true" />}
          </button>
        </SettingsPageActions>
        {notice === null ? null : <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>{notice.text}</LlmSettingsNotice>}
        {activeSection === "tools" ? (
          <nav className="settings-subtabs" aria-label="工具与扩展分类">
            {TOOL_PAGES.map(({ id, label }) => (
              <button key={id} type="button" aria-current={id === page ? "page" : undefined} onClick={() => selectPage(id)}>{label}</button>
            ))}
          </nav>
        ) : null}
        <div className="llm-settings__body">
          {visited.has("models") ? <div hidden={page !== "models"} onChangeCapture={() => setModelsReport(null)}>
              <ModelsSection draft={draft} options={options} snapshot={snapshot} saving={saving}
                onUpdate={updateDraft} childNotes={childNotes} voiceRoles={voiceRoles} onOpenApprovalChannels={onOpenApprovalChannels}
                actions={modelsFooter} ocrSettings={<OcrSection editor={ocr} disabled={saving} />}
                searchSettings={<WorkbenchPrimarySearchChannelSettings editor={search} disabled={saving || refreshingChannels} />}
                channelStatus={<ChannelCacheSettings runtime={channelCache} readToken={(pageRefresh.models ?? 0) + channelReadToken}
                  disabled={saving || loading || search.saving || search.refreshing}
                  onRefreshState={setRefreshingChannels} onRefreshed={refreshControl} />} />
          </div> : null}
          {page === "execution" ? <ExecutionSection draft={draft} saving={saving} onUpdate={updateDraft} /> : null}
          {visited.has("execution") && compactionPreference !== undefined ? <div hidden={page !== "execution"}>
            <CompactionPreferenceSettings runtime={compactionPreference} refreshToken={pageRefresh.execution ?? 0} />
          </div> : null}
          {page === "agents" ? <AgentsSection draft={draft} saving={saving} onUpdate={updateDraft} /> : null}
          {[...visited].some(isToolPage) ? (
            <div hidden={!isToolPage(page)}>
              <ToolsSection runtime={runtime} refreshToken={pageRefresh.tools ?? 0} page={toolPage} visible={page === "tools"} commandStatus={commandStatus} />
              {toolPage === "tools" ? <SequencePreferenceSettings runtime={sequencePreference} onPending={setSequencePending} /> : null}
            </div>
          ) : null}
          {page === "diagnostics" ? <DiagnosticsSection snapshot={snapshot} /> : null}
          {visited.has("permissions") ? <div hidden={page !== "permissions"}>
            <PermissionSettings runtime={permissionRuntime} refreshToken={pageRefresh.permissions ?? 0} />
          </div> : null}
          {page === "plugins" ? <WorkbenchPluginSettings key={pageRefresh.plugins ?? 0} runtime={pluginRuntime} skillLimit={pluginSkillLimit}
            onOpenExternalCliSettings={onOpenExternalCliSettings} /> : null}
        </div>
        {saveSection === null ? null : (
          <SettingsSaveStatus message={sectionDirty(saveSection) ? "修改尚未保存" : "没有待保存的修改"}>
            {sectionDirty(saveSection) ? (
              <button type="button" className="settings-button" disabled={saving} onClick={() => discard(saveSection)}>放弃本页修改</button>
            ) : null}
            <button type="button" className="settings-button" aria-busy={saving}
              disabled={!sectionDirty(saveSection) || saving || (saveSection === "execution" && !validExecutionCapacity(draft))}
              onClick={() => void save(saveSection)} {...effectAttributes("press_feedback")}>
              {saving ? <LoaderCircle size={16} className="spin" aria-hidden="true" /> : <Save size={16} aria-hidden="true" />}
              {saving ? "正在保存" : "保存设置"}
            </button>
          </SettingsSaveStatus>
        )}
      </div>
    </section>
  );
}
