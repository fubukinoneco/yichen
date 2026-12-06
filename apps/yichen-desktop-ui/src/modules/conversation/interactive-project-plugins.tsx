import { ArrowLeft, FolderOpen, Pencil, Puzzle, RefreshCw, Unlink } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { InteractiveProject } from "../../platform/interactive-conversation-runtime.js";
import type { ProjectPluginAccess, ProjectPluginOperation, ProjectPluginRuntime, ProjectPluginSkillCurrentReason, ProjectPluginView } from "../../platform/interactive-project-plugin-runtime.js";
import type { ArchivedProjectSkill } from "../../platform/project-plugin-archive-runtime.js";
import { LocalConfirmationForm, LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { interactiveErrorCode, interactiveMutationUnconfirmed } from "./interactive-session-state.js";

export type ProjectPluginAction = ProjectPluginOperation["action"];
type Dialog = Readonly<{ project: InteractiveProject; view: ProjectPluginView; action: ProjectPluginAction }>;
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
const skillStatus: Record<ProjectPluginSkillCurrentReason, string> = {
  skill_replaced_or_withdrawn: "原导航 Skill 已被替换或撤销。",
  workbench_use_disabled: "导航 Skill 已登记，尚未允许工作台使用。可在北辰序轨的「调用环境可用性」中开启「允许工作台借用」，然后编辑项目插件并保存。",
  skill_not_loaded: "导航 Skill 已登记，序轨暂未加载。",
  sequence_owner_unavailable: "暂时无法核对序轨中的导航 Skill。",
  skill_access_revision_changed: "导航 Skill 的登记待重新核对。请编辑项目插件并保存。",
};

export function useProjectPlugins(runtime: ProjectPluginRuntime | undefined, active: boolean, owner: object, refresh: () => Promise<void>) {
  const identity = useMemo(() => ({ owner, active, runtime }), [owner, active, runtime]);
  const current = useRef<typeof identity | null>(identity);
  current.current = identity;
  const gate = useRef<typeof identity | null>(null);
  const [operation, setOperation] = useState<Readonly<{ owner: object; value: ProjectPluginOperation; confirmedPending: boolean }> | null>(null);
  const unknown = operation?.owner === owner ? operation.value : null;
  const [status, setStatus] = useState<Readonly<{ identity: typeof identity; busy: boolean; error: string | null }> | null>(null);
  const busy = status?.identity === identity && status.busy;
  const error = status?.identity === identity ? status.error : null;
  const [draft, setDialog] = useState<Readonly<{ identity: typeof identity; value: Dialog }> | null>(null);
  const dialog = draft?.identity === identity ? draft.value : null;
  const [route, setRoute] = useState<Readonly<{ identity: typeof identity; projectId: string }> | null>(null);
  const projectId = route?.identity === identity ? route.projectId : null;
  useEffect(() => {
    current.current = identity;
    return () => { if (current.current === identity) current.current = null; };
  }, [identity]);

  function begin() {
    if (!active || runtime === undefined || current.current !== identity || gate.current === identity) return false;
    gate.current = identity;
    setStatus({ identity, busy: true, error: null });
    return true;
  }
  function finish(message: string | null = null) {
    if (gate.current === identity) gate.current = null;
    if (current.current === identity) setStatus({ identity, busy: false, error: message });
  }
  async function edit(project: InteractiveProject, action: ProjectPluginAction, admitted = project) {
    if (unknown !== null || dialog !== null || project.parent_project_id !== null || admitted.project_id !== project.project_id ||
      !admitted.capabilities.manage_project_plugin || !runtime || !begin()) return;
    let message: string | null = null;
    try {
      const view = await runtime.view(project.project_id);
      if (current.current !== identity) return;
      if (view.pending !== undefined) {
        setOperation({ owner, value: view.pending, confirmedPending: true });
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
  async function committed(value: ProjectPluginOperation) {
    setOperation(null);
    setDialog(null);
    if (value.action === "release" || value.action === "delete") setRoute(null);
    else setRoute({ identity, projectId: value.request.project_id });
    await refresh();
  }
  async function apply(value: ProjectPluginOperation) {
    if (!runtime || !begin()) return;
    let message: string | null = null;
    try {
      await runtime.mutate(value);
      if (current.current === identity) await committed(value);
      else if (current.current?.owner === owner) setOperation(null);
    } catch (cause) {
      if (current.current?.owner !== owner) return;
      const code = interactiveErrorCode(cause);
      const reason = code.slice(code.lastIndexOf(".") + 1);
      const known = rejection.get(reason);
      if (code.endsWith(".project_plugin_task_pending")) {
        setOperation({ owner, value, confirmedPending: true });
        setDialog(null);
        message = "工作台仍在生成 Skill。稍后可继续原操作，不会再次提交生成任务。";
      } else if (known === undefined && interactiveMutationUnconfirmed(cause)) {
        setOperation({ owner, value, confirmedPending: false });
        setDialog(null);
        message = code.endsWith(".project_plugin_task_unconfirmed") ? "暂未确认原生成任务的结果。请核对原操作，不要重复提交。" :
          code.endsWith(".project_plugin_skill_unavailable") ? "暂时无法连接 Skill 管理服务。请核对原操作，不要重复提交。" :
          `项目插件操作结果未确认（${code}）。请核对原操作，不要重复提交。`;
      } else {
        message = known ?? `项目插件操作未接纳（${code}）。`;
        if (reason === "project_plugin_task_not_completed" || reason === "project_plugin_model_unavailable" ||
          reason === "project_plugin_channel_unavailable") {
          setOperation(null);
          if (unknown !== null) await refresh();
        }
        if (code.endsWith(".project_plugin_skill_not_applied")) {
          setOperation(null);
          setDialog(null);
          await refresh();
        }
      }
    } finally { finish(message); }
  }
  async function reconcile() {
    if (unknown === null || !runtime || !begin()) return;
    let message: string | null = null;
    try {
      const status = await runtime.receipt(unknown);
      if (current.current !== identity) return;
      if (status === "committed") await committed(unknown);
      else if (status === "rejected") {
        setOperation(null);
        setDialog(null);
        message = "Skill 未发生变更，原项目已保留。";
        await refresh();
      }
      else if (status === "pending") {
        setOperation({ owner, value: unknown, confirmedPending: true });
        message = "原操作尚未完成。可继续原操作。";
      } else message = "未找到已确认回执，不能判断操作是否生效。";
    } catch (cause) { message = `无法核对原操作（${interactiveErrorCode(cause)}）。`; }
    finally { finish(message); }
  }
  const canContinue = unknown !== null && operation?.confirmedPending === true;
  return { runtime, projectId, dialog, busy, unknown: unknown !== null, canContinue, error, edit, reconcile,
    resumeWithFolders: (before: InteractiveProject, after: InteractiveProject) => {
      if (after.revision > before.revision && after.directories?.some((folder) => folder.display_path !== null)) {
        return edit(after, "convert", before);
      }
    },
    submit: (value: ProjectPluginOperation) => { if (unknown === null && dialog !== null) return apply(value); },
    continueOriginal: () => { if (canContinue && unknown !== null) return apply(unknown); },
    adoptPending: (value: ProjectPluginOperation) => {
      if (unknown === null && !busy) setOperation({ owner, value, confirmedPending: true });
    },
    cancel: () => { if (!busy) setDialog(null); },
    open: (project: InteractiveProject) => {
      if (active && runtime && (project.project_plugin !== undefined || project.project_plugin_pending === true) &&
        project.capabilities.inspect_project_plugin && !busy && unknown === null) {
        setRoute({ identity, projectId: project.project_id });
      }
    },
    openCreated: (projectId: string) => {
      if (current.current === identity && active && runtime && !busy && unknown === null) setRoute({ identity, projectId });
    },
    close: () => setRoute(null),
  };
}
export type ProjectPluginController = ReturnType<typeof useProjectPlugins>;

export function ProjectPluginDialog({ dialog, busy, error, onCancel, onSubmit, onSetFolders }: Readonly<{
  dialog: Dialog; busy: boolean; error: string | null; onCancel: () => void; onSubmit: (value: ProjectPluginOperation) => void;
  onSetFolders: (project: InteractiveProject) => void;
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
  if ((action === "release" || action === "delete") && binding !== null) {
    const deleting = action === "delete";
    return <LocalConfirmationLayer busy={busy} error={error} onCancel={onCancel} onConfirm={() => {
      const base = { ...request(), plugin_id: binding.plugin_id };
      onSubmit(deleting ? { action, request: { ...base, confirm_internal_only: true } } : { action, request: base });
    }} model={{
      title: deleting ? "删除项目插件" : "解除项目插件", risk: deleting ? "destructive" : "consequential",
      summary: deleting ? "删除此插件、它专属的 Skill 及原项目、子项目和会话的内部记录。不删除本机文件夹及文件。"
        : "移除插件绑定和它专属的 Skill，保留原项目、子项目、会话和本机文件。",
      details: [binding.name ?? project.title], cancelLabel: "取消", confirmLabel: deleting ? "删除" : "解除",
    }} />;
  }
  const converting = action === "convert";
  const canSaveMetadata = action === "update" && binding?.state === "prepared" && binding.skill_current === undefined;
  const metadataOnly = canSaveMetadata && !generateSkill;
  const hasUsableFolders = folders.length > 0 && folders.every((folder) => folder.display_path !== null);
  const complete = hasUsableFolders && folders.every((folder) => access[folder.grant_ref] !== undefined);
  const disabled = !metadataOnly && !complete ||
    Array.from(name.trim()).length > 128 || purpose.trim() === "" || Array.from(purpose.trim()).length > 1024 ||
    name.includes("\0") || purpose.includes("\0") || (!converting && binding === null);
  return <LocalConfirmationForm title={converting ? "转换为项目插件" : "编辑项目插件"} icon={converting ? Puzzle : Pencil}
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
    <label className="interactive-dialog-field">插件名称<input value={name} placeholder={project.title} maxLength={256}
      disabled={busy || converting && !hasUsableFolders} onChange={(event) => setName(event.currentTarget.value)} /></label>
    <label className="interactive-dialog-field">用途<textarea value={purpose} rows={3} maxLength={2048}
      disabled={busy || converting && !hasUsableFolders} onChange={(event) => setPurpose(event.currentTarget.value)} /></label>
    {canSaveMetadata ? <label><input type="checkbox" checked={generateSkill} disabled={busy}
      onChange={(event) => setGenerateSkill(event.currentTarget.checked)} /> 生成导航 Skill</label> : null}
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
      {converting && project.capabilities.set_directories && !hasUsableFolders ?
        <button type="button" className="interactive-session__control" disabled={busy} onClick={() => onSetFolders(project)}>
          <FolderOpen size={15} aria-hidden="true" />设置项目文件夹</button> : null}
    </fieldset>}
  </LocalConfirmationForm>;
}

export function ProjectPluginPage({ projectId, project, controller, edit, exportArchive, inspectArchivedSkill }: Readonly<{
  projectId: string; project: InteractiveProject | undefined; controller: ProjectPluginController;
  edit: (project: InteractiveProject, action: ProjectPluginAction) => void;
  exportArchive?: (project: InteractiveProject) => void;
  inspectArchivedSkill?: (project: InteractiveProject) => Promise<ArchivedProjectSkill>;
}>) {
  const [view, setView] = useState<ProjectPluginView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const [archivedSkill, setArchivedSkill] = useState<ArchivedProjectSkill | "loading" | "failed" | null>(null);
  const { runtime } = controller;
  useEffect(() => {
    if (runtime === undefined) return;
    let live = true;
    setView(null); setError(null);
    void runtime.view(projectId).then((value) => { if (live) setView(value); }, (cause) => {
      if (live) setError(`无法读取项目插件（${interactiveErrorCode(cause)}）。`);
    });
    return () => { live = false; };
  }, [projectId, project?.revision, refresh, runtime]);
  const binding = view?.binding;
  const name = binding?.name ?? project?.project_plugin?.name ?? project?.title ?? "项目插件";
  return <section className="interactive-plugins" aria-label="项目插件首页">
    <div className="next-page-header">
      <button type="button" className="interactive-session__control" title="返回对话" aria-label="返回对话"
        disabled={controller.busy} onClick={controller.close}><ArrowLeft size={17} aria-hidden="true" /></button>
      <strong title={name}>{name}</strong>
      <button type="button" className="interactive-session__control" title="刷新项目插件" aria-label="刷新项目插件"
        disabled={controller.busy} onClick={() => setRefresh((value) => value + 1)}><RefreshCw size={16} aria-hidden="true" /></button>
    </div>
    <div className="interactive-plugins__body interactive-project-plugin-page">
      {error !== null ? <p role="alert">{error}</p> : view === null ? <p role="status">正在读取项目插件</p> :
        binding == null ? <p role="status">此项目没有插件绑定。</p> : <>
          <header className="interactive-plugins__toolbar"><h2>{name}</h2></header>
          {binding.purpose ? <p>{binding.purpose}</p> : null}
          <p>原项目：{project?.title ?? "暂未加载"}</p>
          <p role="status">{binding.state === "active" && binding.grants_complete && binding.skill_current === true ? "导航 Skill 已就绪"
            : binding.skill_current_reason !== undefined ? skillStatus[binding.skill_current_reason]
            : binding.state === "prepared" ? "项目插件已登记，导航 Skill 尚未就绪" : "项目插件授权或导航 Skill 待核对"}</p>
          <h3><FolderOpen size={16} aria-hidden="true" />Skill 文件夹权限</h3>
          <ul className="interactive-project-folder-list">{(project?.directories ?? []).map((folder) => <li key={folder.grant_ref}>
            <span className="interactive-folder-path">{folder.display_path ?? "文件夹不可用"}</span>
            <span>{binding.directory_access[folder.grant_ref] === "read_write" ? "读写" :
              binding.directory_access[folder.grant_ref] === "read" ? "只读" : "未绑定"}</span>
          </li>)}</ul>
          {project?.capabilities.manage_project_plugin && project.project_plugin?.plugin_id === binding.plugin_id && view.pending === undefined ?
            <div className="interactive-plugins__actions">
              <button type="button" disabled={controller.busy || controller.unknown} onClick={() => edit(project, "update")}>
                <Pencil size={15} aria-hidden="true" />编辑项目插件</button>
              <button type="button" disabled={controller.busy || controller.unknown} onClick={() => edit(project, "release")}>
                <Unlink size={15} aria-hidden="true" />解除项目插件</button>
              {exportArchive ? <button type="button" disabled={controller.busy || controller.unknown} onClick={() => exportArchive(project)}>
                <FolderOpen size={15} aria-hidden="true" />打包插件</button> : null}
              {inspectArchivedSkill ? <button type="button" disabled={controller.busy || controller.unknown || archivedSkill === "loading"}
                onClick={() => {
                  if (archivedSkill !== null) { setArchivedSkill(null); return; }
                  setArchivedSkill("loading");
                  void inspectArchivedSkill(project).then(setArchivedSkill, () => setArchivedSkill("failed"));
                }}>{archivedSkill === null ? "查看导入的 Skill 草稿" : "收起导入的 Skill 草稿"}</button> : null}
            </div> : null}
          {archivedSkill === "loading" ? <p role="status">正在读取导入的 Skill 草稿</p> : archivedSkill === "failed" ?
            <p role="alert">无法读取导入的 Skill 草稿。</p> : archivedSkill?.status === "absent" ?
              <p role="status">没有导入的 Skill 草稿。</p> : archivedSkill?.status === "unverified" ?
                <section className="interactive-dialog-field" aria-label="未验证的 Skill 草稿">
                  <strong>{archivedSkill.summary}</strong>
                  <label className="interactive-dialog-field">未验证，请使用 AI 校准。
                    <textarea aria-label="导入的导航 Skill 正文" readOnly rows={9} value={archivedSkill.navigation} />
                  </label>
                </section> : null}
        </>}
      {view?.pending !== undefined && !controller.unknown && project?.capabilities.manage_project_plugin ? <button type="button" disabled={controller.busy}
        onClick={() => { if (view.pending !== undefined) controller.adoptPending(view.pending); }}>检查未完成操作</button> : null}
    </div>
  </section>;
}
