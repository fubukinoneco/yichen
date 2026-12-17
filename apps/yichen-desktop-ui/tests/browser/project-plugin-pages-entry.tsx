import { useState } from "react";
import { createRoot } from "react-dom/client";
import { ComponentProjectManagement } from "../../src/components/component-project-management.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../../src/modules/conversation/interactive-workbench.js";
import { createProjectPluginRuntime } from "../../src/platform/interactive-project-plugin-runtime.js";
import type { InteractiveConversationRuntime, InteractiveProject, InteractiveSession } from "../../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../../src/platform/ipc-client.js";
import type { ProjectPage, ProjectPageDraft, ProjectPageSurfaceState } from "../../src/platform/project-plugin-pages-runtime.js";
import "../../src/components/component-activation-settings.css";
import "../../src/modules/conversation/interactive-conversation.css";

const projectId = "a".repeat(32), pluginId = "b".repeat(32), childId = "c".repeat(32);
const revision = (number: number) => number.toString(16).padStart(64, "0");
const binding = { plugin_id: pluginId, state: "prepared", name: "作品策划", purpose: "管理作品与策展任务。",
  directory_access: {}, grants_complete: false } as const;
const project: InteractiveProject = { project_id: projectId, parent_project_id: null, title: "样例作品项目", revision: 1,
  created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: true, project_plugin: binding,
  directories: [{ grant_ref: "9".repeat(32), display_path: "I:\\样例工作区\\项目源素材" }],
  capabilities: { create_session: true, create_project: true, rename: true, delete: false, set_directories: true,
    inspect_project_plugin: true, manage_project_plugin: true } };
const child: InteractiveProject = { project_id: childId, parent_project_id: projectId, title: "样例子项目", revision: 1,
  created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: false,
  capabilities: { create_session: true, create_project: false, rename: true, delete: true } };
const childSession: InteractiveSession = { session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: "e".repeat(32) },
  target: { kind: "workbench" }, project_id: childId, title: "样例子项目会话", state: "open", logical_project: false,
  owner_epoch: 0, permission_mode: "user_approval", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true } };
const makePage = (page_id: string, title: string, pin: number, entry = "index.html", assets: readonly string[] = []) =>
  ({ page_id, title, revision: revision(pin), entry, assets });
let pages: ProjectPage[] = [makePage("gallery", "作品目录", 4), makePage("desk", "活动展台与工作清单", 5)];
let sequence = 6;
const draftId = "f".repeat(32), previewRef = "d".repeat(32);
let draft: ProjectPageDraft | null = null;
let loseRemove = false;
let allowDisposition = true, showDeleteReceipt = false;
let deleteRequest: Record<string, unknown> | null = null;
let currentSession: string;
const subscribers = new Set<(state: ProjectPageSurfaceState) => void>();
const evidence = { opens: [] as string[], closes: [] as string[], layouts: [] as { session: string; width: number; height: number;
  visible: boolean; visibleHeight: number }[],
  operations: [] as string[], dispositionRequests: [] as Record<string, unknown>[], receiptReads: [] as Record<string, unknown>[],
  sessionReads: [] as string[] };
const list = () => ({ project_id: projectId, project_revision: 1, plugin_id: pluginId, pages_revision: revision(sequence), pages });
const base = createProjectPluginRuntime(async (_command, operation, raw) => {
  const request = raw as Record<string, unknown>;
  const action = operation.split(".").at(-1);
  if (action === "view") return { project_id: projectId, revision: 1, binding };
  if (action === "delete" || action === "release") {
    evidence.dispositionRequests.push({ action, request });
    if (!allowDisposition) throw new DesktopRuntimeError("conversation.framework.project_plugin_management_denied", "");
    if (action !== "delete" || request.confirm_internal_only !== true || request.plugin_id !== pluginId || request.expected_revision !== 1) {
      throw new Error("Unexpected disposition request");
    }
    deleteRequest = request;
    throw new DesktopRuntimeError("conversation.framework.project_plugin_result_unknown", "");
  }
  if (action === "receipt") {
    evidence.receiptReads.push(request);
    return showDeleteReceipt && deleteRequest !== null ? { status: "committed", project_id: projectId, plugin_id: pluginId,
      committed_revision: 2, mutation_id: deleteRequest.mutation_id } : { status: "unknown" };
  }
  if (action === undefined) throw new Error("Unexpected operation");
  evidence.operations.push(action);
  if (action === "list") return list();
  if (request.pages_revision !== revision(sequence)) throw new Error("Wrong order CAS");
  if (action === "preview") {
    draft = { page_id: request.page_id as string | null, title: String(request.title), entry: String(request.entry),
      assets: request.assets as string[] };
    return { status: "preview", preview_ref: previewRef, page_id: draft.page_id ?? draftId, title: draft.title, entry: draft.entry,
      files: [draft.entry, ...draft.assets].map(path => ({ path, size_bytes: 78, sha256: revision(7) })) };
  }
  if (action === "commit" && draft !== null && request.preview_ref === previewRef) {
    const row = makePage(draft.page_id ?? draftId, draft.title, ++sequence, draft.entry, draft.assets);
    pages = draft.page_id === null ? [...pages, row] : pages.map(page => page.page_id === row.page_id ? row : page);
    draft = null;
    return list();
  }
  if (action === "reorder") {
    const order = request.order as string[];
    pages = order.map(id => pages.find(page => page.page_id === id)!); sequence += 1;
    return list();
  }
  if (action === "remove") {
    pages = pages.filter(page => page.page_id !== request.page_id); sequence += 1;
    if (loseRemove) { loseRemove = false; throw new Error("fixture dropped reply after apply"); }
    return list();
  }
  throw new Error(`Unexpected operation ${operation}`);
});

const runtime: typeof base = { ...base, pages: { ...base.pages!,
  async open(_scope, page, session) {
    currentSession = session; evidence.opens.push(page.page_id);
    if (page.local_view === "project-media.v1" && evidence.opens.filter(id => id === "photos").length === 1)
      throw new DesktopRuntimeError("conversation.framework.project_media_unavailable", "");
    return { session, state: page.page_id === "desk" ? "failed" : "ready" };
  },
  async subscribe(listener) { subscribers.add(listener); return () => { subscribers.delete(listener); }; },
  async layout(session, bounds, visible, regions) {
    evidence.layouts.push({ session, width: bounds.width, height: bounds.height, visible: visible && regions.length > 0,
      visibleHeight: Math.max(0, ...regions.map(region => region.height)) });
  },
  async close(session) { evidence.closes.push(session); },
  async focus() {},
} };
const unavailable = async () => { throw new Error("Not in the isolated page fixture"); };
const conversation: InteractiveConversationRuntime = { projectPlugins: runtime,
  async listProjects() { return { projects: deleteRequest === null ? [project, child] : [], nextCursor: null }; },
  async listSessions(_cursor, scope) {
    if (scope) evidence.sessionReads.push(scope);
    return { sessions: deleteRequest === null && (scope === childId || scope == null) ? [childSession] : [], nextCursor: null };
  },
  selectProjectDirectory: unavailable, mutateProject: unavailable, mutateSession: unavailable, resolveApproval: unavailable,
  readAgents: unavailable, modelOptions: unavailable, turn: unavailable, readEvents: unavailable };

function Fixture() {
  useApplicationStyleSheet();
  const [host, setHost] = useState("workbench");
  const workbench = host === "workbench";
  Object.assign(window, { pagesFixture: { evidence, remount: setHost, loseRemoveReply: () => { loseRemove = true; },
    galleryFirst() {
      pages.unshift({ ...makePage("photos", "图库管理", ++sequence, "project-media-v1.html"), local_view: "project-media.v1" });
    },
    setDispositionAllowed: (value: boolean) => { allowDisposition = value; },
    revealDeleteReceipt: () => { showDeleteReceipt = true; },
    revoke() { for (const listener of subscribers) listener({ session: currentSession, state: "failed" }); } } });
  return <main className="ui-next desktop-system" data-host={host} data-ui-scale="1"
    data-native-surface-blocked={workbench} data-workbench-native-surface-blocked={false}>
    <InteractiveConversationProvider active={workbench} workspaceId="fixture" presentationOwnerId="tester" runtime={conversation} scheduleRuntime={undefined}>
      {workbench ? <><aside className="fixture-sidebar"><InteractiveWorkbenchSidebar /></aside><InteractiveWorkbenchPage localAvailable /></> :
        <div className="fixture-content full-page-content">
          <ComponentProjectManagement runtime={conversation} workspaceId="fixture" onCatalogChanged={async () => {}} onOpenWorkbench={() => setHost("workbench")} />
        </div>}
    </InteractiveConversationProvider>
  </main>;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
