import type {
  ExternalIndexV2Entry, ExternalIndexV2ModuleDescriptor, ResourceManagerResourceInfo,
} from "../../../../.tmp/yichen-contracts/index.js";
import { LocalResourceCatalogStore } from "../components/resources/local-resource-catalog-store.js";
import { resourceKey, type PlaylistEntry, type ResourceRef } from "../modules/multimedia/contracts.js";
import type { ResourceCatalogDirectory, ResourceCatalogView } from "../modules/multimedia/ui/types.js";
import { externalCoverAssetUrl } from "./external-cover-assets.js";
import { mediaResourceRef } from "./multimedia-resource-use.js";
import { resourceManagerRuntime, type ResourceManagerRuntimePort } from "./resource-manager-runtime.js";

export const MULTIMEDIA_CATALOG_PAGE_SIZE = 100;
const CLOSED_VIEW: ResourceCatalogView = Object.freeze({
  entries: Object.freeze([]), loading: false, message: null, error: "资源目录所属工作区已切换",
});

function displayText(value: string | null | undefined, fallback: string, maximum = 300): string {
  return (value?.trim() || fallback).slice(0, maximum);
}

function positiveSafeId(value: number): boolean { return Number.isSafeInteger(value) && value > 0; }

function localEntries(resources: ReadonlyArray<ResourceManagerResourceInfo>): { entries: PlaylistEntry[]; skippedIds: number } {
  const entries: PlaylistEntry[] = [];
  let skippedIds = 0;
  for (const resource of resources) {
    if (!positiveSafeId(resource.resource_id)) { skippedIds += 1; continue; }
    for (const item of resource.items) {
      // Only the formal item classification selects the default music catalog.
      // Explicit use of other media still goes through the existing use pipeline.
      if (item.boundary_kind === "directory" || item.llm_semantics.category !== "resource.music") continue;
      const ref = mediaResourceRef({ kind: "local", resource_id: resource.resource_id, item_id: item.item_id });
      const title = resource.user_metadata_by_item_id[item.item_id]?.display_name
        ?? item.llm_semantics.name ?? item.source_labels[0]
        ?? resource.item_summary.find(summary => summary.item_id === item.item_id)?.name;
      const missing = resource.source_issue === "credential_missing" || resource.source_issue === "container_missing";
      const unavailable = resource.source_issue !== null || resource.status === 6;
      entries.push(Object.freeze({ id: resourceKey(ref), ref: Object.freeze(ref),
        title: displayText(title, "未命名媒体"), subtitle: `音乐 · ${resource.package_name}`,
        resourceRevision: String(resource.record_revision),
        availability: missing ? "invalid" : unavailable ? "unavailable" : "unchecked",
        ...(unavailable ? { message: missing ? "来源文件缺失" : "资源来源暂不可用" } : {}),
      }));
    }
  }
  return { entries, skippedIds };
}

function externalEntry(entry: ExternalIndexV2Entry, module: ExternalIndexV2ModuleDescriptor): PlaylistEntry | null {
  // Standalone imports also use package role; only package kind denotes a container.
  if (entry.resource_kind === "package" ||
    (entry.usage_pipeline !== "audio" && entry.usage_pipeline !== "video")) return null;
  const ref = mediaResourceRef({ kind: "external", module_id: entry.module_id, module_resource_id: entry.module_resource_id });
  const provider = module.channels.find(channel => channel.channel_id === entry.remote_provider)?.display_name ?? module.display_name;
  const cover = externalCoverAssetUrl(entry.cover_ref);
  return Object.freeze({ id: resourceKey(ref), ref: Object.freeze(ref),
    title: displayText(entry.user_display_name ?? entry.mechanical_name, "未命名媒体"),
    subtitle: displayText(entry.effective_content.author, provider),
    resourceRevision: String(entry.row_revision), availability: "unchecked", ...(cover === null ? {} : { cover }),
  });
}

function externalDirectory(entry: ExternalIndexV2Entry, module: ExternalIndexV2ModuleDescriptor): ResourceCatalogDirectory | null {
  if (entry.role !== "package" || entry.resource_kind !== "package" || entry.usage_pipeline !== null ||
    entry.parent_module_resource_id !== null) return null;
  const cover = externalCoverAssetUrl(entry.cover_ref);
  const provider = module.channels.find(channel => channel.channel_id === entry.remote_provider)?.display_name ?? module.display_name;
  return Object.freeze({ id: JSON.stringify(["external-package", entry.module_id, entry.module_resource_id]),
    title: displayText(entry.user_display_name ?? entry.mechanical_name, "未命名资源包"),
    subtitle: displayText(entry.effective_content.author, provider), ...(cover === null ? {} : { cover }),
  });
}

/** One identity-owned, read-only catalog projection shared by its media views. */
export function createMultimediaResourceCatalog(options: {
  personId: string;
  workspaceId: string;
  isCurrent(): boolean;
  runtime?: ResourceManagerRuntimePort;
}) {
  if (!options.personId.trim() || !options.workspaceId.trim()) throw new Error("multimedia.catalog_owner_required");
  const runtime = options.runtime ?? resourceManagerRuntime;
  // Never reuse an unscoped/default store or carry its cache across logins.
  const local = new LocalResourceCatalogStore(runtime);
  const listeners = new Set<() => void>();
  let disposed = false, consumers = 0, revision = 0;
  let source: "local" | "external" = "local";
  let query = "", moduleId: string | null = null, providerId: string | null = null;
  let pageIndex = 0, hasNext = false, totalCount: number | null = null;
  let cursors: Array<number | null> = [null], nextCursor: number | null = null;
  let parent: { directory: ResourceCatalogDirectory; resourceId: number;
    root: { query: string; pageIndex: number; cursors: Array<number | null>; totalCount: number | null } } | null = null;
  let localRows: PlaylistEntry[] | null = null, localDirty = true, localMessage: string | null = null;
  let modules: ExternalIndexV2ModuleDescriptor[] | null = null;
  let modulesPending: Promise<ExternalIndexV2ModuleDescriptor[]> | null = null;
  let entries: ReadonlyArray<PlaylistEntry> = Object.freeze([]);
  let directories: ReadonlyArray<ResourceCatalogDirectory> = Object.freeze([]);
  let directoryIds = new Map<string, number>();
  let loading = false, error: string | null = null, message: string | null = null;
  let loadedKey: string | null = null;
  let active: { key: string; revision: number; promise: Promise<void> } | null = null;
  let cached: ResourceCatalogView;

  const live = () => { try { return !disposed && options.isCurrent(); } catch { return false; } };
  const navigationKey = () => JSON.stringify([source, query, moduleId, providerId, parent?.resourceId ?? null, pageIndex, cursors[pageIndex] ?? null]);
  function publish() {
    if (!live()) return;
    const selected = modules?.find(module => module.module_id === moduleId);
    cached = Object.freeze({ entries, directories, loading, error, message, reload, activate,
      ...(source === "external" ? { navigation: Object.freeze({ rootLabel: selected?.display_name ?? "外部目录",
        parent: parent?.directory ?? null, enter, back }) } : {}),
      filters: Object.freeze({ source, query, moduleId, providerId,
        modules: Object.freeze((modules ?? []).map(module => Object.freeze({ id: module.module_id, label: module.display_name }))),
        providers: Object.freeze((selected?.channels ?? []).map(channel => Object.freeze({ id: channel.channel_id, label: channel.display_name }))),
        selectSource, selectModule, selectProvider, search,
      }),
      pagination: Object.freeze({ page: pageIndex + 1, totalCount, hasPrevious: pageIndex > 0, hasNext, previous, next }),
    });
    for (const listener of listeners) { try { listener(); } catch { /* Isolate views. */ } }
  }

  function projectLocal() {
    const search = query.toLocaleLowerCase();
    const matching = (localRows ?? []).filter(entry => `${entry.title} ${entry.subtitle ?? ""}`.toLocaleLowerCase().includes(search));
    totalCount = matching.length;
    pageIndex = Math.min(pageIndex, Math.max(0, Math.ceil(matching.length / MULTIMEDIA_CATALOG_PAGE_SIZE) - 1));
    const start = pageIndex * MULTIMEDIA_CATALOG_PAGE_SIZE;
    entries = Object.freeze(matching.slice(start, start + MULTIMEDIA_CATALOG_PAGE_SIZE));
    hasNext = start + MULTIMEDIA_CATALOG_PAGE_SIZE < matching.length;
    message = localMessage;
  }

  async function loadModules(): Promise<ExternalIndexV2ModuleDescriptor[]> {
    if (modules !== null) return modules;
    if (modulesPending !== null) return modulesPending;
    const pending = runtime.externalV2Catalog().then(result => result.modules.filter(module =>
      module.resource_kinds.some(kind => kind.usage_pipeline === "audio" || kind.usage_pipeline === "video")));
    modulesPending = pending;
    try {
      const result = await pending;
      if (live()) modules = result;
      return result;
    } finally { if (modulesPending === pending) modulesPending = null; }
  }

  function loadSelected(force = false): Promise<void> {
    if (!live()) return Promise.resolve();
    const key = navigationKey();
    if (active?.key === key && active.revision === revision) return active.promise;
    if (!force && loadedKey === key) return Promise.resolve();
    const requestRevision = ++revision;
    const requested = { source, query, moduleId, providerId, parentId: parent?.resourceId ?? null, cursor: cursors[pageIndex] ?? null };
    const pending = Promise.resolve().then(async () => {
      try {
        if (requested.source === "local") {
          if (localRows === null || localDirty || force) {
            const result = local.getSnapshot().catalog === null ? await local.load() : await local.refresh();
            if (!live() || revision !== requestRevision) return;
            const projected = localEntries(result.resources);
            localRows = projected.entries;
            localMessage = [result.credentialReadPending ? "部分资源凭证待读取" : null,
              projected.skippedIds > 0 ? `${projected.skippedIds} 条资源编号暂不可用` : null].filter(Boolean).join("；") || null;
            localDirty = false;
          }
          if (!live() || revision !== requestRevision) return;
          projectLocal();
        } else {
          const available = await loadModules();
          if (!live() || revision !== requestRevision) return;
          const selected = available.find(module => module.module_id === requested.moduleId) ?? (requested.moduleId === null ? available[0] : undefined);
          if (selected === undefined) {
            if (requested.moduleId !== null) throw new Error("multimedia.catalog_module_unavailable");
            entries = Object.freeze([]); directories = Object.freeze([]); directoryIds.clear();
            hasNext = false; nextCursor = null; totalCount = 0;
            message = "暂无外部媒体目录";
          } else {
            moduleId = selected.module_id;
            const result = await runtime.externalV2List({ module_id: selected.module_id,
              remote_provider: requested.providerId, parent_module_resource_id: requested.parentId,
              after_module_resource_id: requested.cursor, query: requested.query || null,
              include_total: requested.cursor === null, limit: MULTIMEDIA_CATALOG_PAGE_SIZE });
            if (!live() || revision !== requestRevision) return;
            if (result.entries.length > MULTIMEDIA_CATALOG_PAGE_SIZE) throw new Error("multimedia.catalog_page_limit");
            let previousId = requested.cursor ?? 0;
            for (const entry of result.entries) {
              if (entry.module_id !== selected.module_id || !positiveSafeId(entry.module_resource_id) ||
                entry.module_resource_id <= previousId ||
                entry.parent_module_resource_id !== requested.parentId ||
                (requested.providerId !== null && entry.remote_provider !== requested.providerId)) {
                throw new Error("multimedia.catalog_page_invalid");
              }
              previousId = entry.module_resource_id;
            }
            if (result.has_more && (result.next_after_module_resource_id === null ||
              !positiveSafeId(result.next_after_module_resource_id) || result.next_after_module_resource_id <= (requested.cursor ?? 0) ||
              result.next_after_module_resource_id < previousId)) throw new Error("multimedia.catalog_cursor_invalid");
            entries = Object.freeze(result.entries.map(entry => externalEntry(entry, selected)).filter((entry): entry is PlaylistEntry => entry !== null));
            const folders: ResourceCatalogDirectory[] = [], ids = new Map<string, number>();
            for (const entry of result.entries) {
              const directory = externalDirectory(entry, selected);
              if (directory !== null) { folders.push(directory); ids.set(directory.id, entry.module_resource_id); }
            }
            directories = Object.freeze(folders); directoryIds = ids;
            hasNext = result.has_more; nextCursor = result.has_more ? result.next_after_module_resource_id : null;
            totalCount = result.total_count ?? totalCount;
            message = result.module_status.some(status => status.module_id === selected.module_id && (status.error_code || status.error_message))
              ? "部分外部目录来源暂不可用" : null;
          }
        }
        loadedKey = navigationKey(); loading = false; error = null; publish();
      } catch {
        if (!live() || revision !== requestRevision) return;
        loading = false; hasNext = false;
        error = requested.source === "local" ? "本地媒体目录未能读取，请重试" : "外部媒体目录未能读取，请重试";
        publish();
      } finally { if (active?.promise === pending) active = null; }
    });
    active = { key, revision: requestRevision, promise: pending };
    loading = true; error = null; publish();
    return pending;
  }

  function resetPage(restore?: { pageIndex: number; cursors: Array<number | null>; totalCount: number | null }) {
    revision += 1; pageIndex = restore?.pageIndex ?? 0; cursors = restore?.cursors ?? [null]; nextCursor = null;
    totalCount = restore?.totalCount ?? null; hasNext = false; entries = Object.freeze([]); loadedKey = null; error = null; message = null;
    directories = Object.freeze([]); directoryIds.clear();
    publish();
  }
  function changed() { return consumers > 0 ? loadSelected() : Promise.resolve(); }
  function selectSource(nextSource: "local" | "external") {
    if (!live() || nextSource === source) return Promise.resolve();
    if (nextSource !== "local" && nextSource !== "external") throw new Error("multimedia.catalog_source_invalid");
    source = nextSource; parent = null; resetPage(); return changed();
  }
  function selectModule(id: string) {
    if (!live() || id === moduleId) return Promise.resolve();
    if (!modules?.some(module => module.module_id === id)) throw new Error("multimedia.catalog_module_invalid");
    moduleId = id; providerId = null; parent = null; resetPage(); return changed();
  }
  function selectProvider(id: string | null) {
    if (!live() || id === providerId) return Promise.resolve();
    if (id !== null && !modules?.find(module => module.module_id === moduleId)?.channels.some(channel => channel.channel_id === id)) {
      throw new Error("multimedia.catalog_provider_invalid");
    }
    providerId = id; parent = null; resetPage(); return changed();
  }
  function search(nextQuery: string) {
    if (!live()) return Promise.resolve();
    if (typeof nextQuery !== "string" || nextQuery.length > 256) throw new Error("multimedia.catalog_query_invalid");
    const normalized = nextQuery.trim();
    if (normalized === query) return Promise.resolve();
    query = normalized; resetPage(); return changed();
  }
  function enter(id: string) {
    if (!live() || source !== "external" || loading) return Promise.resolve();
    const directory = directories.find(row => row.id === id), resourceId = directoryIds.get(id);
    if (parent !== null || directory === undefined || resourceId === undefined) throw new Error("multimedia.catalog_directory_invalid");
    parent = { directory, resourceId, root: { query, pageIndex, cursors: [...cursors], totalCount } };
    query = ""; resetPage(); return changed();
  }
  function back() {
    if (!live() || parent === null) return Promise.resolve();
    const root = parent.root;
    parent = null; query = root.query; resetPage(root); return changed();
  }
  function previous() {
    if (!live() || loading || pageIndex === 0) return Promise.resolve();
    pageIndex -= 1; entries = Object.freeze([]); directories = Object.freeze([]); directoryIds.clear();
    hasNext = false; message = null; loadedKey = null; return loadSelected();
  }
  function next() {
    if (!live() || loading || !hasNext) return Promise.resolve();
    if (source === "external") {
      if (nextCursor === null) return Promise.resolve();
      cursors = [...cursors.slice(0, pageIndex + 1), nextCursor];
    }
    pageIndex += 1; entries = Object.freeze([]); directories = Object.freeze([]); directoryIds.clear();
    hasNext = false; message = null; loadedKey = null; return loadSelected();
  }
  function reload() {
    if (!live()) return Promise.resolve();
    resetPage(); localDirty = true; return loadSelected(true);
  }
  function activate() {
    if (!live()) return () => undefined;
    consumers += 1;
    if (consumers === 1) { loadedKey = null; void loadSelected(); }
    let attached = true;
    return () => {
      if (!attached) return;
      attached = false; consumers = Math.max(0, consumers - 1);
      if (consumers === 0) localDirty = true;
    };
  }
  cached = Object.freeze({ entries, loading: false, message: null, reload, activate });
  publish();
  return Object.freeze({
    async lookupLocal(ref: ResourceRef) {
      if (!live() || ref.kind !== "local") throw new Error("multimedia.resource_detail_unavailable");
      const result = await local.load();
      if (!live()) throw new Error("multimedia.owner_changed");
      const matches = result.resources.filter(resource => String(resource.resource_id) === ref.resourceId &&
        resource.items.some(item => item.item_id === ref.itemId));
      if (matches.length !== 1) throw new Error("multimedia.resource_detail_unavailable");
      return matches[0]!;
    },
    getSnapshot: () => live() ? cached : CLOSED_VIEW,
    subscribe(listener: () => void) {
      if (disposed) return () => undefined;
      listeners.add(listener); return () => { listeners.delete(listener); };
    },
    dispose() {
      if (disposed) return;
      disposed = true; revision += 1; consumers = 0; listeners.clear();
      entries = Object.freeze([]); directories = Object.freeze([]); directoryIds.clear(); parent = null;
      localRows = null; modules = null; cached = CLOSED_VIEW;
    },
  });
}

export type MultimediaResourceCatalog = ReturnType<typeof createMultimediaResourceCatalog>;
