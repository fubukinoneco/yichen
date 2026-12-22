import { ArrowLeft, FileText, FolderOpen, PackageCheck, Plug, Plus, Puzzle, RefreshCw, Settings2, Shield, Trash2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import { importModDistribution } from "../../platform/mod-store-distribution.js";
import {
  INSPIRATION_PLUGIN_ID, INTERACTIVE_PLUGIN_SELECTION_LIMIT, isOfficialCliPlugin, type InteractivePlugin, type InteractivePluginCatalog, type InteractivePluginMutation,
  type InteractivePluginPageContribution, type InteractivePluginPreview, type InteractivePluginRuntime, type InteractivePluginSelection,
} from "../../platform/interactive-plugin-runtime.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode, interactiveMutationUnconfirmed } from "./interactive-session-state.js";
import { InteractivePluginMcpPanel } from "./interactive-plugin-mcp.js";
import { PluginEnvironmentPanel } from "./plugin-environment-panel.js";
import { InteractivePluginPage } from "./interactive-plugin-page.js";
import { PluginComponentSurface } from "./plugin-component-surface.js";

type View = { kind: "manage" } | { kind: "page"; pluginId: string; pageId?: string } | { kind: "mcp" | "environment"; pluginId: string };
const knownPluginErrors = new Set([
  "plugin_exists", "plugin_not_enabled", "plugin_cleanup_pending", "plugin_catalog_capacity",
  "plugin_catalog_unavailable", "plugin_object_unavailable", "plugin_owner_admission_required",
  "plugin_import_unavailable", "plugin_workspace_denied",
  "plugin_generic_name_invalid", "plugin_data_unavailable", "plugin_data_not_found",
  "plugin_dependency_not_enabled", "plugin_dependency_missing", "plugin_dependency_version_mismatch",
  "plugin_dependency_cycle", "plugin_dependency_check_limit", "plugin_dependency_unavailable",
  "plugin_dependency_component_owner_unavailable", "plugin_dependency_channel_owner_unavailable",
  "plugin_dependency_tool_group_owner_unavailable", "plugin_dependency_mcp_owner_unavailable", "plugin_dependency_skill_owner_unavailable",
  "plugin_component_adapter_unavailable", "plugin_compatibility_unverified", "plugin_data_schema_unsupported",
  "plugin_compatibility_incompatible", "plugin_upgrade_busy", "plugin_upgrade_cancelled",
  "plugin_upgrade_confirmation_failed", "plugin_upgrade_confirmation_too_large", "plugin_upgrade_data_conflict",
  "plugin_upgrade_data_incompatible", "plugin_upgrade_local_capture_required", "plugin_upgrade_mcp_admission_unavailable",
  "plugin_upgrade_not_committed", "plugin_upgrade_unavailable", "plugin_upgrade_unchanged",
  "plugin_interactive_data_unavailable", "plugin_interactive_data_capacity",
].map((code) => `conversation.framework.${code}`));
const available = (plugin: InteractivePlugin) => plugin.enabled && (plugin.effective_state === undefined || plugin.effective_state === "available");
const selectable = (plugin: InteractivePlugin) => !isOfficialCliPlugin(plugin) && available(plugin) && (
  (plugin.pages === undefined ? plugin.has_interactive_page : plugin.pages.some((page) =>
    page.slot === "workbench_plugin" && page.presentation_kind === "declarative" && page.effective_state === "available")) ||
  plugin.skill_count > 0 || plugin.conversation_contribution_count > 0 || plugin.mcp_state === "approved" ||
  (plugin.lifecycle?.length ?? 0) > 0
);
const canEnable = (plugin: InteractivePlugin) => plugin.extension_api_version === 1 || plugin.pages !== undefined ||
  plugin.has_page || plugin.skill_count > 0 || plugin.conversation_contribution_count > 0 || plugin.mcp_state === "approved";

function effectiveLabel(state: InteractivePlugin["effective_state"], reason: string | null | undefined) {
  const label = state === "available" ? "可用" : state === "disabled" ? "已停用" : state === "blocked" ? "已阻止" : state === "failed" ? "失败" : "状态未提供";
  if (reason === "plugin_dependency_mcp_owner_unavailable") return `${label}（工具与技能（序轨协议）所需的 MCP 服务不可用）`;
  if (reason === "plugin_compatibility_incompatible") return `${label}（与当前易辰版本不兼容）`;
  return reason ? `${label}（${reason}）` : label;
}

export function pageUnavailableReason(plugin: InteractivePlugin, page: InteractivePluginPageContribution, runtime?: InteractivePluginRuntime): string | null {
  if (!plugin.enabled || plugin.effective_state !== undefined && plugin.effective_state !== "available") {
    return plugin.effective_reason ?? (!plugin.enabled ? "插件期望停用" : effectiveLabel(plugin.effective_state, null));
  }
  if (page.effective_state !== "available") return effectiveLabel(page.effective_state, page.effective_reason);
  if (page.presentation_kind === "component") return runtime?.component ? null : "组件页面宿主不可用";
  if (page.presentation_kind === "declarative") return runtime?.interactive ? null : "交互页面宿主不可用";
  // The existing HTML API addresses only the legacy package page, not arbitrary page IDs.
  return page.page_id === "legacy" && plugin.has_page ? null : "此静态声明页面尚无按页面读取接口";
}

function PluginDeclaredPages({ plugin, runtime, onOpen, openSlot = "workbench_plugin" }: Readonly<{
  plugin: InteractivePlugin; runtime?: InteractivePluginRuntime | undefined; onOpen?: (pageId: string) => void;
  openSlot?: "workbench_plugin" | "plugin_settings";
}>) {
  if (plugin.pages === undefined) return null;
  if (plugin.pages.length === 0) return <p>无声明页面 · 无界面插件</p>;
  return <ul className="interactive-plugins__metadata" aria-label={`${plugin.display_name} 的声明页面`}>
    {plugin.pages.map((page) => {
      const reason = pageUnavailableReason(plugin, page, runtime);
      return <li key={page.page_id}>
        <strong>{page.name}</strong>{" · "}
        {page.slot === "workbench_plugin" ? "工作台页面" : page.slot === "plugin_settings"
          ? "插件设置" : "外部渠道控制"}
        {" · "}{effectiveLabel(page.effective_state, page.effective_reason)}
        {page.presentation_kind === "component" && page.effective_reason === "plugin_component_adapter_unavailable"
          ? <span> · 组件界面尚未接入当前工作台</span> : null}
        {page.required_features.length > 0 ? <p>所需功能：{page.required_features.join("、")}（声明，不代表授权）</p> : null}
        {page.dependency_ids.length > 0 ? <p>页面依赖：{page.dependency_ids.join("、")}</p> : null}
        {page.slot === openSlot && onOpen !== undefined ? <button type="button" className={openSlot === "plugin_settings" ? "settings-button" : "interactive-session__control"}
          aria-label={`打开 ${plugin.display_name} · ${page.name} 页面`} title={reason ?? `打开 ${page.name}`}
          disabled={reason !== null} onClick={() => onOpen(page.page_id)}><FileText size={16} aria-hidden="true" />{page.name}</button> : null}
      </li>;
    })}
  </ul>;
}

export function useInteractivePlugins(runtime: InteractivePluginRuntime | undefined, active: boolean, workspaceId: string | null) {
  const [catalog, setCatalog] = useState<InteractivePluginCatalog | null>(null);
  const [route, setRoute] = useState<Readonly<{ view: View; workspaceId: string | null; runtime: InteractivePluginRuntime }> | null>(null);
  const view = active && route !== null && route.runtime === runtime && route.workspaceId === workspaceId ? route.view : null;
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [unknown, setUnknown] = useState<InteractivePluginMutation | null>(null);
  const [servicePending, setServicePending] = useState(false);
  const [version, setVersion] = useState(0);
  const writeActive = useRef(false);
  const readGeneration = useRef(0);
  const epoch = useRef(0);
  const live = useRef(active);
  live.current = active;
  useEffect(() => {
    epoch.current += 1;
    writeActive.current = false;
    setError(null);
    setNotice(null);
    setUnknown(null);
    setBusy(false);
    setServicePending(false);
    return () => { epoch.current += 1; };
  }, [runtime, workspaceId]);
  useEffect(() => {
    readGeneration.current += 1;
    setCatalog(null);
    setRoute(null);
    setLoading(false);
    setServicePending(false);
    return () => { readGeneration.current += 1; };
  }, [active, runtime, workspaceId]);

  const refresh = useCallback(async () => {
    if (!live.current || runtime === undefined) return;
    const read = ++readGeneration.current;
    setLoading(true);
    try {
      const result = await runtime.catalog();
      if (live.current && readGeneration.current === read) setCatalog(result);
    } catch (cause) {
      if (live.current && readGeneration.current === read) {
        setCatalog(null);
        setError(`无法读取插件目录（${interactiveErrorCode(cause)}）。`);
      }
    } finally {
      if (live.current && readGeneration.current === read) setLoading(false);
    }
  }, [runtime]);
  const loaded = useRef(false);
  loaded.current = catalog !== null || view !== null;
  useEffect(() => {
    if (!active) return;
    const update = () => { if (loaded.current && !writeActive.current) void refresh(); };
    const unsubscribe = runtime?.subscribeCatalog?.(update);
    window.addEventListener("focus", update);
    return () => { window.removeEventListener("focus", update); unsubscribe?.(); };
  }, [active, runtime, refresh]);

  function open(next: View) {
    if (!active || runtime === undefined) return;
    setRoute({ view: unknown === null ? next : { kind: "manage" }, workspaceId, runtime });
    if (!loading && (catalog === null || next.kind === "page")) void refresh();
  }

  function clearFeedback() {
    setError(null);
    setNotice(null);
  }

  async function preview(builtin = false) {
    if (!active || runtime === undefined || writeActive.current || unknown !== null || !catalog?.can_manage) return null;
    const read = builtin ? runtime.previewBuiltinInspiration : runtime.preview;
    if (!read) return null;
    const requestEpoch = epoch.current;
    writeActive.current = true;
    setBusy(true);
    clearFeedback();
    try {
      const result = await read(conversationSessionMutationId());
      return live.current && epoch.current === requestEpoch && result.status === "selected" ? result : null;
    } catch (cause) {
      if (live.current && epoch.current === requestEpoch) setError(`无法读取所选插件（${interactiveErrorCode(cause)}）。`);
      return null;
    } finally {
      if (epoch.current === requestEpoch) { writeActive.current = false; setBusy(false); }
    }
  }

  async function mutate(operation: InteractivePluginMutation) {
    if (!active || runtime === undefined || writeActive.current || unknown !== null) return false;
    const requestEpoch = epoch.current;
    writeActive.current = true;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await runtime.mutate(operation);
      if (epoch.current !== requestEpoch) return false;
      setUnknown(null);
      if (operation.action === "create.generic") setNotice("已创建通用插件。");
      if (operation.action === "upgrade.commit") setNotice("插件已升级，原有业务资料已保留。");
      if (operation.action === "remove") setNotice("插件已卸载，业务资料未删除。");
      setVersion((current) => current + 1);
      await refresh();
      return true;
    } catch (cause) {
      if (epoch.current === requestEpoch) {
        const code = interactiveErrorCode(cause);
        const uncertain = !knownPluginErrors.has(code) && interactiveMutationUnconfirmed(cause);
        setUnknown(uncertain ? operation : null);
        if (code.endsWith(".plugin_upgrade_cancelled")) setNotice("已取消升级。");
        else setError(uncertain ? "插件操作结果未确认。请核对原操作，不要重复提交。" : `插件操作未接纳（${code}）。`);
        if (!uncertain) { setVersion((current) => current + 1); await refresh(); }
      }
      return false;
    } finally {
      if (epoch.current === requestEpoch) { writeActive.current = false; setBusy(false); }
    }
  }
  async function reconcile() {
    if (!active || unknown === null || writeActive.current) return;
    if (runtime?.readMutationReceipt === undefined) { setError("原操作回执不可读取，结果仍未确认。"); return; }
    const requestEpoch = epoch.current;
    writeActive.current = true;
    setBusy(true);
    setError(null);
    try {
      const status = await runtime.readMutationReceipt(unknown);
      if (!live.current || epoch.current !== requestEpoch) return;
      if (status === "unknown") { setError("未找到已确认回执，不能判断操作是否生效。"); return; }
      setUnknown(null);
      setNotice("原操作已确认。");
      setVersion((current) => current + 1);
      await refresh();
    } catch {
      if (live.current && epoch.current === requestEpoch) setError("原操作回执暂未确认。");
    } finally {
      if (epoch.current === requestEpoch) { writeActive.current = false; setBusy(false); }
    }
  }
  return {
    runtime, catalog, view, loading, busy, error, notice, unknown: unknown !== null, version, open, servicePending, setServicePending,
    close: () => { if (!busy && unknown === null && !servicePending) setRoute(null); }, refresh,
    preview, mutate, clearFeedback,
    reconcile: () => void reconcile(),
  };
}

export type InteractivePluginController = ReturnType<typeof useInteractivePlugins>;

function PluginPackageDetails({ plugin, openPage, runtime, openSlot = "workbench_plugin" }: Readonly<{
  plugin: InteractivePlugin; openPage?: (pageId: string) => void; runtime?: InteractivePluginRuntime;
  openSlot?: "workbench_plugin" | "plugin_settings";
}>) {
  return <>
    {plugin.description ? <p>{plugin.description}</p> : null}
    <ul className="interactive-plugins__metadata">
      {plugin.pages === undefined ? plugin.has_interactive_page ? <li>交互页面</li> : plugin.has_page ? <li>静态页面</li> : null : null}
      {plugin.pages === undefined && !plugin.has_page ? <li>无页面</li> : null}
      <li>安装来源：{plugin.install_source === "local_directory" ? "本机目录" :
        plugin.install_source === "reviewed_archive" ? "已审查的仓库工件" : plugin.install_source === "built_in" ? "内置" : "未记录"}</li>
      {plugin.extension_api_version === 1 || plugin.pages !== undefined ? <>
        <li>期望状态：{plugin.enabled ? "启用" : "停用"} · 实际状态：{effectiveLabel(plugin.effective_state, plugin.effective_reason)}</li>
        <li>扩展 API：{plugin.extension_api_version ?? "未提供"} · 数据版本：{plugin.data_schema_version ?? "未提供"}</li>
        <li>兼容宿主：{plugin.compatible_host_versions?.join("、") || "未声明"}</li>
        <li>请求功能：{plugin.requested_features?.join("、") || "无"}（声明，不代表授权）</li>
        <li>依赖：{plugin.dependencies?.length ? <ul>{plugin.dependencies.map((dependency) =>
          <li key={dependency.dependency_id}>{({ plugin: "插件", component: "组件", tool_group: "工具组", mcp: "MCP", skill: "Skill", channel: "渠道" })[dependency.kind]} · {dependency.ref_id}{dependency.version === null ? "" : ` · ${dependency.version}`}</li>)}</ul> : "无"}</li>
      </> : null}
      {plugin.conversation_contribution_count > 0 ? <li>提示资料 {plugin.conversation_contribution_count}</li> : null}
      {plugin.skill_count > 0 ? <li>Skill 说明 {plugin.skill_count}</li> : null}
      {plugin.lifecycle?.length ? <li>生命周期贡献<ul>{plugin.lifecycle.map((hook) => <li key={hook.hook_id}>
        {hook.phase === "before_tool" ? `拒绝工具：${hook.descriptor_ref}` :
          `${hook.phase === "after_tool" ? "工具结算通知" : "回合结束通知"}：${hook.label}`}
      </li>)}</ul></li> : null}
      {plugin.tool_packages_state === "owner_required" ? <li title="当前工作台没有执行此类插件工具包的宿主。">
        工具包 {plugin.tool_package_count} · 不可执行
        <span className="visually-hidden">：当前工作台没有执行此类插件工具包的宿主。</span>
      </li> : null}
      {plugin.mcp_state === "owner_required" ? <li>MCP {plugin.mcp_count} · 待宿主接纳</li> : null}
      {plugin.mcp_state === "approved" ? <li>MCP · 已登记</li> : null}
      {plugin.mcp_state === "unavailable" ? <li>MCP · 旧登记只读</li> : null}
    </ul>
    <PluginDeclaredPages plugin={plugin} runtime={runtime} openSlot={openSlot}
      {...(openPage === undefined ? {} : { onOpen: openPage })} />
  </>;
}

function PluginPage({ plugin, runtime }: Readonly<{ plugin: InteractivePlugin; runtime: InteractivePluginRuntime }>) {
  const [content, setContent] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    void runtime.page(plugin).then((data) => { if (live) setContent(data); }, (cause: unknown) => {
      if (live) setError(interactiveErrorCode(cause));
    });
    return () => { live = false; };
  }, [plugin.plugin_id, plugin.package_digest, runtime]);
  if (error !== null) return <p role="alert">无法打开插件页面（{error}）。</p>;
  return content === null ? <p role="status">正在读取插件页面</p>
    : <iframe className="interactive-plugins__frame" title={plugin.display_name} sandbox="" referrerPolicy="no-referrer" srcDoc={content} />;
}

function WorkbenchPluginPageView({ plugin, runtime, pageId, scope, scopeIdentity, embedded, loading, onOpen }: Readonly<{
  plugin: InteractivePlugin | undefined; runtime: InteractivePluginRuntime; pageId?: string;
  scope: InteractiveConversationRef | null; scopeIdentity: string; embedded: boolean; loading: boolean;
  onOpen: (pageId: string) => void;
}>) {
  if (plugin === undefined) return <p role="status">{loading ? "正在读取插件目录" : "此插件没有可用页面"}</p>;
  if (plugin.pages !== undefined) {
    const slot = embedded ? "plugin_settings" : "workbench_plugin";
    const page = plugin.pages.find((item) => item.page_id === pageId && item.slot === slot);
    const reason = page === undefined ? "此页面不属于当前入口或已移除" : pageUnavailableReason(plugin, page, runtime);
    const key = JSON.stringify([plugin.plugin_id, plugin.package_digest, pageId ?? null, scopeIdentity]);
    return <>
      <PluginDeclaredPages plugin={plugin} runtime={runtime} {...(embedded ? {} : { onOpen })} />
      {pageId === undefined ? <p role="status">请选择当前入口的页面。</p>
        : reason !== null ? <p role="status">页面不可用：{reason}</p>
        : page?.presentation_kind === "declarative" && runtime.interactive !== undefined
          ? <InteractivePluginPage key={key} plugin={plugin} pageId={page.page_id} runtime={runtime.interactive}
            readSelection={runtime.selection} scope={scope} scopeIdentity={scopeIdentity} {...(embedded ? { slot } : {})} />
          : page?.presentation_kind === "component" && runtime.component !== undefined && !embedded
            ? <PluginComponentSurface key={key} plugin={plugin} pageId={page.page_id} runtime={runtime.component} workspaceId={null} />
          : page?.presentation_kind === "legacy_html"
            ? <PluginPage key={key} plugin={plugin} runtime={runtime} />
            : <p role="status">此页面尚无可用宿主。</p>}
    </>;
  }
  if (pageId !== undefined) return <p role="status">此插件没有声明该页面。</p>;
  if (plugin.has_interactive_page) return !embedded && available(plugin) && runtime.interactive !== undefined
    ? <InteractivePluginPage key={`${plugin.plugin_id}/${plugin.package_digest}`} plugin={plugin} runtime={runtime.interactive}
      readSelection={runtime.selection} scope={scope} scopeIdentity={scopeIdentity} />
    : <p role="status">交互页面不可用</p>;
  return !embedded && plugin.has_page && available(plugin) ? <PluginPage key={`${plugin.plugin_id}/${plugin.package_digest}`} plugin={plugin} runtime={runtime} />
    : <p role="status">此插件没有可用页面</p>;
}

export type LocalProjectPluginManagement = Readonly<{
  create?: () => void;
  importArchive?: () => void;
  busy: boolean;
  entries: readonly Readonly<{ id: string; title: string; open: () => void }>[];
}>;

type PluginTypePrompt =
  | { kind: "create"; choice: "generic" | "project" }
  | { kind: "import"; choice: "directory" | "project" | "distribution" | "builtin" };

export function InteractivePluginPanel({ controller, scope, scopeIdentity, conversationTitle, projectManagement, onOpenExternalCliSettings, embedded = false }: Readonly<{
  controller: InteractivePluginController;
  scope: InteractiveConversationRef | null;
  scopeIdentity?: string;
  conversationTitle: string | null;
  projectManagement?: LocalProjectPluginManagement;
  onOpenExternalCliSettings?: (() => void) | undefined;
  embedded?: boolean;
}>) {
  const { view, runtime, catalog } = controller;
  const [preview, setPreview] = useState<Extract<InteractivePluginPreview, { status: "selected" }> | null>(null);
  const [remove, setRemove] = useState<InteractivePlugin | null>(null);
  const [createName, setCreateName] = useState<string | null>(null);
  const [typePrompt, setTypePrompt] = useState<PluginTypePrompt | null>(null);
  const [distributionResult, setDistributionResult] = useState<"candidate" | "invalid" | "unknown" | null>(null);
  const [selection, setSelection] = useState<Readonly<{ key: string; value: InteractivePluginSelection }> | null>(null);
  const [selectionError, setSelectionError] = useState<string | null>(null);
  const scopeKey = scope === null ? "" : `${scope.project_id}/${scope.conversation_id}`;
  const current = selection?.key === scopeKey ? selection.value : null;
  useEffect(() => {
    if (view?.kind !== "manage" || runtime === undefined || scope === null || catalog === null) return;
    let live = true;
    setSelection(null);
    setSelectionError(null);
    void runtime.selection(scope).then((value) => { if (live) setSelection({ key: scopeKey, value }); }, (cause: unknown) => {
      if (live) setSelectionError(interactiveErrorCode(cause));
    });
    return () => { live = false; };
  }, [view?.kind, runtime, scopeKey, catalog]);
  if (view === null || runtime === undefined) return null;
  const pending = controller.busy || controller.unknown || controller.servicePending;
  const locked = pending || controller.loading || projectManagement?.busy === true;
  const viewing = view.kind !== "manage" ? catalog?.plugins.find((plugin) => plugin.plugin_id === view.pluginId) : undefined;
  const revision = catalog?.revision;
  const installed = preview === null || runtime.canUpgrade !== true ? undefined
    : catalog?.plugins.find((row) => row.plugin_id === preview.plugin.plugin_id);
  const mutation = () => ({ mutation_id: conversationSessionMutationId() });
  const canCreateGeneric = catalog?.can_manage === true && catalog.can_create_generic;
  const canImportBuiltin = catalog?.can_manage === true && runtime.previewBuiltinInspiration !== undefined &&
    !catalog.plugins.some((plugin) => plugin.plugin_id === INSPIRATION_PLUGIN_ID);
  const createProject = projectManagement?.create;
  const importProject = catalog?.can_manage ? projectManagement?.importArchive : undefined;

  function startImport() {
    setDistributionResult(null);
    if (importProject === undefined && !canImportBuiltin) void controller.preview().then(setPreview);
    else {
      controller.clearFeedback();
      setTypePrompt({ kind: "import", choice: "directory" });
    }
  }

  function dismissImport() {
    setTypePrompt(null);
    setDistributionResult(null);
  }

  function openProjectArchive() {
    if (locked || importProject === undefined) return;
    dismissImport();
    importProject();
  }

  async function importDistribution() {
    controller.setServicePending(true);
    setDistributionResult(null);
    try {
      const result = await importModDistribution();
      setTypePrompt(null);
      if (result.status === "candidate") setDistributionResult("candidate");
    } catch (cause) {
      if (interactiveErrorCode(cause) === "mod_store.distribution_invalid") setDistributionResult("invalid");
      else {
        setTypePrompt(null);
        setDistributionResult("unknown");
      }
    } finally {
      controller.setServicePending(false);
    }
  }

  return <section className={embedded ? "interactive-plugins interactive-plugins--settings" : "interactive-plugins"} aria-label="工作台插件"
    data-settings-pending={embedded ? pending : undefined}>
    {(!embedded || view.kind !== "manage") ? <div className={embedded ? "interactive-plugins__toolbar" : "next-page-header"}>
      {!embedded ? <button type="button" className="interactive-session__control" title="返回对话" aria-label="返回对话" disabled={pending} onClick={controller.close}>
        <ArrowLeft size={17} aria-hidden="true" />
      </button> : null}
      <strong>{view.kind === "manage" ? "插件管理" : viewing?.display_name ?? "插件页面"}</strong>
      {view.kind !== "manage" ? <button type="button" className={embedded ? "settings-button" : undefined} disabled={pending}
        onClick={(event) => {
          if (event.currentTarget.closest(".interactive-plugins")?.querySelector('[data-settings-pending="true"],[data-settings-dirty="true"]')) return;
          controller.open({ kind: "manage" }); void controller.refresh();
        }}>插件管理</button> : null}
    </div> : null}
    {controller.error !== null ? <p role="alert">{controller.error}</p> : null}
    {controller.notice !== null ? <p role="status">{controller.notice}</p> : null}
    {distributionResult === "candidate" ? <p role="status">已加入模组仓库待审，未安装或启用。</p> : null}
    {distributionResult === "unknown" ? <p role="alert">未确认导入结果，请核对模组仓库。</p> : null}
    {controller.unknown ? <button type="button" disabled={controller.busy} onClick={controller.reconcile}>核对原操作</button> : null}
    {view.kind === "environment" ? viewing && runtime.environment && catalog?.can_manage ?
      <PluginEnvironmentPanel key={`${viewing.plugin_id}/${viewing.package_digest}`} plugin={viewing} runtime={runtime.environment}
        onPending={controller.setServicePending} /> : <p role="status">运行环境设置不可用</p>
      : view.kind === "mcp" ? viewing !== undefined && runtime.mcp !== undefined
      ? <InteractivePluginMcpPanel key={`${viewing.plugin_id}/${viewing.package_digest}`} plugin={viewing} runtime={runtime.mcp}
        onPending={controller.setServicePending} embedded={embedded} />
      : <p role="status">MCP 管理不可用</p>
      : view.kind === "page" ? <WorkbenchPluginPageView plugin={viewing} runtime={runtime}
        {...(view.pageId === undefined ? {} : { pageId: view.pageId })} scope={scope} scopeIdentity={scopeIdentity ?? scopeKey}
        embedded={embedded} loading={controller.loading}
        onOpen={(pageId) => controller.open({ kind: "page", pluginId: view.pluginId, pageId })} />
      : <div className="interactive-plugins__body">
        <header className="interactive-plugins__toolbar">
          <h2>本机插件</h2>
          <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"} title="刷新插件目录" aria-label="刷新插件目录"
            disabled={controller.loading || controller.busy} onClick={() => void controller.refresh()}><RefreshCw size={16} aria-hidden="true" /></button>
          {canCreateGeneric || createProject !== undefined ? <button type="button" className={embedded ? "settings-button" : undefined}
            disabled={locked} onClick={() => createProject === undefined ? setCreateName("")
              : setTypePrompt({ kind: "create", choice: canCreateGeneric ? "generic" : "project" })}>
            <Plus size={16} aria-hidden="true" />{createProject === undefined ? "创建通用插件" : "创建插件"}</button> : null}
          {catalog?.can_manage ? <button type="button" className={embedded ? "settings-button" : undefined} disabled={locked}
            onClick={startImport}><FolderOpen size={16} aria-hidden="true" />导入插件</button> : null}
        </header>
        {controller.loading && catalog === null ? <p role="status">正在读取插件目录</p> : null}
        {catalog?.cleanup_pending ? <p role="status">有已卸载副本待清理。</p> : null}
        {catalog?.plugins.length === 0 ? <p>暂无已安装的通用插件</p> : null}
        <ul className="interactive-plugins__list">
          {catalog?.plugins.map((plugin) => isOfficialCliPlugin(plugin) ? <li key={plugin.plugin_id}>
            <div><strong>{plugin.display_name}</strong> <small>官方内置</small><p>{plugin.description}</p></div>
            <div className="interactive-plugins__actions">
              <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"}
                title="模型设置（星核熔炉）：接入命令行助手（CLI）" aria-label="打开模型设置（星核熔炉）中的命令行助手（CLI）设置"
                disabled={locked || onOpenExternalCliSettings === undefined} onClick={onOpenExternalCliSettings}>
                <Settings2 size={16} aria-hidden="true" />
              </button>
            </div>
          </li> : <li key={plugin.plugin_id}>
            <div>
              <strong>{plugin.display_name}</strong> <small>{plugin.version}</small>
              <PluginPackageDetails plugin={plugin} runtime={runtime}
                openSlot={embedded ? "plugin_settings" : "workbench_plugin"}
                openPage={(pageId) => controller.open({ kind: "page", pluginId: plugin.plugin_id, pageId })} />
            </div>
            <div className="interactive-plugins__actions">
              {!embedded && plugin.pages === undefined && plugin.has_page ? <button type="button" className="interactive-session__control" title="打开页面" aria-label={`打开 ${plugin.display_name} 页面`}
                disabled={!available(plugin) || (plugin.has_interactive_page && runtime.interactive === undefined)}
                onClick={() => controller.open({ kind: "page", pluginId: plugin.plugin_id })}><FileText size={16} aria-hidden="true" /></button> : null}
              {catalog.can_manage ? <>
                {plugin.plugin_id === INSPIRATION_PLUGIN_ID && plugin.install_source === "built_in" &&
                  runtime.canUpgrade && runtime.previewBuiltinInspiration ? (
                  <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"}
                    title="检查内置版本" aria-label={`检查 ${plugin.display_name} 的内置版本`} disabled={locked}
                    onClick={() => void controller.preview(true).then(setPreview)}>
                    <PackageCheck size={16} aria-hidden="true" />
                  </button>
                ) : null}
                {runtime.environment ? <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"}
                  title="运行环境" aria-label={`管理 ${plugin.display_name} 的运行环境`} disabled={locked}
                  onClick={() => controller.open({ kind: "environment", pluginId: plugin.plugin_id })}><Shield size={16} aria-hidden="true" /></button> : null}
                {plugin.mcp_count > 0 && runtime.mcp !== undefined ? <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"}
                  title="管理 MCP 服务" aria-label={`管理 ${plugin.display_name} 的 MCP 服务`}
                  disabled={locked} onClick={() => controller.open({ kind: "mcp", pluginId: plugin.plugin_id })}><Plug size={16} aria-hidden="true" /></button> : null}
                <label><input type="checkbox" checked={plugin.enabled} disabled={locked || !plugin.enabled && !canEnable(plugin)}
                  aria-label={`启用 ${plugin.display_name}`} onChange={(event) => {
                    if (revision !== undefined) void controller.mutate({ action: "enable", request: {
                      ...mutation(), expected_revision: revision, plugin_id: plugin.plugin_id, enabled: event.target.checked,
                    } });
                  }} />{plugin.extension_api_version === 1 || plugin.pages !== undefined ? "期望启用" : "启用"}</label>
                <button type="button" className={embedded ? "settings-icon-button" : "interactive-session__control"} title="卸载插件" aria-label={`卸载 ${plugin.display_name}`}
                  disabled={locked} onClick={() => setRemove(plugin)}><Trash2 size={16} aria-hidden="true" /></button>
              </> : <span>{plugin.enabled ? "已启用" : "已停用"}</span>}
            </div>
          </li>)}
        </ul>
        {projectManagement?.entries.length ? <section className="interactive-plugins__selection" aria-label="易辰项目插件">
          <h2>易辰项目插件</h2>
          <ul className="interactive-plugins__list">
            {projectManagement.entries.map((entry) => <li key={entry.id}>
              <button type="button" disabled={locked} onClick={entry.open}><Puzzle size={15} aria-hidden="true" />{entry.title}</button>
            </li>)}
          </ul>
        </section> : null}
        {!embedded ? <div className="interactive-plugins__selection">
          <h2>当前对话使用</h2>
          {scope === null ? <p>未选择对话</p> : <strong>{conversationTitle}</strong>}
          {selectionError === null ? null : <p role="alert">无法读取对话插件（{selectionError}）。</p>}
          {scope !== null && current !== null ? (catalog?.plugins.filter((plugin) => selectable(plugin) || current.plugin_ids.includes(plugin.plugin_id)).length ?
            <ul>{catalog.plugins.filter((plugin) => selectable(plugin) || current.plugin_ids.includes(plugin.plugin_id)).map((plugin) => {
              const checked = current.plugin_ids.includes(plugin.plugin_id);
              return <li key={plugin.plugin_id}><label><input type="checkbox" checked={checked}
                disabled={locked || !checked && (!selectable(plugin) || current.plugin_ids.length >= INTERACTIVE_PLUGIN_SELECTION_LIMIT)}
                onChange={(event) => {
                  const ids = event.target.checked ? [...current.plugin_ids, plugin.plugin_id] : current.plugin_ids.filter((key) => key !== plugin.plugin_id);
                  void controller.mutate({ action: "selection.update", request: { ...scope, ...mutation(), expected_revision: current.revision, plugin_ids: ids } });
                }} />{plugin.display_name}{!selectable(plugin) ? ` · ${effectiveLabel(plugin.effective_state, plugin.effective_reason)}（可取消选用）` : ""}</label></li>;
            })}</ul> : <p>没有可用于当前对话的已启用插件</p>) : null}
        </div> : null}
      </div>}
    {typePrompt?.kind === "create" && createProject !== undefined ? <LocalConfirmationForm title="创建插件" icon={Plus}
      confirmLabel="继续" busy={locked} disabled={typePrompt.choice === "generic" && !canCreateGeneric} error={null} onCancel={() => setTypePrompt(null)}
      onConfirm={() => {
        setTypePrompt(null);
        if (typePrompt.choice === "project") createProject();
        else setCreateName("");
      }}>
      <label className="interactive-dialog-field">插件类型<select value={typePrompt.choice} disabled={locked} onChange={(event) => {
        const choice = event.currentTarget.value;
        if (choice === "generic" || choice === "project") setTypePrompt({ kind: "create", choice });
      }}>
        {canCreateGeneric ? <option value="generic">通用插件</option> : null}
        <option value="project">易辰项目插件</option>
      </select></label>
    </LocalConfirmationForm> : null}
    {typePrompt?.kind === "import" && catalog?.can_manage === true ? <LocalConfirmationForm title="导入插件" icon={FolderOpen}
      confirmLabel="继续" busy={locked} disabled={typePrompt.choice === "builtin" ? !canImportBuiltin
        : typePrompt.choice !== "directory" && importProject === undefined} error={null} onCancel={dismissImport}
      onConfirm={() => {
        if (typePrompt.choice === "project") openProjectArchive();
        else if (typePrompt.choice === "distribution") void importDistribution();
        else {
          dismissImport();
          void controller.preview(typePrompt.choice === "builtin").then(setPreview);
        }
      }}>
      <label className="interactive-dialog-field">导入来源<select value={typePrompt.choice} disabled={locked} onChange={(event) => {
        const choice = event.currentTarget.value;
        if (choice === "directory" || choice === "project" || choice === "distribution" || choice === "builtin") {
          setTypePrompt({ kind: "import", choice });
          setDistributionResult(null);
        }
      }}>
        <option value="directory">通用插件安装目录</option>
        {importProject !== undefined ? <>
          <option value="project">项目插件 ZIP</option>
          <option value="distribution">通用分发 ZIP（模组仓库）</option>
        </> : null}
        {canImportBuiltin ? <option value="builtin">内置 · 灵感组件页</option> : null}
      </select></label>
      {distributionResult === "invalid" ? <>
        <p className="confirmation-error" role="alert">所选文件未通过通用分发 ZIP 校验，未加入模组仓库。若来自工作台「打包插件」，请改选项目插件 ZIP。</p>
        {importProject === undefined ? null : <button type="button" className="interactive-session__control" disabled={locked} onClick={openProjectArchive}>
          <FolderOpen size={16} aria-hidden="true" />改选项目插件 ZIP
        </button>}
      </> : null}
    </LocalConfirmationForm> : null}
    {createName !== null ? <LocalConfirmationForm title="创建通用插件" icon={Plus} busy={controller.busy}
      confirmLabel="创建" disabled={locked || !createName.trim() || revision === undefined} error={controller.error}
      onCancel={() => setCreateName(null)} onConfirm={() => {
        if (revision === undefined || !createName.trim()) return;
        void controller.mutate({ action: "create.generic", request: { ...mutation(), expected_revision: revision,
          display_name: createName.trim() } }).then(() => setCreateName(null));
      }}>
      <label className="interactive-dialog-field">插件名称<input autoFocus maxLength={80} value={createName}
        onChange={(event) => setCreateName(event.target.value)} /></label>
    </LocalConfirmationForm> : null}
    {preview !== null ? <LocalConfirmationForm title={installed === undefined ? "确认安装插件" : "升级插件"} icon={Puzzle} busy={controller.busy}
      disabled={locked || installed?.package_digest === preview.plugin.package_digest} error={controller.error} onCancel={() => setPreview(null)} onConfirm={() => {
        const request = { ...mutation(), expected_revision: preview.revision, preview_id: preview.preview_id };
        void controller.mutate(installed === undefined ? { action: "import.commit", packageDigest: preview.plugin.package_digest,
          pluginId: preview.plugin.plugin_id, request }
          : { action: "upgrade.commit", packageDigest: preview.plugin.package_digest, pluginId: preview.plugin.plugin_id,
            request: { ...request, expected_digest: installed.package_digest } }).then(() => setPreview(null));
      }}>
      <strong>{preview.plugin.display_name} · {preview.plugin.version}</strong>
      <p title={preview.plugin.package_digest}>快照 {preview.plugin.package_digest.slice(0, 12)}</p>
      <PluginPackageDetails plugin={preview.plugin} />
      {installed === undefined ? <p>只安装本机副本，默认停用。</p>
        : installed.package_digest === preview.plugin.package_digest ? <p>这个包已安装。</p>
          : <p>替换本机已安装的 {installed.version} 版并保留业务资料。需在本机确认新版来源和权限差异。</p>}
    </LocalConfirmationForm> : null}
    {remove !== null ? <LocalConfirmationForm title="卸载插件" icon={Trash2} busy={controller.busy}
      disabled={locked || revision === undefined} error={controller.error} onCancel={() => setRemove(null)} onConfirm={() => {
        if (revision === undefined) return;
        void controller.mutate({ action: "remove", request: {
          ...mutation(), expected_revision: revision, plugin_id: remove.plugin_id, confirm_internal_only: true,
        } }).then(() => setRemove(null));
      }}>
      <p>移除 {remove.display_name} 的本机副本和对话选择，不改原目录。</p>
    </LocalConfirmationForm> : null}
  </section>;
}
