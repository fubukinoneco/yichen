import { invoke as invokeNative } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { BrowserSurfaceBounds, BrowserSurfaceRegion } from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "./ipc-client.js";

export type ProjectPageScope = Readonly<{ project_id: string; plugin_id: string; expected_revision: number }>;
export type ProjectPage = Readonly<{ page_id: string; title: string; revision: string; entry: string; assets: readonly string[];
  local_view?: "project-media.v1" }>;
export type ProjectPagesView = Readonly<{ pagesRevision: string; pages: readonly ProjectPage[] }>;
export type ProjectPageDraft = Readonly<{ page_id: string | null; title: string; entry: string; assets: readonly string[] }>;
export type ProjectPagePreview = Readonly<{ preview_ref: string; page_id: string; title: string; entry: string;
  files: readonly Readonly<{ path: string; sha256: string; size_bytes: number }>[] }>;
export type ProjectPageSurfaceState = Readonly<{ session: string; state: "loading" | "ready" | "failed" }>;
type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;

const row = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
const pin = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const id = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{32}$/u.test(value);
const pageId = (value: unknown): value is string => typeof value === "string" && /^[a-z0-9][a-z0-9_-]{0,47}$/u.test(value) &&
  value !== "default-settings";
const title = (value: unknown): value is string => typeof value === "string" && Array.from(value).length <= 80 &&
  value.trim() === value && value.length > 0 && value.normalize("NFKC") !== "默认设置页" && !/\p{C}/u.test(value);
const path = (value: unknown): value is string => typeof value === "string" && value.length <= 160 &&
  value.split("/").length <= 6 && value.split("/").every((part) => /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,62}$/u.test(part) && !part.endsWith("."));

function unconfirmed(): never { throw new DesktopRuntimeError("conversation.framework.project_plugin_page_result_unknown", ""); }

function readList(value: unknown, scope: ProjectPageScope): ProjectPagesView {
  if (!row(value) || value.project_id !== scope.project_id || value.plugin_id !== scope.plugin_id ||
    value.project_revision !== scope.expected_revision || !pin(value.pages_revision) || !Array.isArray(value.pages) ||
    value.pages.length > 8) return unconfirmed();
  const pages = value.pages.map((item: unknown): ProjectPage => {
    if (!row(item) || !pageId(item.page_id) || !title(item.title) || !pin(item.revision) || !path(item.entry) ||
      !Array.isArray(item.assets) || item.assets.length > 23 || !item.assets.every(path)) return unconfirmed();
    if (item.local_view !== undefined && item.local_view !== "project-media.v1") return unconfirmed();
    return { page_id: item.page_id, title: item.title, revision: item.revision, entry: item.entry, assets: item.assets,
      ...(item.local_view === undefined ? {} : { local_view: item.local_view }) };
  });
  if (new Set(pages.map(page => page.page_id)).size !== pages.length) return unconfirmed();
  return { pagesRevision: value.pages_revision, pages };
}

function readPreview(value: unknown, draft: ProjectPageDraft): ProjectPagePreview | null {
  if (row(value) && value.status === "cancelled") return null;
  if (!row(value) || value.status !== "preview" || !id(value.preview_ref) || !pageId(value.page_id) ||
    draft.page_id !== null && value.page_id !== draft.page_id || value.title !== draft.title || value.entry !== draft.entry ||
    !Array.isArray(value.files) || value.files.length !== draft.assets.length + 1) return unconfirmed();
  const paths = [draft.entry, ...draft.assets];
  const files = value.files.map((file: unknown, i) => {
    if (!row(file) || !path(file.path) || file.path !== paths[i] || !pin(file.sha256) ||
      typeof file.size_bytes !== "number" || !Number.isSafeInteger(file.size_bytes) || file.size_bytes < 0 || file.size_bytes > 1024 * 1024)
      return unconfirmed();
    return { path: file.path, sha256: file.sha256, size_bytes: file.size_bytes };
  });
  return { preview_ref: value.preview_ref, page_id: value.page_id, title: draft.title, entry: draft.entry, files };
}

function surfaceState(value: unknown): ProjectPageSurfaceState | null {
  if (!row(value) || !id(value.session) || (value.state !== "loading" && value.state !== "ready" && value.state !== "failed")) return null;
  return { session: value.session, state: value.state };
}

export type ProjectPluginPagesRuntime = ReturnType<typeof createProjectPluginPagesRuntime>;

export function createProjectPluginPagesRuntime(invoke: Invoke) {
  const call = (action: string, request: object) => invoke(`conversation_framework_project_plugin_pages_${action}`,
    `conversation.framework.project.plugin.pages.${action}`, request);
  const mutate = async (action: string, scope: ProjectPageScope, pagesRevision: string, request: object) =>
    readList(await call(action, { ...scope, pages_revision: pagesRevision, ...request }), scope);
  return {
    async list(scope: ProjectPageScope) { return readList(await call("list", scope), scope); },
    async preview(scope: ProjectPageScope, pagesRevision: string, draft: ProjectPageDraft) {
      return readPreview(await call("preview", { ...scope, ...draft, pages_revision: pagesRevision }), draft);
    },
    commit: (scope: ProjectPageScope, pagesRevision: string, previewRef: string) => mutate("commit", scope, pagesRevision, { preview_ref: previewRef }),
    reorder: (scope: ProjectPageScope, pagesRevision: string, order: readonly string[]) => mutate("reorder", scope, pagesRevision, { order }),
    remove: (scope: ProjectPageScope, pagesRevision: string, pageId: string) => mutate("remove", scope, pagesRevision, { page_id: pageId }),
    async open(scope: ProjectPageScope, page: ProjectPage, session: string) {
      const value = surfaceState(await invokeNative("conversation_project_page_open", { request: { ...scope,
        page_id: page.page_id, page_revision: page.revision, session,
        ...(page.local_view === undefined ? {} : { local_view: page.local_view }) } }));
      if (value === null || value.session !== session) return unconfirmed();
      return value;
    },
    subscribe(listener: (state: ProjectPageSurfaceState) => void) {
      return listen("conversation-project-page-surface", event => {
        const state = surfaceState(event.payload);
        if (state !== null) listener(state);
      });
    },
    layout(session: string, bounds: BrowserSurfaceBounds, visible: boolean, visibleRegions: readonly BrowserSurfaceRegion[]) {
      return invokeNative<void>("conversation_project_page_layout", { request: { session, bounds, visible, visible_regions: visibleRegions } });
    },
    close: (session: string) => invokeNative<void>("conversation_project_page_close", { session }),
    focus: (session: string) => invokeNative<void>("conversation_project_page_focus", { session }),
  };
}
