import { Archive, Import, Plus, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { ProjectPluginCreate } from "../modules/conversation/project-plugin-create.js";
import { ProjectPluginArchiveDialog, useProjectPluginArchives } from "../modules/conversation/project-plugin-archive.js";
import { ProjectPluginDialog, ProjectPluginPage, useProjectPlugins } from "../modules/conversation/interactive-project-plugins.js";
import { interactiveConversationRuntime, type InteractiveConversationRuntime, type InteractiveProject } from "../platform/interactive-conversation-runtime.js";
import { projectPluginArchiveRuntime } from "../platform/project-plugin-archive-runtime.js";
import { importModDistribution } from "../platform/mod-store-distribution.js";
import { LocalConfirmationForm } from "../ui/confirmation-layer.js";
import { BlankComponentCreate } from "./blank-component-create.js";

// Management projections deliberately bypass the component instance list: the
// original root and Sequence registration, not a new installation, own these rows.
export function ComponentProjectManagement({ runtime = interactiveConversationRuntime, onCatalogChanged }: Readonly<{
  runtime?: InteractiveConversationRuntime; onCatalogChanged: () => Promise<void>;
}>) {
  const [owner] = useState(() => ({}));
  const [rows, setRows] = useState<readonly InteractiveProject[]>([]);
  const [creating, setCreating] = useState<"choose" | "generic" | "project" | null>(null);
  const [kind, setKind] = useState<"generic" | "project">("generic");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null), [importing, setImporting] = useState(false);
  const [loading, setLoading] = useState(true), [next, setNext] = useState<string | null>(null);
  const generation = useRef(0);
  const read = useCallback(async (cursor: string | null = null, seek?: string) => {
    const attempt = ++generation.current;
    setLoading(true); setError(null);
    try {
      const found: InteractiveProject[] = [];
      const seen = new Set<string>();
      do {
        const page = await runtime.listProjects(cursor);
        if (attempt !== generation.current) return;
        found.push(...page.projects.filter((p) => p.parent_project_id === null && p.capabilities.inspect_project_plugin &&
          (p.project_plugin !== undefined || p.project_plugin_pending === true)));
        const after = page.nextCursor;
        if (after !== null && (after === cursor || seen.has(after))) throw Error("invalid_cursor");
        if (after !== null) seen.add(after);
        cursor = after;
      } while (seek !== undefined && cursor !== null && !found.some((p) => p.project_id === seek));
      setRows((existing) => [...new Map([...existing, ...found].map((p) => [p.project_id, p])).values()]);
      setNext(cursor);
    } catch { if (attempt === generation.current) setError("无法读取本机项目目录。"); }
    finally { if (attempt === generation.current) setLoading(false); }
  }, [runtime]);
  const refresh = useCallback(async (seek?: string) => { setRows([]); setNext(null); await read(null, seek); }, [read]);
  const selected = useRef<string | null>(null);
  const controller = useProjectPlugins(runtime.projectPlugins, true, owner, () => refresh(selected.current ?? undefined));
  selected.current = controller.projectId;
  const archives = useProjectPluginArchives(projectPluginArchiveRuntime, owner);
  const projectAvailable = runtime.projectPlugins !== undefined;
  const projectCreateAvailable = runtime.projectPlugins?.create !== undefined;
  useEffect(() => {
    if (projectAvailable) void refresh();
    return () => { ++generation.current; };
  }, [projectAvailable, refresh]);
  const lock = controller.busy || controller.unknown || controller.dialog !== null || archives.busy || archives.dialog !== null || importing || creating !== null;
  function created(id: string) { setCreating(null); controller.openCreated(id); void refresh(id); }
  function refreshCatalog() {
    void onCatalogChanged().catch(() => setError("组件列表暂未更新，请重新打开组件管理核对。"));
  }
  async function distribution() {
    if (lock) return;
    setImporting(true); setError(null); setNotice(null);
    try {
      const result = await importModDistribution();
      if (result.status === "candidate") setNotice(`已加入仓库待审：${result.name}。尚未安装。`);
    } catch { setError("未能确认导入结果，请到仓库核对待审候选。"); }
    finally { setImporting(false); }
  }
  return <section className="component-activation-settings" aria-label="管理组件">
    <header><h2>管理组件</h2></header>
    <div className="interactive-plugins__toolbar">
      <button type="button" disabled={lock} onClick={() => {
        setKind("generic"); setError(null); setNotice(null); setCreating(projectCreateAvailable ? "choose" : "generic");
      }}><Plus size={16} /> 创建组件</button>
      {projectAvailable && <button type="button" disabled={lock} onClick={() => void archives.previewImport()}><Archive size={16} /> 导入易辰项目</button>}
      <button type="button" disabled={lock} onClick={() => void distribution()}><Import size={16} /> 导入通用分发 ZIP</button>
      {projectAvailable && <button type="button" disabled={lock || loading} title="刷新" aria-label="刷新项目组件" onClick={() => void refresh(controller.projectId ?? undefined)}>
        <RefreshCw size={16} /></button>}
    </div>
    {error || controller.error || archives.error ? <p role="alert">{error ?? controller.error ?? archives.error}</p> : null}
    {archives.notice || notice ? <p role="status">{archives.notice ?? notice}</p> : null}
    {!projectAvailable ? null : controller.projectId === null ? <>
      <ul>{rows.map((p) => <li key={p.project_id}><button type="button" disabled={lock} onClick={() => controller.open(p)}>
        {p.project_plugin?.name ?? p.title}</button><small>{p.project_plugin_pending ? "有待核对操作" :
          p.project_plugin?.state === "prepared" ? "已保存，导航待核对" : "易辰项目"}</small></li>)}</ul>
      {next && <button type="button" disabled={lock || loading} onClick={() => void read(next)}>继续读取目录</button>}
    </> : <ProjectPluginPage key={controller.projectId} projectId={controller.projectId}
      project={rows.find((p) => p.project_id === controller.projectId)} controller={controller}
      edit={(p, action) => void controller.edit(p, action)} exportArchive={(p) => void archives.previewExport(p)}
      {...(archives.inspectSkill ? { inspectArchivedSkill: archives.inspectSkill } : {})} />}
    {controller.unknown && <button type="button" disabled={controller.busy} onClick={() => void controller.reconcile()}>核对原操作</button>}
    {controller.canContinue && <button type="button" disabled={controller.busy} onClick={() => void controller.continueOriginal()}>继续原操作</button>}
    {controller.dialog && <ProjectPluginDialog dialog={controller.dialog} busy={controller.busy} error={controller.error}
      onCancel={controller.cancel} onSubmit={(op) => void controller.submit(op)} onSetFolders={() => {}} />}
    {creating === "choose" && <LocalConfirmationForm title="创建组件" icon={Plus} confirmLabel="继续"
      busy={false} disabled={kind === "project" && !projectCreateAvailable} error={null}
      onCancel={() => setCreating(null)} onConfirm={() => setCreating(kind)}>
      <label className="interactive-dialog-field">组件类型<select value={kind}
        onChange={(event) => setKind(event.currentTarget.value === "project" ? "project" : "generic")}>
        <option value="generic">通用组件</option><option value="project" disabled={!projectCreateAvailable}>易辰项目组件</option>
      </select></label>
    </LocalConfirmationForm>}
    {creating === "generic" && <BlankComponentCreate onClose={() => { setCreating(null); refreshCatalog(); }}
      onCreated={({ name }) => { setCreating(null); setNotice(`已创建：${name}`); refreshCatalog(); }} />}
    {creating === "project" && <ProjectPluginCreate runtime={runtime} onCreated={created} onClose={() => setCreating(null)} />}
    <ProjectPluginArchiveDialog controller={archives} onImported={(result) => created(result.project_id)} />
  </section>;
}
