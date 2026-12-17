import { Folder, MessageSquare, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import type { InteractiveConversationRuntime, InteractiveProject, InteractiveSession } from "../../platform/interactive-conversation-runtime.js";

type ScopeRuntime = Pick<InteractiveConversationRuntime, "listProjects" | "listSessions">;
type Page<T> = Readonly<{ rows: readonly T[]; next: string | null }>;
const projectKey = (row: InteractiveProject) => row.project_id;
const sessionKey = (row: InteractiveSession) => row.session.conversation_id;

function useScopePage<T>(read: (cursor: string | null) => Promise<Page<T>>, key: (row: T) => string) {
  const [request, setRequest] = useState<{ cursor: string | null }>(() => ({ cursor: null }));
  const [result, setResult] = useState<Readonly<{ request: typeof request; page: Page<T>; failed: boolean }> | null>(null);
  useEffect(() => {
    let live = true;
    void read(request.cursor).then(page => {
      if (!live) return;
      setResult(previous => ({ request, failed: false, page: { next: page.next,
        rows: request.cursor === null ? page.rows : [...new Map([...(previous?.page.rows ?? []), ...page.rows]
          .map(row => [key(row), row])).values()] } }));
    }, () => { if (live) setResult(previous => ({ request, failed: true, page: previous?.page ?? { rows: [], next: null } })); });
    return () => { live = false; };
  }, [request, read, key]);
  const next = result?.page.next ?? null;
  return { rows: result?.page.rows ?? [], loading: result?.request !== request, failed: result?.failed === true,
    more: next === null ? undefined : () => setRequest({ cursor: next }), reload: () => setRequest({ cursor: null }) };
}

function ScopePageActions({ page, nextLabel, loadingLabel }: Readonly<{
  page: Readonly<{ loading: boolean; failed: boolean; reload: () => void; more: (() => void) | undefined }>;
  nextLabel: string; loadingLabel: string;
}>) {
  if (page.loading) return <p role="status">{loadingLabel}</p>;
  if (page.failed) return <div className="interactive-plugins__actions">
    <span role="alert">清单暂不可用。</span>
    <button type="button" className="interactive-session__control" onClick={page.reload}>
      <RefreshCw size={14} aria-hidden="true" />重新读取</button>
  </div>;
  return page.more === undefined ? null : <button type="button" className="interactive-session__control" onClick={page.more}>{nextLabel}</button>;
}

function SessionRows({ projectId, runtime, workspaceId }: Readonly<{
  projectId: string; runtime: ScopeRuntime; workspaceId: string | null;
}>) {
  const read = useCallback(async (cursor: string | null) => {
    const { sessions, nextCursor } = await runtime.listSessions(cursor, projectId);
    if (sessions.some(row => row.project_id !== projectId || workspaceId !== null && row.session.source_workspace_id !== workspaceId)) {
      throw new Error("project_plugin_session_scope_mismatch");
    }
    return { rows: sessions.filter(row => row.state === "open"), next: nextCursor };
  }, [projectId, runtime, workspaceId]);
  const page = useScopePage(read, sessionKey);
  return <>
    {page.rows.length > 0 ? <ul className="project-plugin-settings__scope-rows" aria-label="当前可查看的会话">
      {page.rows.map(row => <li key={sessionKey(row)}><MessageSquare size={14} aria-hidden="true" />{row.title}</li>)}
    </ul> : !page.loading && !page.failed && page.more === undefined ? <p>没有可查看的开放会话。</p> : null}
    <ScopePageActions page={page} nextLabel="继续读取会话" loadingLabel="正在读取会话" />
  </>;
}

function ChildSessions({ project, runtime, workspaceId }: Readonly<{
  project: InteractiveProject; runtime: ScopeRuntime; workspaceId: string | null;
}>) {
  const [open, setOpen] = useState(false);
  return <details onToggle={event => setOpen(event.currentTarget.open)}>
    <summary><Folder size={14} aria-hidden="true" />{project.title}</summary>
    {open ? <SessionRows projectId={project.project_id} runtime={runtime} workspaceId={workspaceId} /> : null}
  </details>;
}

function ProjectSessionGroups({ projectId, runtime, workspaceId }: Readonly<{
  projectId: string; runtime: ScopeRuntime; workspaceId: string | null;
}>) {
  const readChildren = useCallback(async (cursor: string | null) => {
    const { projects, nextCursor } = await runtime.listProjects(cursor);
    return { rows: projects.filter(row => row.parent_project_id === projectId), next: nextCursor };
  }, [runtime, projectId]);
  const children = useScopePage(readChildren, projectKey);
  return <div className="project-plugin-settings__session-groups">
    <p>仅显示当前可查看的开放会话，不代表全部处置范围。</p>
    <strong>原项目会话</strong>
    <SessionRows projectId={projectId} runtime={runtime} workspaceId={workspaceId} />
    {children.rows.length > 0 ? <><strong>子项目会话</strong>
      {children.rows.map(row => <ChildSessions key={row.project_id} project={row} runtime={runtime} workspaceId={workspaceId} />)}
    </> : !children.loading && !children.failed && children.more === undefined ? <p>没有可查看的子项目。</p> : null}
    <ScopePageActions page={children} nextLabel="继续查找子项目" loadingLabel="正在读取子项目" />
  </div>;
}

export function ProjectPluginSessionScope({ projectId, runtime, workspaceId }: Readonly<{
  projectId: string; runtime: ScopeRuntime; workspaceId: string | null;
}>) {
  const [open, setOpen] = useState(false);
  return <details onToggle={event => setOpen(event.currentTarget.open)}>
    <summary>查看会话范围</summary>
    {open ? <ProjectSessionGroups projectId={projectId} runtime={runtime} workspaceId={workspaceId} /> : null}
  </details>;
}
