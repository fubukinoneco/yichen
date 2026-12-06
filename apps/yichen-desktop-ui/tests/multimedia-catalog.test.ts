import assert from "node:assert/strict";
import test from "node:test";
import type {
  ExternalIndexV2Entry, ExternalIndexV2ListRequest, ExternalIndexV2ListResult,
  ExternalIndexV2ModuleDescriptor, ResourceManagerCatalogLoadResult, ResourceManagerResourceInfo,
} from "../../../.tmp/yichen-contracts/index.js";
import { createMultimediaResourceCatalog, MULTIMEDIA_CATALOG_PAGE_SIZE } from "../src/platform/multimedia-resource-catalog.js";
import type { ResourceManagerRuntimePort } from "../src/platform/resource-manager-runtime.js";

const flush = () => new Promise<void>(resolve => setImmediate(resolve));
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(yes => { resolve = yes; });
  return { promise, resolve };
}
function localResult(count = 0): ResourceManagerCatalogLoadResult {
  const items = Array.from({ length: count }, (_, index) => ({
    item_id: `track-${index}`, boundary_kind: "single_file", source_labels: [`track-${index}.mp3`],
    llm_semantics: { name: `Track ${index}`, category: "resource.music" },
  }));
  // Only the documented catalog projection fields are used by this adapter.
  const resource = {
    entry_id: "package-1", resource_id: 1, record_revision: 1, credential_revision: 1,
    item_count: count, package_name: "Indexed package", source_issue: null, status: 2,
    absolute_folder_path: "C:\\private-owner-path", credential_absolute_path: "C:\\private-owner-path\\resource.ycr",
    items: [...items, { item_id: "directory", boundary_kind: "directory", source_labels: ["folder.mp3"], llm_semantics: {} }],
    item_summary: [], user_metadata_by_item_id: {},
    icon_descriptors_by_item_id: Object.fromEntries([...items.map(item => [item.item_id,
      { fallback_kind: "music", has_custom_icon: false, presentation_revision: 1 }]),
      ["directory", { fallback_kind: "music", has_custom_icon: false, presentation_revision: 1 }]]),
  } as unknown as ResourceManagerResourceInfo;
  return { scope: { scan_scope_id: "scope-1", root_display_name: "Catalog", generation: 1, activated_at_unix_ms: 1 },
    resources: count === 0 ? [] : [resource], credential_read_pending: false,
    loaded_at_unix_ms: 2, database_published_at_unix_ms: null };
}
const moduleDescriptor: ExternalIndexV2ModuleDescriptor = {
  module_id: "netmusic", display_name: "Network music", channels: [{ channel_id: "qq", display_name: "QQ" }],
  resource_kinds: [{ resource_kind: "song", display_name: "Song", usage_pipeline: "audio" }], source_fields: [],
};
function externalEntry(id: number, pipeline: "audio" | "video" | "web" = "audio", title = `External ${id}`): ExternalIndexV2Entry {
  return { module_id: "netmusic", module_resource_id: id, role: "item", resource_kind: "song", remote_provider: "qq",
    remote_id: String(id), canonical_url: "https://private.invalid/canonical", user_display_name: null,
    mechanical_name: title, source_fields: { secret_source_url: "https://private.invalid/source-token" },
    source_content: { author: null, description: null }, user_content: { author: null, description: null, comments: null },
    effective_content: { author: "Artist", description: null, comments: null }, content_is_preview: true,
    cover_ref: `qq:${"a".repeat(64)}`, usage_pipeline: pipeline, parent_module_resource_id: null, remote_status: "ready",
    row_revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, knowledge_indexed: false };
}
function externalPackage(id: number, title = `Package ${id}`): ExternalIndexV2Entry {
  return { ...externalEntry(id, "audio", title), role: "package", resource_kind: "package", usage_pipeline: null };
}
function externalChild(id: number, parent: number, pipeline: "audio" | "video" | "web" = "audio", title?: string): ExternalIndexV2Entry {
  return { ...externalEntry(id, pipeline, title), parent_module_resource_id: parent };
}
function externalPage(entries: ExternalIndexV2Entry[], hasMore = false, cursor: number | null = null): ExternalIndexV2ListResult {
  return { entries, has_more: hasMore, next_after_module_resource_id: cursor, total_count: null,
    source_updated_at_unix_ms: null, module_status: [] };
}
function runtime(overrides: Partial<Pick<ResourceManagerRuntimePort, "load" | "externalV2Catalog" | "externalV2List">> = {}): ResourceManagerRuntimePort {
  return { load: async () => localResult(), externalV2Catalog: async () => ({ modules: [moduleDescriptor] }),
    externalV2List: async () => externalPage([]), ...overrides } as ResourceManagerRuntimePort;
}
const options = (port: ResourceManagerRuntimePort) => ({ personId: "person-1", workspaceId: "workspace-1", isCurrent: () => true, runtime: port });

test("default music candidates come from formal item classification, never icons, names or package category", async () => {
  const result = localResult(3), resource = result.resources[0]!;
  resource.items[0]!.llm_semantics.category = null;
  resource.items[1]!.llm_semantics.category = "resource.video";
  resource.icon_descriptors_by_item_id["track-2"]!.fallback_kind = "file" as never;
  resource.items.push({ ...resource.items[2]!, item_id: "music-directory", boundary_kind: "directory" });
  const catalog = createMultimediaResourceCatalog(options(runtime({ load: async () => result })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  assert.deepEqual(catalog.getSnapshot().entries.map(entry => entry.title), ["Track 2"]);
  assert.equal((await catalog.lookupLocal({ kind: "local", resourceId: "1", itemId: "track-0" })).entry_id, "package-1", "explicit media details need not be default music candidates");
  detach(); catalog.dispose();
});

test("one owner catalog lazily coalesces five views and exposes only bounded local pages", async () => {
  const gate = deferred<ResourceManagerCatalogLoadResult>();
  let loads = 0;
  const catalog = createMultimediaResourceCatalog(options(runtime({ load: async () => { loads += 1; return loads === 1 ? gate.promise : localResult(); } })));
  assert.equal(loads, 0);
  assert.equal(catalog.getSnapshot(), catalog.getSnapshot());
  const detach = Array.from({ length: 5 }, () => catalog.getSnapshot().activate!());
  await flush();
  assert.equal(loads, 1);
  gate.resolve(localResult(260));
  await flush();
  assert.equal(catalog.getSnapshot().entries.length, MULTIMEDIA_CATALOG_PAGE_SIZE);
  assert.equal(catalog.getSnapshot().pagination?.totalCount, 260);
  assert.equal(catalog.getSnapshot().entries[0]!.ref.kind, "local");
  assert.equal(catalog.getSnapshot().entries[0]!.availability, "unchecked");
  assert.doesNotMatch(JSON.stringify(catalog.getSnapshot()), /private-owner-path|\.ycr/u);
  await catalog.getSnapshot().pagination!.next();
  assert.equal(catalog.getSnapshot().entries[0]!.title, "Track 100");
  await catalog.getSnapshot().pagination!.next();
  assert.equal(catalog.getSnapshot().entries.length, 60);
  assert.equal(catalog.getSnapshot().pagination?.hasNext, false);
  await catalog.getSnapshot().pagination!.previous();
  assert.equal(catalog.getSnapshot().entries.length, 100);
  await catalog.getSnapshot().filters!.search("Track 259");
  assert.equal(catalog.getSnapshot().entries.length, 1);
  assert.equal(catalog.getSnapshot().pagination?.page, 1);
  assert.equal(loads, 1, "local pagination and search reuse the accepted bounded projection");
  detach.forEach(dispose => dispose());
  const reattach = catalog.getSnapshot().activate!();
  await flush();
  assert.equal(loads, 2, "reopening after all views left revalidates once");
  reattach(); catalog.dispose();
});

test("external keyset pages retain empty-page continuation and use native module provider and query filters", async () => {
  const requests: ExternalIndexV2ListRequest[] = [];
  let catalogReads = 0;
  const catalog = createMultimediaResourceCatalog(options(runtime({
    externalV2Catalog: async () => { catalogReads += 1; return { modules: [moduleDescriptor,
      { ...moduleDescriptor, module_id: "web-only", resource_kinds: [{ resource_kind: "web", display_name: "Web", usage_pipeline: "web" }] }] }; },
    externalV2List: async request => {
      requests.push(request);
      if (request.remote_provider !== null || request.query !== null) return externalPage([externalEntry(20)]);
      if (request.after_module_resource_id === null) return externalPage([], true, 10);
      if (request.after_module_resource_id === 10) return externalPage([externalEntry(11, "web")], true, 11);
      return externalPage([externalEntry(12)]);
    },
  })));
  const detach = catalog.getSnapshot().activate!();
  await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  assert.equal(catalogReads, 1);
  assert.equal(catalog.getSnapshot().filters?.modules.length, 1);
  assert.equal(catalog.getSnapshot().entries.length, 0);
  assert.equal(catalog.getSnapshot().pagination?.hasNext, true, "quarantine-only raw pages remain traversable");
  assert.equal(requests.length, 1, "empty pages do not trigger hidden automatic scans");
  await catalog.getSnapshot().pagination!.next();
  assert.equal(catalog.getSnapshot().entries.length, 0);
  assert.equal(catalog.getSnapshot().pagination?.hasNext, true, "a page containing only non-media rows remains traversable");
  await catalog.getSnapshot().pagination!.next();
  assert.deepEqual(catalog.getSnapshot().entries[0]!.ref, { kind: "external", providerId: "netmusic", resourceId: "12" });
  assert.match(catalog.getSnapshot().entries[0]!.cover!, /yichen-cover/u);
  assert.doesNotMatch(JSON.stringify(catalog.getSnapshot()), /private\.invalid|source-token/u);
  assert.deepEqual(requests.slice(0, 3).map(request => request.after_module_resource_id), [null, 10, 11]);
  await catalog.getSnapshot().filters!.selectProvider("qq");
  await catalog.getSnapshot().filters!.search("Artist");
  assert.equal(requests.at(-1)!.query, "Artist");
  assert.equal(requests.at(-1)!.remote_provider, "qq");
  assert.ok(requests.every(request => request.module_id === "netmusic" && request.limit === 100 && request.parent_module_resource_id === null));
  assert.equal(requests[1]!.include_total, false);
  assert.throws(() => catalog.getSnapshot().filters!.selectProvider("unregistered"));
  assert.throws(() => catalog.getSnapshot().filters!.selectModule("web-only"));
  detach(); catalog.dispose();
});

test("catalog page budget and nonadvancing cursors fail visibly without exposing raw errors", async () => {
  let mode: "overflow" | "cursor" | "healthy" = "overflow";
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: async () =>
    mode === "overflow" ? externalPage(Array.from({ length: 101 }, (_, index) => externalEntry(index + 1)))
      : mode === "cursor" ? externalPage([], true, 0) : externalPage([]),
  })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  assert.ok(catalog.getSnapshot().error);
  assert.equal(catalog.getSnapshot().entries.length, 0);
  mode = "cursor"; await catalog.getSnapshot().reload!();
  assert.ok(catalog.getSnapshot().error);
  assert.equal(catalog.getSnapshot().pagination?.hasNext, false);
  mode = "healthy"; await catalog.getSnapshot().reload!();
  assert.equal(catalog.getSnapshot().error, null);
  assert.equal(catalog.getSnapshot().entries.length, 0);
  detach(); catalog.dispose();
});

test("late scope and disposed owner results cannot publish or substitute another workspace catalog", async () => {
  const localGate = deferred<ResourceManagerCatalogLoadResult>();
  let current = true, publications = 0;
  const catalog = createMultimediaResourceCatalog({ ...options(runtime({ load: () => localGate.promise })), isCurrent: () => current });
  catalog.subscribe(() => { publications += 1; });
  catalog.getSnapshot().activate!(); await flush();
  const before = publications;
  current = false;
  localGate.resolve(localResult(1)); await flush();
  assert.equal(publications, before);
  assert.equal(catalog.getSnapshot().entries.length, 0);
  catalog.dispose();

  const externalGate = deferred<ExternalIndexV2ListResult>();
  const disposed = createMultimediaResourceCatalog(options(runtime({ externalV2List: () => externalGate.promise })));
  disposed.getSnapshot().activate!(); await flush();
  let afterDispose = 0;
  disposed.subscribe(() => { afterDispose += 1; });
  const pending = disposed.getSnapshot().filters!.selectSource("external"); await flush();
  const baseline = afterDispose;
  disposed.dispose();
  externalGate.resolve(externalPage([externalEntry(1)])); await pending;
  assert.equal(afterDispose, baseline);
  assert.equal(disposed.getSnapshot().entries.length, 0);
});

test("a superseded external query cannot overwrite its newer page", async () => {
  const old = deferred<ExternalIndexV2ListResult>();
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: request =>
    request.query === "old" ? old.promise : Promise.resolve(externalPage([externalEntry(1, "audio", request.query || "Initial")])) })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  const pending = catalog.getSnapshot().filters!.search("old"); await flush();
  await catalog.getSnapshot().filters!.search("new");
  old.resolve(externalPage([externalEntry(1, "audio", "old")])); await pending;
  assert.equal(catalog.getSnapshot().entries[0]!.title, "new");
  detach(); catalog.dispose();
});

test("real external packages remain non-media nodes and open only their native children", async () => {
  const requests: ExternalIndexV2ListRequest[] = [];
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: async request => {
    requests.push(request);
    return request.parent_module_resource_id === null
      ? externalPage([externalPackage(10), externalEntry(20), { ...externalEntry(21), role: "package" },
        { ...externalEntry(22, "video"), role: "package" }, { ...externalPackage(30), usage_pipeline: "audio" }])
      : externalPage([externalChild(11, 10), externalChild(12, 10, "video"), externalChild(13, 10, "web")]);
  } })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  assert.deepEqual(catalog.getSnapshot().entries.map(entry => entry.title), ["External 20", "External 21", "External 22"],
    "ordinary native imports have package role but retain their actual audio/video resource kind and pipeline");
  const directories = catalog.getSnapshot().directories!;
  assert.deepEqual(directories.map(directory => directory.title), ["Package 10"]);
  assert.equal("ref" in directories[0]!, false, "a package is never a fabricated playable reference");
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  await catalog.getSnapshot().navigation!.enter(directories[0]!.id);
  assert.equal(requests.at(-1)!.parent_module_resource_id, 10);
  assert.deepEqual(catalog.getSnapshot().entries.map(entry => entry.title), ["External 11", "External 12"]);
  assert.deepEqual(catalog.getSnapshot().entries[0]!.ref, { kind: "external", providerId: "netmusic", resourceId: "11" });
  assert.equal(catalog.getSnapshot().navigation?.parent?.title, "Package 10");
  assert.deepEqual(catalog.getSnapshot().directories, []);
  assert.doesNotMatch(JSON.stringify(catalog.getSnapshot()), /private\.invalid|source-token/u);
  await catalog.getSnapshot().navigation!.back();
  assert.equal(requests.at(-1)!.parent_module_resource_id, null);
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  assert.equal(catalog.getSnapshot().directories?.[0]?.title, "Package 10");
  detach(); catalog.dispose();
});

test("package search and keyset pages stay parent-scoped and Back restores the root location", async () => {
  const requests: ExternalIndexV2ListRequest[] = [];
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: async request => {
    requests.push(request);
    const root = request.parent_module_resource_id === null, first = request.after_module_resource_id === null;
    return { ...externalPage(root ? [externalPackage(first ? 10 : 20)] : [externalChild(first ? 21 : 22, 20)], first, first ? root ? 10 : 21 : null),
      total_count: first ? 2 : null };
  } })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  await catalog.getSnapshot().filters!.search("Root filter");
  await catalog.getSnapshot().pagination!.next();
  const rootDirectory = catalog.getSnapshot().directories![0]!;
  await catalog.getSnapshot().navigation!.enter(rootDirectory.id);
  assert.equal(catalog.getSnapshot().filters?.query, "");
  assert.equal(catalog.getSnapshot().pagination?.page, 1);
  assert.equal(requests.at(-1)!.query, null);
  assert.equal(requests.at(-1)!.after_module_resource_id, null);
  await catalog.getSnapshot().pagination!.next();
  assert.equal(requests.at(-1)!.parent_module_resource_id, 20);
  assert.equal(requests.at(-1)!.after_module_resource_id, 21);
  await catalog.getSnapshot().pagination!.previous();
  assert.equal(requests.at(-1)!.parent_module_resource_id, 20);
  assert.equal(requests.at(-1)!.after_module_resource_id, null);
  await catalog.getSnapshot().filters!.search("Child filter");
  assert.equal(requests.at(-1)!.parent_module_resource_id, 20);
  assert.equal(requests.at(-1)!.query, "Child filter");
  await catalog.getSnapshot().navigation!.back();
  assert.equal(catalog.getSnapshot().filters?.query, "Root filter");
  assert.equal(catalog.getSnapshot().pagination?.page, 2);
  assert.equal(catalog.getSnapshot().pagination?.totalCount, 2);
  assert.equal(requests.at(-1)!.parent_module_resource_id, null);
  assert.equal(requests.at(-1)!.query, "Root filter");
  assert.equal(requests.at(-1)!.after_module_resource_id, 10);
  assert.equal(requests.at(-1)!.include_total, false);
  assert.deepEqual(catalog.getSnapshot().directories?.map(directory => directory.title), ["Package 20"]);
  detach(); catalog.dispose();
});

test("source, module and provider changes discard package ancestry instead of reusing another scope's parent", async () => {
  const requests: ExternalIndexV2ListRequest[] = [];
  const catalog = createMultimediaResourceCatalog(options(runtime({
    externalV2Catalog: async () => ({ modules: [moduleDescriptor, { ...moduleDescriptor, module_id: "other" }] }),
    externalV2List: async request => {
      requests.push(request);
      const entry = request.parent_module_resource_id === null ? externalPackage(10) : externalChild(11, 10);
      return externalPage([{ ...entry, module_id: request.module_id! }]);
    },
  })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  const oldDirectory = catalog.getSnapshot().directories![0]!;
  await catalog.getSnapshot().navigation!.enter(oldDirectory.id);
  await catalog.getSnapshot().filters!.selectModule("other");
  assert.equal(requests.at(-1)!.module_id, "other");
  assert.equal(requests.at(-1)!.parent_module_resource_id, null);
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  assert.throws(() => catalog.getSnapshot().navigation!.enter(oldDirectory.id), /directory_invalid/u);
  await catalog.getSnapshot().navigation!.enter(catalog.getSnapshot().directories![0]!.id);
  await catalog.getSnapshot().filters!.selectProvider("qq");
  assert.equal(requests.at(-1)!.remote_provider, "qq");
  assert.equal(requests.at(-1)!.parent_module_resource_id, null);
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  await catalog.getSnapshot().navigation!.enter(catalog.getSnapshot().directories![0]!.id);
  await catalog.getSnapshot().filters!.selectSource("local");
  assert.equal(catalog.getSnapshot().navigation, undefined);
  assert.deepEqual(catalog.getSnapshot().directories, []);
  await catalog.getSnapshot().filters!.selectSource("external");
  assert.equal(requests.at(-1)!.parent_module_resource_id, null);
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  detach(); catalog.dispose();
});

test("old child responses cannot overwrite Back or a newer visit to the same package", async () => {
  const old = deferred<ExternalIndexV2ListResult>();
  let childReads = 0;
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: request => {
    if (request.parent_module_resource_id === null) return Promise.resolve(externalPage([externalPackage(10)]));
    childReads += 1;
    return childReads === 1 ? old.promise : Promise.resolve(externalPage([externalChild(12, 10, "audio", "New child")]));
  } })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  const directoryId = catalog.getSnapshot().directories![0]!.id;
  const pending = catalog.getSnapshot().navigation!.enter(directoryId); await flush();
  await catalog.getSnapshot().navigation!.back();
  assert.equal(catalog.getSnapshot().navigation?.parent, null);
  assert.equal(catalog.getSnapshot().directories?.[0]?.id, directoryId);
  await catalog.getSnapshot().navigation!.enter(directoryId);
  old.resolve(externalPage([externalChild(11, 10, "audio", "Old child")])); await pending;
  assert.deepEqual(catalog.getSnapshot().entries.map(entry => entry.title), ["New child"]);
  assert.equal(catalog.getSnapshot().navigation?.parent?.id, directoryId);
  detach(); catalog.dispose();
});

test("unknown directories, parent-mismatched pages and failed child reads never invent navigable or playable data", async () => {
  let mode: "mismatch" | "failure" = "mismatch";
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: async request => {
    if (request.parent_module_resource_id === null) return externalPage([externalPackage(10)]);
    if (mode === "failure") throw new Error("private source-token failure");
    return externalPage([externalChild(11, 999)]);
  } })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  assert.throws(() => catalog.getSnapshot().navigation!.enter("unknown"), /directory_invalid/u);
  await catalog.getSnapshot().navigation!.enter(catalog.getSnapshot().directories![0]!.id);
  assert.ok(catalog.getSnapshot().error);
  assert.deepEqual(catalog.getSnapshot().entries, []);
  assert.deepEqual(catalog.getSnapshot().directories, []);
  assert.equal(catalog.getSnapshot().navigation?.parent?.title, "Package 10");
  mode = "failure"; await catalog.getSnapshot().reload!();
  assert.ok(catalog.getSnapshot().error);
  assert.doesNotMatch(JSON.stringify(catalog.getSnapshot()), /private|source-token/u);
  await catalog.getSnapshot().navigation!.back();
  assert.equal(catalog.getSnapshot().error, null);
  assert.equal(catalog.getSnapshot().directories?.[0]?.title, "Package 10");
  detach(); catalog.dispose();
});

test("reloading an in-flight package read starts a fresh generation even at the same location", async () => {
  const old = deferred<ExternalIndexV2ListResult>();
  let childReads = 0;
  const catalog = createMultimediaResourceCatalog(options(runtime({ externalV2List: request => {
    if (request.parent_module_resource_id === null) return Promise.resolve(externalPage([externalPackage(10)]));
    childReads += 1;
    return childReads === 1 ? old.promise : Promise.resolve(externalPage([externalChild(12, 10, "audio", "Reloaded child")]));
  } })));
  const detach = catalog.getSnapshot().activate!(); await flush();
  await catalog.getSnapshot().filters!.selectSource("external");
  const pending = catalog.getSnapshot().navigation!.enter(catalog.getSnapshot().directories![0]!.id); await flush();
  await catalog.getSnapshot().reload!();
  assert.equal(childReads, 2);
  assert.equal(catalog.getSnapshot().loading, false);
  old.resolve(externalPage([externalChild(11, 10, "audio", "Old child")])); await pending;
  assert.deepEqual(catalog.getSnapshot().entries.map(entry => entry.title), ["Reloaded child"]);
  detach(); catalog.dispose();
});
