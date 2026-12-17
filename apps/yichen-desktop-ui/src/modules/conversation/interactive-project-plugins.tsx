import { Archive, ArrowLeft, ArrowRight, BookOpen, FolderOpen, LayoutPanelTop, MessageSquare, Pencil, Puzzle, RefreshCw, Settings2, Trash2, Unlink, type LucideIcon } from "lucide-react";
import { createContext, type ReactNode, useContext, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { InteractiveConversationRuntime, InteractiveProject } from "../../platform/interactive-conversation-runtime.js";
import type { ProjectPluginAccess, ProjectPluginOperation, ProjectPluginRuntime, ProjectPluginView } from "../../platform/interactive-project-plugin-runtime.js";
import type { ArchivedProjectSkill } from "../../platform/project-plugin-archive-runtime.js";
import type { ProjectPageScope } from "../../platform/project-plugin-pages-runtime.js";
import type { ProjectPluginCommittedReceipt } from "../../platform/project-plugin-receipt.js";
import { LocalConfirmationForm } from "../../ui/confirmation-layer.js";
import { ProjectPluginSkills, useProjectPluginSkillChanges } from "./interactive-project-plugin-skills.js";
import { PROJECT_SETTINGS_TAB, ProjectPluginPageManagement, ProjectPluginTabs, ProjectPluginWebPage,
  useProjectPluginPages } from "./interactive-project-plugin-pages.js";
import { interactiveErrorCode, interactiveMutationUnconfirmed } from "./interactive-session-state.js";
import { projectPluginCleanupNotice } from "./project-plugin-cleanup-notice.js";
import { ProjectPluginSessionScope } from "./project-plugin-session-scope.js";
import "./interactive-project-plugin-settings.css";

export type ProjectPluginAction = ProjectPluginOperation["action"];
export type ProjectPluginLanding = "home" | "settings" | "files";
export const projectPluginCommand = {
  settings: "打开默认设置页", update: "编辑插件资料", export: "预览打包内容",
  release: "还原为普通项目", delete: "删除项目及对话",
} as const;
type Dialog = Readonly<{ project: InteractiveProject; view: ProjectPluginView; action: ProjectPluginAction }>;
type PendingOperation = Readonly<{ value: ProjectPluginOperation; confirmedPending: boolean }>;

// Both local views share the exact unresolved request, not a second write queue.
function projectPluginOperationScope(runtime: ProjectPluginRuntime | undefined) {
  let snapshot: Readonly<{ pending: PendingOperation | null; running: boolean }> = { pending: null, running: false };
  const listeners = new Set<() => void>();
  const update = (next: typeof snapshot) => { snapshot = next; for (const listener of listeners) listener(); };
  return {
    runtime,
    read: () => snapshot,
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    begin() {
      if (snapshot.running) return false;
      update({ ...snapshot, running: true });
      return true;
    },
    end: () => update({ ...snapshot, running: false }),
    setPending: (pending: PendingOperation | null) => update({ ...snapshot, pending }),
  };
}
type OperationScope = ReturnType<typeof projectPluginOperationScope>;
export const ProjectPluginOperationScope = createContext<OperationScope | null>(null);
export function useProjectPluginOperationScope(runtime: ProjectPluginRuntime | undefined, owner: object): OperationScope {
  return useMemo(() => projectPluginOperationScope(runtime), [owner, runtime]);
}

const rejection = new Map([
  ["project_plugin_directory_mismatch", "项目文件夹已经变更，请刷新后重新打开。"],
  ["project_plugin_binding_conflict", "项目插件状态已经变更，请刷新后重新打开。"],
  ["project_plugin_source_changed", "项目文件夹在读取时已变更。请刷新项目后重试。"],
  ["project_plugin_source_unavailable", "无法读取已绑定的项目文件夹。请检查路径和本机授权。"],
  ["revision_conflict", "项目已经变更，请刷新后重新打开。"],
  ["project_plugin_management_denied", "当前入口不能管理此项目插件。"],
  ["project_plugin_skill_not_applied", "Skill 未发生变更，原项目已保留。"],
  ["project_plugin_model_unavailable", "工作台没有可用的生成模型。请设置模型后重试，原项目已保留。"],
  ["project_plugin_channel_unavailable", "工作台的模型渠道不可用。请检查渠道和凭据后重试，原项目已保留。"],
  ["project_plugin_task_not_completed", "工作台没有生成可用的 Skill，原项目已保留。"],
  ["session_busy", "项目中仍有工作在运行，请稍后重试。"],
]);
export function useProjectPlugins(runtime: ProjectPluginRuntime | undefined, active: boolean, owner: object, refresh: () => Promise<void>, provided?: OperationScope) {
  const inherited = useContext(ProjectPluginOperationScope);
  const fallback = useProjectPluginOperationScope(runtime, owner);
  const scope = provided ?? (inherited !== null && inherited.runtime === runtime ? inherited : fallback);
  const lifecycle = useSyncExternalStore(scope.subscribe, scope.read, scope.read);
  const identity = useMemo(() => ({ owner, active, runtime, scope }), [owner, active, runtime, scope]);
  const current = useRef<typeof identity | null>(identity);
  current.current = identity;
  const [status, setStatus] = useState<Readonly<{ identity: typeof identity; error: string | null; notice: string | null }> | null>(null);
  const error = status?.identity === identity ? status.error : null;
  const notice = status?.identity === identity ? status.notice : null;
  const [draft, setDialog] = useState<Readonly<{ identity: typeof identity; value: Dialog }> | null>(null);
  const dialog = draft?.identity === identity ? draft.value : null;
  const [selected, setRoute] = useState<Readonly<{ identity: typeof identity; projectId: string; landing: ProjectPluginLanding }> | null>(null);
  const route = selected?.identity === identity ? selected : null;
  const projectId = route?.projectId ?? null;
  const skillChanges = useProjectPluginSkillChanges(runtime?.skills, active, owner, refresh,
    () => current.current === identity && !scope.read().running && scope.read().pending === null && dialog === null);
  const busy = active && lifecycle.running || skillChanges.busy;
  useEffect(() => {
    current.current = identity;
    return () => { if (current.current === identity) current.current = null; };
  }, [identity]);

  function begin() {
    if (!active || runtime === undefined || current.current !== identity || skillChanges.inFlight() || !scope.begin()) return false;
    setStatus({ identity, error: null, notice: null });
    return true;
  }
  function finish(message: string | null = null, settledNotice: string | null = null) {
    scope.end();
    if (current.current === identity) setStatus({ identity, error: message, notice: settledNotice });
  }
  async function edit(project: InteractiveProject, action: ProjectPluginAction, admitted = project) {
    if (scope.read().pending !== null || dialog !== null || project.parent_project_id !== null || admitted.project_id !== project.project_id ||
      !admitted.capabilities.manage_project_plugin || !runtime || !begin()) return;
    let message: string | null = null;
    try {
      const view = await runtime.view(project.project_id);
      if (current.current !== identity) return;
      if (view.skill_change_pending !== undefined || skillChanges.forProject(project.project_id)?.operation !== undefined) {
        setRoute({ identity, projectId: project.project_id, landing: "settings" });
        message = "项目有一项待核对的 Skill 操作。请在默认设置页核对原操作。";
        return;
      }
      if (view.pending !== undefined) {
        scope.setPending({ value: view.pending, confirmedPending: true });
        message = "项目有一项未完成的操作。可继续原操作。";
        return;
      }
      if (view.revision !== project.revision || (action === "convert" ? view.binding !== null :
        view.binding === null || view.binding.plugin_id !== project.project_plugin?.plugin_id)) {
        message = "项目已变更，请刷新后重新打开。";
        await refresh();
        return;
      }
      setDialog({ identity, value: { project, view, action } });
    } catch (cause) { message = `无法读取项目插件（${interactiveErrorCode(cause)}）。`; }
    finally { finish(message); }
  }
  async function committed(value: ProjectPluginOperation, receipt: ProjectPluginCommittedReceipt) {
    setDialog(null);
    const removing = value.action === "release" || value.action === "delete";
    if (removing) setRoute(null);
    else setRoute({ identity, projectId: value.request.project_id, landing: "settings" });
    const outcome = removing ? (value.action === "delete" ? "易辰内部的项目、子项目和会话已删除，外部原件保留。"
      : "已还原为普通项目，项目、会话和外部原件均保留。") + projectPluginCleanupNotice(receipt.privateMaterialCleanup) : null;
    try {
      await refresh();
      return outcome;
    } catch {
      return (outcome ?? "项目插件操作已完成。") + "目录未能刷新，请刷新目录核对。";
    }
  }
  async function apply(value: ProjectPluginOperation, continuing = false) {
    const pending = scope.read().pending;
    if (!runtime || (continuing ? pending?.value !== value || !pending.confirmedPending : pending !== null) || !begin()) return;
    let message: string | null = null;
    let settledNotice: string | null = null;
    try {
      const receipt = await runtime.mutate(value);
      scope.setPending(null);
      if (current.current === identity) settledNotice = await committed(value, receipt);
    } catch (cause) {
      const code = interactiveErrorCode(cause);
      const reason = code.slice(code.lastIndexOf(".") + 1);
      const known = rejection.get(reason);
      if (code.endsWith(".project_plugin_task_pending")) {
        scope.setPending({ value, confirmedPending: true });
        if (current.current === identity) setDialog(null);
        message = "工作台仍在生成 Skill。稍后可继续原操作，不会再次提交生成任务。";
      } else if (known === undefined && interactiveMutationUnconfirmed(cause)) {
        scope.setPending({ value, confirmedPending: false });
        if (current.current === identity) setDialog(null);
        message = code.endsWith(".project_plugin_task_unconfirmed") ? "暂未确认原生成任务的结果。请核对原操作，不要重复提交。" :
          code.endsWith(".project_plugin_skill_unavailable") ? "暂时无法连接 Skill 管理服务。请核对原操作，不要重复提交。" :
          `项目插件操作结果未确认（${code}）。请核对原操作，不要重复提交。`;
      } else {
        message = known ?? `项目插件操作未接纳（${code}）。`;
        if (reason === "project_plugin_task_not_completed" || reason === "project_plugin_model_unavailable" ||
          reason === "project_plugin_channel_unavailable") {
          scope.setPending(null);
          if (continuing && current.current === identity) await refresh();
        }
        if (code.endsWith(".project_plugin_skill_not_applied")) {
          scope.setPending(null);
          if (current.current === identity) {
            setDialog(null);
            await refresh();
          }
        }
      }
    } finally { finish(message, settledNotice); }
  }
  async function reconcile() {
    const pending = scope.read().pending;
    if (pending === null || !runtime || !begin()) return;
    let message: string | null = null;
    let settledNotice: string | null = null;
    try {
      const receipt = await runtime.receipt(pending.value);
      if (receipt.status === "pending" || receipt.status === "unknown") {
        scope.setPending({ value: pending.value, confirmedPending: receipt.status === "pending" });
        message = receipt.status === "pending" ? "原操作尚未完成。可继续原操作。" : "未找到已确认回执，不能判断操作是否生效。";
      } else {
        scope.setPending(null);
        if (current.current !== identity) return;
        if (receipt.status === "committed") settledNotice = await committed(pending.value, receipt);
        else {
          setDialog(null);
          message = "原操作未生效，项目仍保留。";
          await refresh();
        }
      }
    } catch (cause) { message = `无法核对原操作（${interactiveErrorCode(cause)}）。`; }
    finally { finish(message, settledNotice); }
  }
  const canContinue = lifecycle.pending?.confirmedPending === true;
  return { runtime, route, projectId, dialog, busy, unknown: lifecycle.pending !== null, canContinue, error, notice, edit, reconcile, skillChanges,
    resumeWithFolders: (before: InteractiveProject, after: InteractiveProject) => {
      if (after.revision > before.revision && after.directories?.some((folder) => folder.display_path !== null)) {
        return edit(after, "convert", before);
      }
    },
    submit: (value: ProjectPluginOperation) => {
      if (dialog !== null && value.action === dialog.action && value.request.project_id === dialog.project.project_id &&
        value.request.expected_revision === dialog.view.revision &&
        (!("plugin_id" in value.request) || value.request.plugin_id === dialog.view.binding?.plugin_id)) return apply(value);
    },
    continueOriginal: () => {
      const pending = scope.read().pending;
      if (pending?.confirmedPending === true) return apply(pending.value, true);
    },
    adoptPending: (value: ProjectPluginOperation) => {
      if (current.current === identity && active && !scope.read().running && scope.read().pending === null && !skillChanges.inFlight()) {
        scope.setPending({ value, confirmedPending: true });
      }
    },
    cancel: () => { if (!busy) setDialog(null); },
    open: (project: InteractiveProject, landing: ProjectPluginLanding = "home") => {
      if (current.current === identity && active && runtime && (project.project_plugin !== undefined || project.project_plugin_pending === true) &&
        project.capabilities.inspect_project_plugin && !scope.read().running && scope.read().pending === null && !skillChanges.inFlight()) {
        setRoute({ identity, projectId: project.project_id, landing });
      }
    },
    openCreated: (projectId: string) => {
      if (current.current === identity && active && runtime && !scope.read().running && scope.read().pending === null && !skillChanges.inFlight()) {
        setRoute({ identity, projectId, landing: "home" });
      }
    },
    close: () => setRoute(null),
  };
}
export type ProjectPluginController = ReturnType<typeof useProjectPlugins>;

export function ProjectPluginRecovery({ controller }: Readonly<{ controller: ProjectPluginController }>) {
  if (!controller.unknown) return null;
  return <div className="interactive-plugins__actions project-plugin-settings__recovery">
    <span role="status">{controller.canContinue ? "项目有一项已接纳、未完成的操作。" : "项目插件操作结果待核对。"}</span>
    <button type="button" className="interactive-session__control" disabled={controller.busy}
      onClick={() => void controller.reconcile()}><RefreshCw size={15} aria-hidden="true" />核对原操作</button>
    {controller.canContinue ? <button type="button" className="interactive-session__control" disabled={controller.busy}
      onClick={() => void controller.continueOriginal()}>继续原操作</button> : null}
  </div>;
}

function ProjectPluginDispositionDialog({ dialog: { project, view }, action, busy, error, onCancel, onSubmit }: Readonly<{
  dialog: Dialog; action: "release" | "delete"; busy: boolean; error: string | null;
  onCancel: () => void; onSubmit: (value: ProjectPluginOperation) => void;
}>) {
  const [accepted, setAccepted] = useState(false);
  const deleting = action === "delete";
  const title = projectPluginCommand[action];
  const binding = view.binding;
  if (binding === null) return null;
  return <LocalConfirmationForm title={title} icon={deleting ? Trash2 : Unlink}
    busy={busy} disabled={deleting && !accepted} error={error} onCancel={onCancel} confirmLabel={title}
    onConfirm={() => {
      const request = { mutation_id: conversationSessionMutationId(), project_id: project.project_id,
        expected_revision: view.revision, plugin_id: binding.plugin_id };
      if (!deleting) onSubmit({ action, request });
      else if (accepted) onSubmit({ action, request: { ...request, confirm_internal_only: true } });
    }}>
    <dl className="project-plugin-settings__facts">
      <div><dt>原项目</dt><dd>{project.title}</dd></div>
      <div><dt>插件显示名</dt><dd>{binding.name ?? project.title}</dd></div>
      <div><dt>{deleting ? "永久删除" : "撤销"}</dt><dd>{deleting ? "易辰内部的项目、子项目、会话及其内容，以及专属 Skill、作者页和插件绑定。"
        : "插件绑定、专属 Skill 和作者页入口。"}</dd></div>
      <div><dt>保留</dt><dd>{deleting ? "已绑定的外部目录、原画、模型、外部 Skill 和作者页源文件。"
        : "原项目、子项目和会话，以及所有外部目录和源文件。"}</dd></div>
    </dl>
    {deleting ? <label className="project-plugin-delete-ack"><input type="checkbox" checked={accepted} disabled={busy}
      onChange={(event) => setAccepted(event.currentTarget.checked)} />我确认只删除上列易辰内部记录</label> : null}
  </LocalConfirmationForm>;
}

export function ProjectPluginDialog({ dialog, busy, error, onCancel, onSubmit, onSetFolders }: Readonly<{
  dialog: Dialog; busy: boolean; error: string | null; onCancel: () => void; onSubmit: (value: ProjectPluginOperation) => void;
  onSetFolders?: (project: InteractiveProject) => void;
}>) {
  const { project, view, action } = dialog;
  const binding = view.binding;
  const [name, setName] = useState(binding?.name ?? project.title);
  const [purpose, setPurpose] = useState(binding?.purpose ?? "");
  const [generateSkill, setGenerateSkill] = useState(false);
  const folders = project.directories ?? [];
  const [access, setAccess] = useState<Readonly<Partial<Record<string, ProjectPluginAccess>>>>(() =>
    Object.fromEntries(folders.map(({ grant_ref }) => [grant_ref, binding?.directory_access[grant_ref]])));
  const request = () => ({ mutation_id: conversationSessionMutationId(), project_id: project.project_id, expected_revision: view.revision });
  if (action === "release" || action === "delete") {
    return <ProjectPluginDispositionDialog dialog={dialog} action={action} busy={busy} error={error} onCancel={onCancel} onSubmit={onSubmit} />;
  }
  const converting = action === "convert";
  const completeSkills = (binding?.archive_skills?.length ?? 0) > 0;
  const canSaveMetadata = action === "update" && (completeSkills || binding?.state === "prepared" && binding.skill_current === undefined);
  const metadataOnly = canSaveMetadata && (completeSkills || !generateSkill);
  const hasUsableFolders = folders.length > 0 && folders.every((folder) => folder.display_path !== null);
  const complete = hasUsableFolders && folders.every((folder) => access[folder.grant_ref] !== undefined);
  const disabled = !metadataOnly && !complete ||
    Array.from(name.trim()).length > 128 || purpose.trim() === "" || Array.from(purpose.trim()).length > 1024 ||
    name.includes("\0") || purpose.includes("\0") || (!converting && binding === null);
  return <LocalConfirmationForm title={converting ? "转换为项目插件" : projectPluginCommand.update} icon={converting ? Puzzle : Pencil}
    busy={busy} disabled={disabled} error={error} onCancel={onCancel}
    confirmLabel={converting ? "创建" : canSaveMetadata && generateSkill ? "生成" : "保存"} onConfirm={() => {
      if (disabled) return;
      const details = { ...request(), name: name.trim() || project.title, purpose: purpose.trim() };
      if (metadataOnly && action === "update" && binding !== null) {
        onSubmit({ action, request: { ...details, plugin_id: binding.plugin_id, mode: "metadata_only" } });
        return;
      }
      const directory_access: Record<string, ProjectPluginAccess> = {};
      for (const { grant_ref } of folders) {
        const choice = access[grant_ref];
        if (choice === undefined) return;
        directory_access[grant_ref] = choice;
      }
      if (converting) onSubmit({ action, request: { ...details, directory_access } });
      else if (action === "update" && binding) onSubmit({ action, request: { ...details, directory_access, plugin_id: binding.plugin_id } });
    }}>
    <p className="interactive-folder-path">原项目：{project.title}</p>
    <label className="interactive-dialog-field">插件显示名<input value={name} placeholder={project.title} maxLength={256}
      disabled={busy || converting && !hasUsableFolders} onChange={(event) => setName(event.currentTarget.value)} /></label>
    <label className="interactive-dialog-field">用途<textarea value={purpose} rows={3} maxLength={2048}
      disabled={busy || converting && !hasUsableFolders} onChange={(event) => setPurpose(event.currentTarget.value)} /></label>
    {canSaveMetadata && !completeSkills ? <label><input type="checkbox" checked={generateSkill} disabled={busy}
      onChange={(event) => setGenerateSkill(event.currentTarget.checked)} /> 生成旧版导航 Skill</label> : null}
    {metadataOnly ? null : <fieldset className="interactive-project-plugin-folders">
      <legend>Skill 文件夹权限</legend>
      {folders.length === 0 ? <p>尚无绑定文件夹。</p> :
        folders.map((folder) => <label key={folder.grant_ref} className="interactive-dialog-field">
          <span className="interactive-folder-path">{folder.display_path ?? "文件夹不可用"}</span>
          <select value={access[folder.grant_ref] ?? ""} disabled={busy || folder.display_path === null}
            onChange={(event) => {
              const choice = event.currentTarget.value;
              if (choice === "read" || choice === "read_write") setAccess({ ...access, [folder.grant_ref]: choice });
            }}>
            <option value="" disabled>选择权限</option>
            <option value="read">只读</option><option value="read_write">读写</option>
          </select>
        </label>)}
      {converting && project.capabilities.set_directories && !hasUsableFolders && onSetFolders ?
        <button type="button" className="interactive-session__control" disabled={busy} onClick={() => onSetFolders(project)}>
          <FolderOpen size={15} aria-hidden="true" />设置项目文件夹</button> : null}
    </fieldset>}
  </LocalConfirmationForm>;
}

const settingsSections = {
  about: { title: "项目资料", icon: Settings2 }, files: { title: "外部文件", icon: FolderOpen },
  chats: { title: "项目会话", icon: MessageSquare }, skills: { title: "项目 Skill", icon: BookOpen },
  pages: { title: "作者页面", icon: LayoutPanelTop }, archive: { title: "打包与导出", icon: Archive },
  disposition: { title: "项目处置", icon: Unlink },
} satisfies Record<string, { title: string; icon: LucideIcon }>;
type SettingsSection = keyof typeof settingsSections;
const settingsSectionKeys = Object.keys(settingsSections) as SettingsSection[];

function SettingsSection({ name, id, action, children }: Readonly<{
  id: string; name: Exclude<SettingsSection, "skills">; action?: ReactNode; children: ReactNode;
}>) {
  const { title, icon: Icon } = settingsSections[name];
  return <section className="project-plugin-settings__section" id={id} tabIndex={-1} aria-labelledby={`${id}-title`}>
    <header className="interactive-plugins__toolbar project-plugin-settings__heading">
      <h3 id={`${id}-title`}><Icon size={16} aria-hidden="true" />{title}</h3>{action}
    </header>
    {children}
  </section>;
}

export function ProjectPluginPage({ projectId, project, controller, edit, exportArchive, inspectArchivedSkill,
  conversationRuntime, workspaceId = null, host = "workbench", setFolders, externalBusy = false, deleteBlocked = false }: Readonly<{
  projectId: string; project: InteractiveProject | undefined; controller: ProjectPluginController;
  edit: (project: InteractiveProject, action: ProjectPluginAction) => void;
  exportArchive?: (project: InteractiveProject) => void;
  inspectArchivedSkill?: (project: InteractiveProject) => Promise<ArchivedProjectSkill>;
  conversationRuntime?: Pick<InteractiveConversationRuntime, "listProjects" | "listSessions">;
  workspaceId?: string | null;
  host?: "workbench" | "components";
  setFolders?: (project: InteractiveProject) => void;
  externalBusy?: boolean;
  deleteBlocked?: boolean;
}>) {
  const [view, setView] = useState<ProjectPluginView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const [pageRefresh, setPageRefresh] = useState(0);
  const [selection, setSelection] = useState<{ route: ProjectPluginController["route"]; plugin: string | undefined; page: string } | null>(null);
  const tabId = useId();
  const { runtime, route, skillChanges } = controller;
  const focusRequest = useRef<ProjectPluginController["route"]>(null);
  const sectionId = (key: SettingsSection) => `${tabId}-settings-${key}`;
  const skillFeedback = skillChanges.forProject(projectId);
  const skillReload = skillFeedback?.reload;
  useEffect(() => {
    if (runtime === undefined) return;
    let live = true;
    setView(null); setError(null);
    void runtime.view(projectId).then((value) => { if (live) setView(value); }, (cause) => {
      if (live) setError(`无法读取项目插件（${interactiveErrorCode(cause)}）。`);
    });
    return () => { live = false; };
  }, [projectId, project?.revision, refresh, runtime, skillReload]);
  const binding = view?.binding;
  const name = binding?.name ?? project?.project_plugin?.name ?? project?.title ?? "项目插件";
  const canManage = binding != null && project?.project_id === projectId && project.parent_project_id === null &&
    project.capabilities.inspect_project_plugin === true && project.capabilities.manage_project_plugin === true &&
    project.project_plugin?.plugin_id === binding.plugin_id;
  const controlsDisabled = externalBusy || controller.busy || controller.unknown || controller.dialog !== null;
  const skillUnresolved = skillFeedback?.operation !== undefined || view?.skill_change_pending !== undefined;
  const legacyDirectoryAccess = binding?.skill_current !== undefined;
  const pageRuntime = runtime?.pages;
  const pageScope = useMemo((): ProjectPageScope | null => view?.project_id === projectId && binding != null && view.pending === undefined
    ? { project_id: projectId, plugin_id: binding.plugin_id, expected_revision: view.revision } : null,
  [projectId, view?.project_id, view?.revision, view?.pending, binding?.plugin_id]);
  const pageLoad = useProjectPluginPages(pageRuntime, pageScope, pageRefresh);
  const pages = pageLoad.value?.pages ?? [];
  const pluginId = binding?.plugin_id ?? project?.project_plugin?.plugin_id;
  const needsRecovery = controller.unknown || view?.pending !== undefined || skillUnresolved;
  const pageChoice = needsRecovery ? PROJECT_SETTINGS_TAB : selection?.route === route && selection.plugin === pluginId ? selection.page :
    route?.landing === "settings" || route?.landing === "files" ? PROJECT_SETTINGS_TAB : undefined;
  const selectedPage = pageChoice === undefined ? pages[0] : pages.find(page => page.page_id === pageChoice);
  const currentTab = selectedPage?.page_id ?? PROJECT_SETTINGS_TAB;
  const checkingPageHome = pageChoice === undefined && pageLoad.pending && pageLoad.value === null;
  const canEdit = canManage && !needsRecovery && !controlsDisabled && view?.revision === project?.revision && !project?.project_plugin_pending;
  const reloadPages = () => setPageRefresh(value => value + 1);
  const tabPanel = { role: "tabpanel", id: `${tabId}-panel`, "aria-labelledby": `${tabId}-tab-${currentTab}` } as const;
  const filesId = sectionId("files");
  const settingsReady = binding != null && !error && !checkingPageHome && selectedPage === undefined;
  useEffect(() => {
    if (route?.landing !== "files" || !settingsReady || focusRequest.current === route) return;
    document.getElementById(filesId)?.focus();
    focusRequest.current = route;
  }, [filesId, route, settingsReady]);

  const backLabel = host === "workbench" ? "返回对话" : "返回组件列表";
  const folderLabel = host === "workbench" ? "设置项目文件夹" : "到工作台设置文件夹";
  const FolderIcon = host === "workbench" ? FolderOpen : ArrowRight;
  return <section className="interactive-plugins interactive-plugins--project" aria-label="项目插件首页">
    <div className="next-page-header project-plugin-page-header">
      <button type="button" className="interactive-session__control" title={backLabel} aria-label={backLabel}
        disabled={controller.busy} onClick={controller.close}><ArrowLeft size={17} aria-hidden="true" /></button>
      <strong title={name}>{name}</strong>
      <button type="button" className="interactive-session__control" title="刷新项目插件" aria-label="刷新项目插件"
        disabled={controller.busy} onClick={() => { setRefresh((value) => value + 1); reloadPages(); }}><RefreshCw size={16} aria-hidden="true" /></button>
      <ProjectPluginTabs id={tabId} pages={pages} selected={currentTab} onSelect={page =>
        setSelection({ route, plugin: pluginId, page })} />
    </div>
    {selectedPage !== undefined && pageScope !== null && pageRuntime !== undefined ?
      <div {...tabPanel} className="project-plugin-page-panel">
        <ProjectPluginWebPage key={`${pageScope.plugin_id}/${selectedPage.page_id}/${selectedPage.revision}/${pageRefresh}`}
          selected={selectedPage} runtime={pageRuntime} scope={pageScope} />
      </div> :
    <div {...tabPanel} className="interactive-plugins__body interactive-project-plugin-page project-plugin-settings">
      <ProjectPluginRecovery controller={controller} />
      {error !== null ? <p role="alert">{error}</p> : view === null ? <p role="status">正在读取项目插件</p> : checkingPageHome ?
        <p role="status">正在读取项目页面</p> : null}
      {view?.pending !== undefined && !controller.unknown && project?.capabilities.manage_project_plugin ? <button type="button" disabled={controller.busy}
        className="interactive-session__control" onClick={() => { if (view.pending !== undefined) controller.adoptPending(view.pending); }}>
        <RefreshCw size={15} aria-hidden="true" />查看未完成的项目插件操作</button> : null}
      {view !== null && !error && !checkingPageHome && (binding == null ? <p role="status">此项目没有插件绑定。</p> :
        <div className="project-plugin-settings__layout">
          <nav className="project-plugin-settings__index" aria-label="设置分区">
            {settingsSectionKeys.filter(key => key !== "disposition" || canManage).map(key => {
              const Icon = settingsSections[key].icon;
              return <button type="button" key={key} onClick={() => {
                const section = document.getElementById(sectionId(key));
                section?.focus({ preventScroll: true });
                section?.scrollIntoView({ block: "start" });
              }}><Icon size={15} aria-hidden="true" />{settingsSections[key].title}</button>;
            })}
          </nav>
          <div className="project-plugin-settings__body">
            <header className="project-plugin-settings__title"><h2>项目设置</h2>
              {project ? <span className="project-plugin-settings__tag" data-manage={canManage}>{canManage ? "本机可管理" : "仅查看"}</span> : null}
            </header>
            <SettingsSection name="about" id={sectionId("about")} action={canManage && project ?
              <button type="button" className="interactive-session__control" disabled={!canEdit} onClick={() => edit(project, "update")}>
                <Pencil size={15} aria-hidden="true" />{projectPluginCommand.update}</button> : null}>
              <dl className="project-plugin-settings__facts">
                <div><dt>插件显示名</dt><dd>{name}</dd></div>
                <div><dt>原项目</dt><dd>{project?.title ?? "暂未加载"}</dd></div>
                <div><dt>用途</dt><dd>{binding.purpose ?? "未填写"}</dd></div>
              </dl>
            </SettingsSection>
            <SettingsSection name="files" id={filesId} action={canManage && project?.capabilities.set_directories && setFolders ?
              <button type="button" className="interactive-session__control" disabled={!canEdit} onClick={() => setFolders(project)}>
                <FolderIcon size={15} aria-hidden="true" />{folderLabel}</button> : null}>
              {project?.directories?.length ? <ul className="project-plugin-settings__folders" aria-label="已绑定的项目目录">
                {project.directories.map((folder, index) => <li key={folder.grant_ref}>
                  <span><FolderOpen size={15} aria-hidden="true" />{folder.display_path ?? "文件夹不可用"}</span>
                  <span className="project-plugin-settings__tag">{index === 0 ? "主目录" : "附加目录"}</span>
                  {legacyDirectoryAccess ? <small>旧导航 Skill：{binding.directory_access[folder.grant_ref] === "read_write" ? "读写" :
                    binding.directory_access[folder.grant_ref] === "read" ? "只读" : "未授予"}</small> : null}
                </li>)}
              </ul> : <p>{project === undefined ? "暂未加载项目目录。" : "没有可查看的项目目录。"}</p>}
              <p className="project-plugin-settings__muted">项目目录绑定不等于 Skill 授权。处置不删除外部原件。</p>
            </SettingsSection>
            <SettingsSection name="chats" id={sectionId("chats")}>
              <p>原项目与子项目的会话在还原时保留，在删除时永久移除。</p>
              {conversationRuntime && project?.capabilities.inspect_project_plugin && !controller.unknown && view.pending === undefined ?
                <ProjectPluginSessionScope key={`${projectId}/${view.revision}`} projectId={projectId}
                  runtime={conversationRuntime} workspaceId={workspaceId} /> : null}
            </SettingsSection>
            <div className="project-plugin-settings__section" id={sectionId("skills")} tabIndex={-1}>
              <ProjectPluginSkills view={view} binding={binding} changes={skillChanges} canManage={canManage}
                disabled={controlsDisabled}
                {...(canManage && binding.archive_draft_present === true && project && inspectArchivedSkill ?
                  { inspectLegacyDraft: () => inspectArchivedSkill(project) } : {})} />
            </div>
            <SettingsSection name="pages" id={sectionId("pages")}>
              <p>{pages.length > 0 ? <>项目首页：{pages[0]?.title}。默认设置页固定在最右。</> :
                pageLoad.value !== null ? "默认设置页是当前首页。" : "默认设置页固定在最右。"}</p>
              {pageLoad.failed ? <p role="status">当前无法读取作者页面。</p> : null}
              {canManage && pageRuntime !== undefined && pageScope !== null && pageLoad.value !== null ?
                <ProjectPluginPageManagement key={`${pageScope.plugin_id}/${pageScope.expected_revision}`} runtime={pageRuntime}
                  scope={pageScope} view={pageLoad.value} update={pageLoad.update} reload={reloadPages}
                  disabled={!canEdit || pageLoad.pending} /> : null}
            </SettingsSection>
            <SettingsSection name="archive" id={sectionId("archive")} action={canManage && project && exportArchive ?
              <button type="button" className="interactive-session__control" disabled={!canEdit} onClick={() => exportArchive(project)}>
                <Archive size={15} aria-hidden="true" />{projectPluginCommand.export}</button> : null}>
              <dl className="project-plugin-settings__facts">
                <div><dt>随包范围</dt><dd>已核对的完整 Skill、作者页面及其资源。以打包预览为准。</dd></div>
                <div><dt>按需加入</dt><dd>项目目录副本、项目会话原文。</dd></div>
                <div><dt>不随包</dt><dd>默认设置页和本机授权。</dd></div>
              </dl>
            </SettingsSection>
            {canManage && project ? <SettingsSection name="disposition" id={sectionId("disposition")}>
              <div className="project-plugin-settings__action">
                <div><strong>保留项目和会话</strong><p>只撤销插件绑定、专属 Skill 和作者页入口。</p></div>
                <button type="button" className="interactive-session__control" disabled={!canEdit} onClick={() => edit(project, "release")}>
                  <Unlink size={15} aria-hidden="true" />{projectPluginCommand.release}</button>
              </div>
              <div className="project-plugin-settings__action" data-tone="danger">
                <div><strong>永久删除易辰内部记录</strong><p>删除项目、子项目、会话及专属绑定；保留外部原件。</p></div>
                <button type="button" className="interactive-session__control" data-tone="danger" disabled={!canEdit || deleteBlocked}
                  onClick={() => edit(project, "delete")}><Trash2 size={15} aria-hidden="true" />{projectPluginCommand.delete}</button>
              </div>
            </SettingsSection> : null}
          </div>
        </div>)}
    </div>}
  </section>;
}
