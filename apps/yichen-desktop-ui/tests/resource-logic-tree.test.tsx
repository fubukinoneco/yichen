import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { renderToStaticMarkup } from "react-dom/server";
import { ExternalEntryCover } from "../src/components/resources/external-index-view.js";
import {
  createProjectionRefreshOwner,
  registerOwnedListener,
} from "../src/components/resources/projection-refresh-owner.js";
import {
  ResourceItemIcon,
  resourceItemIconDescriptor,
} from "../src/components/resources/resource-item-icon.js";
import { resourceLogicStoreFor } from "../src/components/resources/resource-logic-store.js";
import {
  buildResourceLogicSearchProjection,
  externalLogicCollectionCanOpen,
  externalLogicCollectionCanUse,
  moveExternalLogicSnapshot,
  ResourceLogicManagerPage,
  ResourceLogicSidebar,
  ResourceLogicTree,
  resourceLogicErrorLabel,
  resourceLogicNodeExpanded,
} from "../src/components/resources/resource-logic-tree.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  type ResourceManagerLogicLoadRequest,
  type ResourceManagerLogicLoadResult,
  type ResourceManagerRuntimePort,
  resourceManagerRuntime,
} from "../src/platform/resource-manager-runtime.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject } as const;
}

test("projection refresh coalesces events into one trailing latest read", async () => {
  const first = deferred<string>();
  const trailing = deferred<string>();
  const loads = [first, trailing];
  const committed: string[] = [];
  let loadCount = 0;
  const owner = createProjectionRefreshOwner({
    load: () => {
      const next = loads[loadCount++];
      if (next === undefined) throw new Error("unexpected extra refresh");
      return next.promise;
    },
    commit: (value) => committed.push(value),
  });

  const initialRefresh = owner.refresh();
  await Promise.resolve();
  const eventRefresh = owner.refresh();
  assert.equal(initialRefresh, eventRefresh);
  first.resolve("stale");
  await Promise.resolve();
  assert.equal(loadCount, 2);
  assert.deepEqual(committed, []);

  trailing.resolve("latest");
  await initialRefresh;
  assert.deepEqual(committed, ["latest"]);
});

test("projection refresh does not lose events at the drain completion boundary", async () => {
  let loadCount = 0;
  let boundaryRefresh: Promise<void> | undefined;
  const committed: number[] = [];
  const owner = createProjectionRefreshOwner({
    load: async () => ++loadCount,
    commit: (value) => {
      committed.push(value);
      if (value === 1) {
        queueMicrotask(() => {
          boundaryRefresh = owner.refresh();
        });
      }
    },
  });
  await owner.refresh();
  await boundaryRefresh;
  assert.equal(loadCount, 2);
  assert.deepEqual(committed, [1, 2]);
});

test("projection refresh discards completion after disposal", async () => {
  const pending = deferred<string>();
  const committed: string[] = [];
  const owner = createProjectionRefreshOwner({
    load: () => pending.promise,
    commit: (value) => committed.push(value),
  });
  const initial = owner.refresh();
  await Promise.resolve();
  owner.dispose();
  pending.resolve("late");
  await initial;
  await owner.refresh();
  assert.deepEqual(committed, []);
});

test("owned listener releases a registration that resolves after disposal", async () => {
  const registration = deferred<() => void>();
  let unlistenCount = 0;
  const dispose = registerOwnedListener(() => registration.promise);

  dispose();
  registration.resolve(() => {
    unlistenCount += 1;
  });
  await Promise.resolve();

  assert.equal(unlistenCount, 1);
});

test("resource use capacity errors show the exact component limit", () => {
  const error = new DesktopRuntimeError(
    "component.instance_create_capacity_reached",
    "0123456789abcdef0123456789abcdef",
    {
      category: "rate_limited",
      retryability: "after_condition",
      safe_params: { max_instances: 4 },
    },
  );

  assert.equal(
    resourceLogicErrorLabel(error, "无法使用该外部资源"),
    "当前组件可创建实例上限为4，已满，请先清理旧实例。",
  );
});

test("search expansion defaults open but honors a query-scoped collapse", () => {
  assert.equal(resourceLogicNodeExpanded(false, true, false, true), true);
  assert.equal(resourceLogicNodeExpanded(false, true, true, true), false);
  assert.equal(resourceLogicNodeExpanded(true, false, true, true), false);
  assert.equal(resourceLogicNodeExpanded(true, false, true, false), true);
});

const rootResult: ResourceManagerLogicLoadResult = {
  scope: "root",
  current_folder: null,
  breadcrumbs: [],
  folders: [
    {
      folder_id: 1,
      parent_folder_id: null,
      name: "创作资料",
      child_folder_count: 0,
      package_count: 1,
    },
  ],
  packages: [],
  total_package_count: 2,
  unclassified_package_count: 1,
};

const folderResult: ResourceManagerLogicLoadResult = {
  scope: "folder",
  current_folder: {
    folder_id: 1,
    parent_folder_id: null,
    name: "创作资料",
  },
  breadcrumbs: [
    {
      folder_id: 1,
      parent_folder_id: null,
      name: "创作资料",
    },
  ],
  folders: [],
  packages: [
    {
      resource_id: 41,
      display_name: "A 资源包",
      has_items: true,
      folder_id: 1,
    },
  ],
  total_package_count: 2,
  unclassified_package_count: 1,
};

const unclassifiedResult: ResourceManagerLogicLoadResult = {
  scope: "unclassified",
  current_folder: null,
  breadcrumbs: [],
  folders: [],
  packages: [
    {
      resource_id: 7,
      display_name: "未分类中的资源包",
      has_items: true,
      folder_id: null,
    },
  ],
  total_package_count: 1,
  unclassified_package_count: 1,
};

function logicRuntime(): ResourceManagerRuntimePort {
  return {
    loadLogic: async (request: ResourceManagerLogicLoadRequest) =>
      request.scope === "folder"
        ? folderResult
        : request.scope === "unclassified"
          ? unclassifiedResult
          : rootResult,
    loadLogicPackageTree: async () => ({
      resource_id: 41,
      display_name: "A 资源包",
      root_items: [{ item_id: "item-root", display_name: "封面.jpg" }],
      groups: [
        {
          display_name: "画集",
          items: [
            { item_id: "item-a", display_name: "第一册" },
            { item_id: "item-b", display_name: "第二册" },
          ],
        },
      ],
    }),
    loadExternalLogic: async () => ({
      snapshot: { collections: [], loose_items: [] },
    }),
  } as unknown as ResourceManagerRuntimePort;
}

test("resource logic tree keeps built-ins, logical folders, and local packages visually distinct", async () => {
  const runtime = logicRuntime();
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "root" });
  await store.loadDirectory({ kind: "folder", folder_id: 1 });

  const root = renderToStaticMarkup(
    <ResourceLogicTree
      runtime={runtime}
      selectedDirectory={{ kind: "root" }}
    />,
  );
  assert.match(root, />资源根目录</);
  assert.doesNotMatch(root, />全部资源</);
  assert.match(root, />未分类</);
  assert.match(root, />创作资料</);
  assert.equal(root.match(/lucide-folder/g)?.length, 1);
  assert.doesNotMatch(root, />外部资源</);

  const folder = renderToStaticMarkup(
    <ResourceLogicTree
      runtime={runtime}
      directory={{ kind: "folder", folder_id: 1 }}
      selectedDirectory={{ kind: "folder", folder_id: 1 }}
      showRoot={false}
    />,
  );
  assert.match(folder, />A 资源包</);
  assert.match(folder, /aria-label="展开A 资源包" aria-expanded="false"[^>]*><svg[^>]*lucide-chevron-right/);
  assert.doesNotMatch(folder, /lucide-folder|lucide-earth/);
  assert.doesNotMatch(folder, /阅读|播放|引用|新增资源|删除资源包/);
});

test("resource logic manager keeps its two-pane organizer while accepting unified resource activation", () => {
  const html = renderToStaticMarkup(
    <ResourceLogicManagerPage
      runtime={logicRuntime()}
      onViewInIndex={() => undefined}
      onOpenComponent={async () => ({ status: "opened" })}
    />,
  );
  assert.match(html, /aria-label="资源逻辑管理"/);
  assert.match(html, /aria-label="逻辑文件夹树"/);
  assert.match(html, /aria-label="当前目录内容"/);
  assert.match(html, /aria-label="搜索资源逻辑目录"/);
  assert.match(html, />新建逻辑文件夹</);
  assert.doesNotMatch(html, /返回资源管理器/);
  assert.doesNotMatch(html, /Reader|Music|Video|资源应用|内容激活/);
  assert.doesNotMatch(html, /打开外部链接/);
});

test("hierarchical search preserves ancestors and treats matched containers as unfiltered", () => {
  const projection = buildResourceLogicSearchProjection({
    query: "目标资源包",
    folders: [
      { folder_id: 1, parent_folder_id: null, name: "资料" },
      { folder_id: 2, parent_folder_id: 1, name: "深层目录" },
    ],
    packages: [
      {
        resource_id: 41,
        display_name: "目标资源包",
        has_items: true,
        folder_id: 2,
      },
    ],
    packageTrees: [
      {
        resource_id: 41,
        display_name: "目标资源包",
        root_items: [
          {
            entry_id: "entry-cover",
            item_id: "cover",
            display_name: "不匹配的封面",
            icon: {
              fallback_kind: "unknown",
              has_custom_icon: false,
              presentation_revision: 0,
            },
          },
        ],
        groups: [
          {
            display_name: "不匹配的分组",
            items: [
              {
                entry_id: "entry-page",
                item_id: "page",
                display_name: "不匹配的内页",
                icon: {
                  fallback_kind: "unknown",
                  has_custom_icon: false,
                  presentation_revision: 0,
                },
              },
            ],
          },
        ],
      },
    ],
    externalSnapshot: null,
  });

  assert.deepEqual([...projection.visibleFolderIds], [1, 2]);
  assert.deepEqual([...projection.expandedFolderIds], [1, 2]);
  assert.equal(projection.visiblePackageIds.has(41), true);
  assert.equal(projection.expandedPackageIds.has(41), true);
  assert.equal(projection.fullPackageIds.has(41), true);
  assert.equal(projection.hasMatches, true);
});

test("hierarchical search keeps a package path when only a descendant item matches", () => {
  const projection = buildResourceLogicSearchProjection({
    query: "针尖",
    folders: [{ folder_id: 1, parent_folder_id: null, name: "资料" }],
    packages: [
      {
        resource_id: 41,
        display_name: "普通资源包",
        has_items: true,
        folder_id: 1,
      },
    ],
    packageTrees: [
      {
        resource_id: 41,
        display_name: "普通资源包",
        root_items: [
          {
            entry_id: "entry-needle",
            item_id: "needle",
            display_name: "针尖素材",
            icon: {
              fallback_kind: "unknown",
              has_custom_icon: false,
              presentation_revision: 0,
            },
          },
        ],
        groups: [],
      },
    ],
    externalSnapshot: null,
  });

  assert.equal(projection.visibleFolderIds.has(1), true);
  assert.equal(projection.expandedFolderIds.has(1), true);
  assert.equal(projection.visiblePackageIds.has(41), true);
  assert.equal(projection.expandedPackageIds.has(41), true);
  assert.deepEqual(
    [...(projection.visibleRootItemIds.get(41) ?? [])],
    ["needle"],
  );
  assert.equal(projection.fullPackageIds.has(41), false);
});

test("resource logic sidebar exposes explicit search and cancel controls", () => {
  const html = renderToStaticMarkup(
    <ResourceLogicSidebar
      runtime={logicRuntime()}
      onOpenManager={() => undefined}
      onOpenIndexTarget={() => undefined}
    />,
  );
  assert.match(html, /<search class="resource-logic-sidebar__search">/);
  assert.match(html, /aria-label="搜索资源目录"/);
  assert.match(html, /aria-label="搜索"/);
  assert.match(html, /aria-label="取消搜索"/);
});

test("external logic rows preserve module-scoped identity when numeric IDs collide", async () => {
  const runtime = logicRuntime();
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "root" });
  await store.loadDirectory({ kind: "unclassified" });
  const html = renderToStaticMarkup(
    <ResourceLogicTree
      runtime={runtime}
      filterText="共享外部资源"
      externalSnapshot={{
        collections: [],
        loose_items: [
          {
            module_id: "netmusic",
            external_resource_id: 7,
            folder_id: null,
            display_name: "共享外部资源",
            remote_status: "active",
            canonical_url: "https://example.com/music/7",
            usage_pipeline: "external.audio",
          },
          {
            module_id: "bilibili",
            external_resource_id: 7,
            folder_id: null,
            display_name: "共享外部资源",
            remote_status: "active",
            canonical_url: "https://example.com/video/7",
            usage_pipeline: "external.video",
          },
        ],
      }}
    />,
  );
  assert.equal(html.match(/title="共享外部资源"/g)?.length, 2);
  assert.equal(
    html.match(/resource-item-icon--unknown/g)?.length,
    2,
    "an external item without cover_ref uses the shared unknown icon",
  );

  const invalidCoverHtml = renderToStaticMarkup(
    <ExternalEntryCover
      entry={{ module_id: "netmusic", cover_ref: "invalid-cover-ref" }}
      size={16}
      fallback={
        <ResourceItemIcon
          descriptor={resourceItemIconDescriptor(null)}
          size={16}
        />
      }
    />,
  );
  assert.match(
    invalidCoverHtml,
    /resource-item-icon--unknown/,
    "an invalid cover reference uses the explicit unknown fallback",
  );
});

test("external cover keeps caller dimensions before a large image decodes", () => {
  const html = renderToStaticMarkup(
    <ExternalEntryCover
      entry={{ module_id: "netmusic", cover_ref: `netease:${"a".repeat(64)}` }}
      size={38}
    />,
  );
  assert.match(html, /<img /);
  assert.match(html, /width="38"/);
  assert.match(html, /height="38"/);
  assert.match(html, /max-width:100%;max-height:100%;object-fit:contain/);
});

test("resource logic store does not restore a stale load after invalidation", async () => {
  let resolveStale!: (value: ResourceManagerLogicLoadResult) => void;
  const staleResult = new Promise<ResourceManagerLogicLoadResult>((resolve) => {
    resolveStale = resolve;
  });
  const freshResult: ResourceManagerLogicLoadResult = {
    ...rootResult,
    total_package_count: 9,
  };
  let loadCount = 0;
  const runtime = {
    loadLogic: () => {
      loadCount += 1;
      return loadCount === 1 ? staleResult : Promise.resolve(freshResult);
    },
  } as unknown as ResourceManagerRuntimePort;
  const store = resourceLogicStoreFor(runtime);

  const staleLoad = store.loadDirectory({ kind: "root" });
  store.invalidate();
  await store.loadDirectory({ kind: "root" });
  resolveStale(rootResult);
  await staleLoad;

  assert.equal(
    store.getSnapshot().directories.get("root")?.data?.total_package_count,
    9,
  );
});

test("external package moves patch cached folder counts without invalidating the directory cache", async () => {
  let loadCount = 0;
  const runtime = {
    loadLogic: async () => {
      loadCount += 1;
      return rootResult;
    },
  } as unknown as ResourceManagerRuntimePort;
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "root" });
  const epoch = store.getSnapshot().invalidationEpoch;

  store.applyExternalPackageMove(1, null);

  assert.equal(loadCount, 1);
  assert.equal(store.getSnapshot().invalidationEpoch, epoch);
  assert.equal(
    store.getSnapshot().directories.get("root")?.data?.folders[0]
      ?.package_count,
    0,
  );
});

test("local package moves patch cached source, destination, and folder counts without a catalog reload", async () => {
  let loadCount = 0;
  const runtime = {
    loadLogic: async (request: ResourceManagerLogicLoadRequest) => {
      loadCount += 1;
      if (request.scope === "folder") return folderResult;
      if (request.scope === "unclassified") {
        return {
          ...unclassifiedResult,
          packages: [],
          total_package_count: 2,
          unclassified_package_count: 1,
        };
      }
      return rootResult;
    },
  } as unknown as ResourceManagerRuntimePort;
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "root" });
  await store.loadDirectory({ kind: "folder", folder_id: 1 });
  await store.loadDirectory({ kind: "unclassified" });
  const epoch = store.getSnapshot().invalidationEpoch;

  store.applyPackageMove(41, 1, null);

  assert.equal(loadCount, 3);
  assert.equal(store.getSnapshot().invalidationEpoch, epoch);
  assert.equal(
    store.getSnapshot().directories.get("root")?.data?.folders[0]
      ?.package_count,
    0,
  );
  assert.equal(
    store.getSnapshot().directories.get("folder:1")?.data?.packages.length,
    0,
  );
  assert.equal(
    store.getSnapshot().directories.get("unclassified")?.data?.packages[0]
      ?.resource_id,
    41,
  );
  assert.equal(
    store.getSnapshot().directories.get("root")?.data
      ?.unclassified_package_count,
    2,
  );
});

test("resource logic tree bounds the first package DOM batch", async () => {
  const manyPackages = Array.from({ length: 420 }, (_, index) => ({
    resource_id: index + 1,
    display_name: `批量资源 ${String(index).padStart(3, "0")}`,
    has_items: false,
    folder_id: 1,
  }));
  const runtime = {
    loadLogic: async () => ({
      ...folderResult,
      packages: manyPackages,
      total_package_count: manyPackages.length,
      unclassified_package_count: 0,
    }),
    loadExternalLogic: async () => ({
      snapshot: { collections: [], loose_items: [] },
    }),
  } as unknown as ResourceManagerRuntimePort;
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "folder", folder_id: 1 });

  const html = renderToStaticMarkup(
    <ResourceLogicTree
      runtime={runtime}
      directory={{ kind: "folder", folder_id: 1 }}
      selectedDirectory={{ kind: "folder", folder_id: 1 }}
      showRoot={false}
    />,
  );

  assert.equal(html.match(/role="treeitem"/g)?.length, 160);
  assert.match(html, />显示更多本地目录内容</);
  assert.doesNotMatch(html, /批量资源 419/);
});

test("external logic snapshot moves only top-level packages and rejects empty collections", () => {
  const emptyCollection = {
    module_id: "bilibili",
    external_resource_id: 7,
    folder_id: null,
    display_name: "空资源包",
    canonical_url: null,
    items: [],
  };
  const populatedCollection = {
    ...emptyCollection,
    module_id: "netease",
    display_name: "音乐资源包",
    items: [
      {
        module_id: "netease",
        external_resource_id: 8,
        folder_id: null,
        display_name: "歌曲",
        remote_status: "active",
        canonical_url: "https://example.com/song/8",
        usage_pipeline: "external.audio",
      },
    ],
  };
  const moved = moveExternalLogicSnapshot(
    {
      collections: [emptyCollection, populatedCollection],
      loose_items: [],
    },
    "netease",
    7,
    42,
  );

  assert.equal(moved.collections[0]?.folder_id, null);
  assert.equal(moved.collections[1]?.folder_id, 42);
  const memberMove = moveExternalLogicSnapshot(moved, "netease", 8, 99);
  assert.equal(
    memberMove,
    moved,
    "package members are not independent logic move targets",
  );
  assert.equal(externalLogicCollectionCanOpen(emptyCollection), false);
  assert.equal(externalLogicCollectionCanOpen(populatedCollection), true);
  assert.equal(externalLogicCollectionCanUse(emptyCollection), false);
  assert.equal(
    externalLogicCollectionCanUse({
      ...emptyCollection,
      usage_pipeline: "external.video",
    }),
    true,
    "an imported external package remains directly usable before it is merged",
  );
});

test("resource logic unclassified branch renders its resource packages", async () => {
  const runtime = logicRuntime();
  const store = resourceLogicStoreFor(runtime);
  await store.loadDirectory({ kind: "unclassified" });

  const html = renderToStaticMarkup(
    <ResourceLogicTree
      runtime={runtime}
      directory={{ kind: "unclassified" }}
      selectedDirectory={{ kind: "unclassified" }}
      showRoot={false}
    />,
  );
  assert.match(html, />未分类中的资源包</);
  assert.doesNotMatch(html, />正在读取目录</);
});

test("resource logic runtime sends only flat IDs and explicit confirmation", async () => {
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    value: globalThis,
    configurable: true,
  });
  const calls: Array<Readonly<{ command: string; payload: unknown }>> = [];
  mockIPC((command, payload) => {
    const request = (payload as { request: Record<string, unknown> }).request;
    calls.push({ command, payload: request.payload });
    const data =
      command === "resource_manager_logic_load"
        ? rootResult
        : command === "resource_manager_logic_folder_catalog_load"
          ? { folders: rootResult.folders }
          : command === "resource_manager_logic_folder_delete"
            ? {
                folder_id: 1,
                requires_confirmation: true,
                deleted: false,
                descendant_folder_count: 2,
                package_location_count: 3,
              }
            : command === "resource_manager_logic_index_target"
              ? { resource_id: 41, item_id: "item-a", entry_id: "entry-a" }
              : { resource_id: 41, item_id: "item-a", mode: "select_target" };
    return {
      protocol_version: request.protocol_version,
      trace: request.trace,
      command_id: request.command_id,
      outcome: { status: "succeeded", data },
    };
  });
  try {
    await resourceManagerRuntime.loadLogic({ scope: "all", folder_id: null });
    await resourceManagerRuntime.loadLogicFolderCatalog();
    await resourceManagerRuntime.revealLogicTarget({
      resource_id: 41,
      item_id: "item-a",
      mode: "select_target",
    });
    await resourceManagerRuntime.resolveLogicIndexTarget({
      resource_id: 41,
      item_id: "item-a",
    });
    await resourceManagerRuntime.deleteLogicFolder({
      folder_id: 1,
      confirm_non_empty: false,
      expected_descendant_folder_count: null,
      expected_package_location_count: null,
    });
    await resourceManagerRuntime.deleteLogicFolder({
      folder_id: 1,
      confirm_non_empty: true,
      expected_descendant_folder_count: 2,
      expected_package_location_count: 3,
    });
    await resourceManagerRuntime.moveExternalLogicPackage({
      module_id: "netmusic",
      external_resource_id: 41,
      folder_id: 1,
    });
    await resourceManagerRuntime.externalV2LocalUsePrepare({
      operation: "prepare",
      resource_id: 41,
      item_id: "item-a",
    });
    await resourceManagerRuntime.externalV2LocalUsePrepare({
      operation: "dispatch",
      resource_id: 41,
      item_id: "item-a",
      instance_id: "instance-a",
    });

    assert.deepEqual(calls, [
      {
        command: "resource_manager_logic_load",
        payload: { scope: "all", folder_id: null },
      },
      {
        command: "resource_manager_logic_folder_catalog_load",
        payload: {},
      },
      {
        command: "resource_manager_logic_reveal",
        payload: {
          resource_id: 41,
          item_id: "item-a",
          mode: "select_target",
        },
      },
      {
        command: "resource_manager_logic_index_target",
        payload: { resource_id: 41, item_id: "item-a" },
      },
      {
        command: "resource_manager_logic_folder_delete",
        payload: {
          folder_id: 1,
          confirm_non_empty: false,
          expected_descendant_folder_count: null,
          expected_package_location_count: null,
        },
      },
      {
        command: "resource_manager_logic_folder_delete",
        payload: {
          folder_id: 1,
          confirm_non_empty: true,
          expected_descendant_folder_count: 2,
          expected_package_location_count: 3,
        },
      },
      {
        command: "resource_manager_external_logic_package_move",
        payload: {
          module_id: "netmusic",
          external_resource_id: 41,
          folder_id: 1,
        },
      },
      {
        command: "resource_manager_local_use_prepare",
        payload: {
          operation: "prepare",
          resource_id: 41,
          item_id: "item-a",
        },
      },
      {
        command: "resource_manager_local_use_prepare",
        payload: {
          operation: "dispatch",
          resource_id: 41,
          item_id: "item-a",
          instance_id: "instance-a",
        },
      },
    ]);
    assert.doesNotMatch(
      JSON.stringify(calls),
      /owner|workspace|credential|path/i,
    );
  } finally {
    clearMocks();
    if (previousWindow === undefined) {
      Reflect.deleteProperty(globalThis, "window");
    } else {
      Object.defineProperty(globalThis, "window", {
        value: previousWindow,
        configurable: true,
      });
    }
  }
});
