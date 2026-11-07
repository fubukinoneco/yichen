import {
  ArrowUp,
  ArrowDownAZ,
  Check,
  ChevronDown,
  ChevronRight,
  Folder,
  FolderOpen,
  FolderPlus,
  FolderInput,
  Home,
  LayoutGrid,
  List,
  MoreHorizontal,
  Network,
  Package,
  PanelLeft,
  PanelRight,
  Pencil,
  RefreshCw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import {
  type CSSProperties,
  Children,
  createContext,
  isValidElement,
  type DragEvent,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { componentInstanceCapacityErrorText } from "../../core/runtime-error-text.js";
import { effectAttributes } from "../../design/effects.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  listenResourceManagerExternalIndexChanged,
  type ResourceManagerExternalLogicCollection,
  type ResourceManagerExternalLogicItem,
  type ResourceManagerExternalLogicSnapshot,
  type ResourceManagerLogicDirectoryRef,
  type ResourceManagerLogicFolder,
  type ResourceManagerLogicFolderSummary,
  type ResourceManagerLogicIndexTargetResult,
  type ResourceManagerLogicItemSummary,
  type ResourceManagerLogicPackageSummary,
  type ResourceManagerLogicPackageTree,
  type ResourceManagerLogicSourceGroupSummary,
  type ResourceManagerLogicTarget,
  type ResourceManagerRuntimePort,
  resourceManagerRuntime,
} from "../../platform/resource-manager-runtime.js";
import { ExternalEntryCover } from "./external-index-view.js";
import {
  createProjectionRefreshOwner,
  type ProjectionRefreshOwner,
  registerOwnedListener,
} from "./projection-refresh-owner.js";
import {
  ResourceItemIcon,
  resourceItemIconDescriptor,
} from "./resource-item-icon.js";
import {
  type ResourceLogicStore,
  resourceLogicDirectoryKey,
  useResourceLogicStore,
} from "./resource-logic-store.js";
import { createResourceUseCoordinator } from "./resource-use-coordinator.js";
import { WorkspaceItemIcon } from "../workspace-item-icon.js";
import "./resource-logic-workspace.css";
import { useSearchExpansion } from "./search-expansion.js";

export { searchExpansionIsOpen as resourceLogicNodeExpanded } from "./search-expansion.js";

const LOGIC_DRAG_MIME = "application/x-yichen-resource-logic";
const CONTEXT_MENU_VIEWPORT_GAP = 8;
const CONTEXT_MENU_MAX_WIDTH = 250;
const CONTEXT_MENU_MAX_HEIGHT = 420;
const LOGIC_TREE_BATCH_SIZE = 160;
const LOGIC_DESKTOP_BATCH_SIZE = 240;
const LOGIC_NESTED_BATCH_SIZE = 160;
const LOGIC_SEARCH_PACKAGE_SCAN_LIMIT = 48;
const LOGIC_SEARCH_LOAD_CONCURRENCY = 6;
const LOGIC_SEARCH_AUTO_EXPAND_LIMIT = 24;
const nameCollator = new Intl.Collator("zh-CN", {
  numeric: true,
  sensitivity: "base",
});
const LogicTreeSelectionContext = createContext<
  Readonly<{ selectedKey: string; select: (key: string) => void }>
>({ selectedKey: "", select: () => undefined });
const LogicTreeExpansionContext = createContext<
  Readonly<{
    isExpanded: (key: string, searchDefault?: boolean) => boolean;
    toggle: (key: string, searchDefault?: boolean) => void;
  }>
>({ isExpanded: () => false, toggle: () => undefined });

type ResourceLogicSearchProjection = Readonly<{
  query: string;
  visibleFolderIds: ReadonlySet<number>;
  expandedFolderIds: ReadonlySet<number>;
  visiblePackageIds: ReadonlySet<number>;
  expandedPackageIds: ReadonlySet<number>;
  fullPackageIds: ReadonlySet<number>;
  visibleRootItemIds: ReadonlyMap<number, ReadonlySet<string>>;
  visibleGroupKeys: ReadonlySet<string>;
  expandedGroupKeys: ReadonlySet<string>;
  fullGroupKeys: ReadonlySet<string>;
  visibleGroupItemIds: ReadonlyMap<string, ReadonlySet<string>>;
  visibleExternalCollectionKeys: ReadonlySet<string>;
  expandedExternalCollectionKeys: ReadonlySet<string>;
  fullExternalCollectionKeys: ReadonlySet<string>;
  visibleExternalItemKeys: ReadonlySet<string>;
  showUnclassified: boolean;
  expandUnclassified: boolean;
  hasMatches: boolean;
  limited: boolean;
}>;

type LogicTreeSearchContextValue = Readonly<{
  projection: ResourceLogicSearchProjection | null;
  loading: boolean;
  error: unknown | null;
}>;

const LogicTreeSearchContext = createContext<LogicTreeSearchContextValue>({
  projection: null,
  loading: false,
  error: null,
});
const LogicTreeActivationContext = createContext<
  Readonly<{
    activateLocal?: (
      resourceId: number,
      itemId: string,
    ) => void | Promise<void>;
    activateExternal?: (
      item: ResourceManagerExternalLogicItem,
    ) => void | Promise<void>;
  }>
>({});

type ExternalLogicDirectoryBucket = Readonly<{
  collections: readonly ResourceManagerExternalLogicCollection[];
  looseItems: readonly ResourceManagerExternalLogicItem[];
}>;

type ExternalLogicDirectoryIndex = ReadonlyMap<
  number | null,
  ExternalLogicDirectoryBucket
>;

const EMPTY_EXTERNAL_LOGIC_BUCKET: ExternalLogicDirectoryBucket = {
  collections: [],
  looseItems: [],
};

const ExternalLogicDirectoryIndexContext =
  createContext<ExternalLogicDirectoryIndex>(new Map());

function buildExternalLogicDirectoryIndex(
  snapshot: ResourceManagerExternalLogicSnapshot | null,
): ExternalLogicDirectoryIndex {
  if (snapshot === null) return new Map();
  const mutable = new Map<
    number | null,
    {
      collections: ResourceManagerExternalLogicCollection[];
      looseItems: ResourceManagerExternalLogicItem[];
    }
  >();
  const bucketFor = (folderId: number | null) => {
    const existing = mutable.get(folderId);
    if (existing !== undefined) return existing;
    const bucket = { collections: [], looseItems: [] };
    mutable.set(folderId, bucket);
    return bucket;
  };
  for (const collection of snapshot.collections) {
    bucketFor(collection.folder_id ?? null).collections.push(collection);
  }
  for (const item of snapshot.loose_items) {
    bucketFor(item.folder_id ?? null).looseItems.push(item);
  }
  return mutable;
}

type LogicDragPayload =
  | Readonly<{ kind: "folder"; folderId: number }>
  | Readonly<{
      kind: "package";
      resourceId: number;
      folderId: number | null;
    }>
  | Readonly<{
      kind: "external";
      moduleId: string;
      externalResourceId: number;
    }>;

type LogicMenuState =
  | Readonly<{
      kind: "background";
      parentFolderId: number | null;
      x: number;
      y: number;
    }>
  | Readonly<{
      kind: "folder";
      folder: ResourceManagerLogicFolderSummary;
      x: number;
      y: number;
    }>
  | Readonly<{
      kind: "package";
      resource: ResourceManagerLogicPackageSummary;
      x: number;
      y: number;
    }>
  | Readonly<{
      kind: "external";
      item: ResourceManagerExternalLogicItem;
      movable: boolean;
      x: number;
      y: number;
    }>
  | Readonly<{
      kind: "item";
      resourceId: number;
      item: ResourceManagerLogicItemSummary;
      x: number;
      y: number;
    }>;

type FolderDialogState =
  | Readonly<{
      kind: "create";
      parentFolderId: number | null;
      name: string;
    }>
  | Readonly<{
      kind: "rename";
      folder: ResourceManagerLogicFolderSummary;
      name: string;
    }>
  | Readonly<{
      kind: "delete";
      folder: ResourceManagerLogicFolderSummary;
      childFolderCount: number;
      packageCount: number;
    }>
  | Readonly<{
      kind: "move_folder";
      folder: ResourceManagerLogicFolderSummary;
      destinationId: number | null;
      destinations: readonly FolderDestination[];
    }>
  | Readonly<{
      kind: "move_package";
      resource: ResourceManagerLogicPackageSummary;
      destinationId: number | null;
      destinations: readonly FolderDestination[];
    }>
  | Readonly<{
      kind: "move_external_package";
      item: ResourceManagerExternalLogicItem;
      destinationId: number | null;
      destinations: readonly FolderDestination[];
    }>;

type FolderDestination = Readonly<{
  folderId: number;
  parentFolderId: number | null;
  name: string;
  depth: number;
}>;

type TreeCommands = Readonly<{
  createFolder?: (parentFolderId: number | null) => void;
  renameFolder?: (folder: ResourceManagerLogicFolderSummary) => void;
  moveFolder?: (folder: ResourceManagerLogicFolderSummary) => void;
  deleteFolder?: (folder: ResourceManagerLogicFolderSummary) => void;
  refreshFolder?: (folder: ResourceManagerLogicFolderSummary) => void;
  refreshDirectory?: (directory: ResourceManagerLogicDirectoryRef) => void;
  movePackage?: (resource: ResourceManagerLogicPackageSummary) => void;
  moveExternalPackage?: (item: ResourceManagerExternalLogicItem) => void;
  returnPackageToUnclassified?: (
    resource: ResourceManagerLogicPackageSummary,
  ) => void;
  returnExternalPackageToUnclassified?: (
    item: ResourceManagerExternalLogicItem,
  ) => void;
  dropFolder?: (folderId: number, parentFolderId: number | null) => void;
  dropPackage?: (
    resourceId: number,
    folderId: number | null,
    previousFolderId?: number | null,
  ) => void;
  dropExternalPackage?: (
    moduleId: string,
    externalResourceId: number,
    folderId: number | null,
  ) => void;
}>;

export function ResourceLogicExternalIcon() {
  return <Network size={16} aria-label="外部资源" />;
}

export function ResourceLogicExternalCollectionIcon() {
  return (
    <span
      className="resource-logic__external-collection-icon"
      role="img"
      aria-label="外部逻辑资源包"
    >
      <FolderOpen size={16} aria-hidden="true" />
      <Network size={10} aria-hidden="true" />
    </span>
  );
}

export function resourceLogicErrorLabel(
  error: unknown,
  fallback = "资源目录暂不可用",
): string {
  const capacityLabel = componentInstanceCapacityErrorText(error);
  if (capacityLabel !== null) return capacityLabel;
  if (!(error instanceof DesktopRuntimeError)) return fallback;
  const labels: Readonly<Record<string, string>> = {
    "resource.manager_logic_source_unavailable":
      "资源索引暂不可用，原有整理未改变",
    "resource.manager_logic_package_unavailable": "资源包已不在当前索引中",
    "resource.manager_logic_item_unavailable": "资源项已不在当前索引中",
    "resource.manager_logic_location_unavailable": "当前资源没有可用的本机位置",
    "resource.manager_logic_explorer_unavailable":
      "Windows 文件资源管理器暂时无法打开",
    "resource.manager_logic_reveal_failed": "无法安全定位该资源",
    "resource.manager_logic_result_invalid": "资源目录返回了无效结果",
    "resource.manager_logic_conflict":
      "目录已经变化，请刷新后重试；原有整理未改变",
    "resource.manager_storage_unavailable": "资源逻辑目录存储暂不可用",
    "resource.manager_logic_storage_integrity_failed":
      "资源逻辑目录存储校验失败",
  };
  const causeCode =
    typeof error.safeParams?.cause_code === "string" &&
    error.safeParams.cause_code.trim() !== ""
      ? error.safeParams.cause_code
      : null;
  const label = labels[error.code] ?? fallback;
  return causeCode === null ? label : `${label}（原因：${causeCode}）`;
}

function useExternalLogicProjection(
  runtime: ResourceManagerRuntimePort,
  enabled: boolean,
  onError?: (cause: unknown) => void,
) {
  const [snapshot, setSnapshot] =
    useState<ResourceManagerExternalLogicSnapshot | null>(null);
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const refreshOwnerRef = useRef<ProjectionRefreshOwner | null>(null);
  const reload = useCallback(
    () => refreshOwnerRef.current?.refresh() ?? Promise.resolve(),
    [],
  );

  useEffect(() => {
    if (!enabled) return;
    const refreshOwner = createProjectionRefreshOwner({
      load: async () => (await runtime.loadExternalLogic()).snapshot,
      commit: setSnapshot,
      fail: (cause) => onErrorRef.current?.(cause),
    });
    refreshOwnerRef.current = refreshOwner;
    setSnapshot(null);

    void refreshOwner.refresh();
    const disposeListener = registerOwnedListener(
      () =>
        listenResourceManagerExternalIndexChanged(() => {
          void refreshOwner.refresh();
        }),
      (cause) => onErrorRef.current?.(cause),
    );

    return () => {
      disposeListener();
      refreshOwner.dispose();
      refreshOwnerRef.current = null;
    };
  }, [enabled, runtime]);

  return { snapshot, setSnapshot, reload } as const;
}

function sortedFolders(
  folders: readonly ResourceManagerLogicFolderSummary[],
): readonly ResourceManagerLogicFolderSummary[] {
  return [...folders].sort(
    (left, right) =>
      nameCollator.compare(left.name, right.name) ||
      left.folder_id - right.folder_id,
  );
}

function sortedPackages(
  resources: readonly ResourceManagerLogicPackageSummary[],
): readonly ResourceManagerLogicPackageSummary[] {
  return [...resources].sort(
    (left, right) =>
      nameCollator.compare(left.display_name, right.display_name) ||
      left.resource_id - right.resource_id,
  );
}

function logicFilterMatches(label: string, filterText: string): boolean {
  return (
    filterText === "" ||
    label.toLocaleLowerCase().includes(filterText.toLocaleLowerCase())
  );
}

function externalLogicEntryKey(
  entry: Readonly<{ module_id: string; external_resource_id: number }>,
): string {
  return `${entry.module_id}:${entry.external_resource_id}`;
}

function logicSearchGroupKey(resourceId: number, groupIndex: number): string {
  return `${resourceId}:${groupIndex}`;
}

export function buildResourceLogicSearchProjection({
  query,
  folders,
  packages,
  packageTrees,
  externalSnapshot,
  packageScanLimited = false,
}: Readonly<{
  query: string;
  folders: readonly ResourceManagerLogicFolder[];
  packages: readonly ResourceManagerLogicPackageSummary[];
  packageTrees: readonly ResourceManagerLogicPackageTree[];
  externalSnapshot: ResourceManagerExternalLogicSnapshot | null;
  packageScanLimited?: boolean;
}>): ResourceLogicSearchProjection {
  const normalizedQuery = query.trim().toLocaleLowerCase();
  const visibleFolderIds = new Set<number>();
  const expandedFolderIds = new Set<number>();
  const visiblePackageIds = new Set<number>();
  const expandedPackageIds = new Set<number>();
  const fullPackageIds = new Set<number>();
  const visibleRootItemIds = new Map<number, ReadonlySet<string>>();
  const visibleGroupKeys = new Set<string>();
  const expandedGroupKeys = new Set<string>();
  const fullGroupKeys = new Set<string>();
  const visibleGroupItemIds = new Map<string, ReadonlySet<string>>();
  const visibleExternalCollectionKeys = new Set<string>();
  const expandedExternalCollectionKeys = new Set<string>();
  const fullExternalCollectionKeys = new Set<string>();
  const visibleExternalItemKeys = new Set<string>();
  const folderById = new Map(
    folders.map((folder) => [folder.folder_id, folder]),
  );
  const packagesByFolder = new Map<
    number | null,
    ResourceManagerLogicPackageSummary[]
  >();
  for (const resource of packages) {
    const bucket = packagesByFolder.get(resource.folder_id) ?? [];
    bucket.push(resource);
    packagesByFolder.set(resource.folder_id, bucket);
  }
  const externalByFolder = buildExternalLogicDirectoryIndex(externalSnapshot);
  const autoExpandedKeys = new Set<string>();
  let limited = packageScanLimited;
  let matched = false;
  let showUnclassified = false;
  let expandUnclassified = false;

  const matches = (label: string) =>
    normalizedQuery !== "" &&
    label.toLocaleLowerCase().includes(normalizedQuery);
  const allowAutoExpand = (key: string): boolean => {
    if (autoExpandedKeys.has(key)) return true;
    if (autoExpandedKeys.size >= LOGIC_SEARCH_AUTO_EXPAND_LIMIT) {
      limited = true;
      return false;
    }
    autoExpandedKeys.add(key);
    return true;
  };
  const addFolderPath = (folderId: number): void => {
    const reversed: number[] = [];
    const visited = new Set<number>();
    let current: number | null = folderId;
    while (current !== null && !visited.has(current)) {
      visited.add(current);
      reversed.push(current);
      current = folderById.get(current)?.parent_folder_id ?? null;
    }
    const path = reversed.reverse();
    for (const id of path) visibleFolderIds.add(id);
    for (const id of path) {
      if (allowAutoExpand(`folder:${id}`)) expandedFolderIds.add(id);
    }
  };
  const addExternalFolderPath = (folderId: number | null): void => {
    if (folderId === null) {
      showUnclassified = true;
      if (allowAutoExpand("builtin:unclassified")) expandUnclassified = true;
      return;
    }
    addFolderPath(folderId);
  };
  const addDirectoryContents = (folderId: number | null): void => {
    if (folderId === null) {
      showUnclassified = true;
      expandUnclassified = true;
    }
    for (const folder of folders) {
      if (folder.parent_folder_id === folderId) {
        visibleFolderIds.add(folder.folder_id);
      }
    }
    for (const resource of packagesByFolder.get(folderId) ?? []) {
      visiblePackageIds.add(resource.resource_id);
    }
    const externalBucket = externalByFolder.get(folderId);
    for (const collection of externalBucket?.collections ?? []) {
      visibleExternalCollectionKeys.add(externalLogicEntryKey(collection));
    }
    for (const item of externalBucket?.looseItems ?? []) {
      visibleExternalItemKeys.add(externalLogicEntryKey(item));
    }
  };
  const addPackagePath = (
    resource: ResourceManagerLogicPackageSummary,
    showAllChildren: boolean,
  ): boolean => {
    visiblePackageIds.add(resource.resource_id);
    if (resource.folder_id === null) addExternalFolderPath(null);
    else addFolderPath(resource.folder_id);
    if (!resource.has_items) return false;
    if (!allowAutoExpand(`package:${resource.resource_id}`)) return false;
    expandedPackageIds.add(resource.resource_id);
    if (showAllChildren) fullPackageIds.add(resource.resource_id);
    return true;
  };

  if (matches("资源根目录")) {
    matched = true;
    showUnclassified = true;
    for (const folder of folders) {
      if (folder.parent_folder_id === null) {
        visibleFolderIds.add(folder.folder_id);
      }
    }
  }
  if (matches("未分类")) {
    matched = true;
    showUnclassified = true;
    if (allowAutoExpand("builtin:unclassified")) expandUnclassified = true;
    addDirectoryContents(null);
  }

  for (const folder of folders) {
    if (!matches(folder.name)) continue;
    matched = true;
    addFolderPath(folder.folder_id);
    if (expandedFolderIds.has(folder.folder_id)) {
      addDirectoryContents(folder.folder_id);
    }
  }

  const packageById = new Map(
    packages.map((resource) => [resource.resource_id, resource]),
  );
  for (const resource of packages) {
    const label =
      resource.display_name || `未命名资源包 ${resource.resource_id}`;
    if (!matches(label)) continue;
    matched = true;
    addPackagePath(resource, true);
  }

  for (const tree of packageTrees) {
    const resource = packageById.get(tree.resource_id);
    if (resource === undefined || fullPackageIds.has(tree.resource_id))
      continue;
    const matchingRootItems = tree.root_items.filter((item) =>
      matches(item.display_name || `未命名资源项 ${item.item_id}`),
    );
    const matchingGroups = tree.groups.flatMap((group, groupIndex) => {
      const key = logicSearchGroupKey(tree.resource_id, groupIndex);
      const groupMatches = matches(group.display_name || "未命名包含组");
      const matchingItems = group.items.filter((item) =>
        matches(item.display_name || `未命名资源项 ${item.item_id}`),
      );
      return groupMatches || matchingItems.length > 0
        ? [{ key, groupMatches, matchingItems }]
        : [];
    });
    if (matchingRootItems.length === 0 && matchingGroups.length === 0) continue;
    matched = true;
    if (!addPackagePath(resource, false)) continue;
    if (matchingRootItems.length > 0) {
      visibleRootItemIds.set(
        tree.resource_id,
        new Set(matchingRootItems.map((item) => item.item_id)),
      );
    }
    for (const group of matchingGroups) {
      visibleGroupKeys.add(group.key);
      expandedGroupKeys.add(group.key);
      if (group.groupMatches) fullGroupKeys.add(group.key);
      else {
        visibleGroupItemIds.set(
          group.key,
          new Set(group.matchingItems.map((item) => item.item_id)),
        );
      }
    }
  }

  for (const collection of externalSnapshot?.collections ?? []) {
    const key = externalLogicEntryKey(collection);
    const collectionMatches = matches(
      collection.display_name || `外部合集 ${collection.external_resource_id}`,
    );
    const matchingItems = collection.items.filter((item) =>
      matches(item.display_name || `外部资源 ${item.external_resource_id}`),
    );
    if (!collectionMatches && matchingItems.length === 0) continue;
    matched = true;
    visibleExternalCollectionKeys.add(key);
    addExternalFolderPath(collection.folder_id ?? null);
    if (!allowAutoExpand(`external:${key}`)) continue;
    expandedExternalCollectionKeys.add(key);
    if (collectionMatches) fullExternalCollectionKeys.add(key);
    else {
      for (const item of matchingItems) {
        visibleExternalItemKeys.add(externalLogicEntryKey(item));
      }
    }
  }
  for (const item of externalSnapshot?.loose_items ?? []) {
    if (
      !matches(item.display_name || `外部资源 ${item.external_resource_id}`)
    ) {
      continue;
    }
    matched = true;
    visibleExternalItemKeys.add(externalLogicEntryKey(item));
    addExternalFolderPath(item.folder_id ?? null);
  }

  return {
    query: query.trim(),
    visibleFolderIds,
    expandedFolderIds,
    visiblePackageIds,
    expandedPackageIds,
    fullPackageIds,
    visibleRootItemIds,
    visibleGroupKeys,
    expandedGroupKeys,
    fullGroupKeys,
    visibleGroupItemIds,
    visibleExternalCollectionKeys,
    expandedExternalCollectionKeys,
    fullExternalCollectionKeys,
    visibleExternalItemKeys,
    showUnclassified,
    expandUnclassified,
    hasMatches: matched,
    limited,
  };
}

type LogicSearchSourceState = Readonly<{
  key: string;
  folders: readonly ResourceManagerLogicFolder[];
  loading: boolean;
  packageScanLimited: boolean;
  error: unknown | null;
}>;

function observedLogicFolders(
  snapshot: ReturnType<ResourceLogicStore["getSnapshot"]>,
): readonly ResourceManagerLogicFolder[] {
  const folders = new Map<number, ResourceManagerLogicFolder>();
  for (const state of snapshot.directories.values()) {
    const data = state.data;
    if (data === null) continue;
    for (const folder of data.breadcrumbs) {
      folders.set(folder.folder_id, folder);
    }
    if (data.current_folder !== null) {
      folders.set(data.current_folder.folder_id, data.current_folder);
    }
    for (const folder of data.folders) {
      folders.set(folder.folder_id, {
        folder_id: folder.folder_id,
        parent_folder_id: folder.parent_folder_id,
        name: folder.name,
      });
    }
  }
  return [...folders.values()];
}

function observedLogicPackages(
  snapshot: ReturnType<ResourceLogicStore["getSnapshot"]>,
): readonly ResourceManagerLogicPackageSummary[] {
  const packages = new Map<number, ResourceManagerLogicPackageSummary>();
  const all = snapshot.directories.get("all")?.data?.packages;
  if (all !== undefined) return all;
  for (const state of snapshot.directories.values()) {
    for (const resource of state.data?.packages ?? []) {
      packages.set(resource.resource_id, resource);
    }
  }
  return [...packages.values()];
}

function useResourceLogicSearchSource(
  runtime: ResourceManagerRuntimePort,
  store: ResourceLogicStore,
  invalidationEpoch: number,
  query: string,
): LogicSearchSourceState {
  const key = query.trim().toLocaleLowerCase();
  const [state, setState] = useState<LogicSearchSourceState>({
    key: "",
    folders: [],
    loading: false,
    packageScanLimited: false,
    error: null,
  });

  useEffect(() => {
    if (key === "") {
      setState({
        key: "",
        folders: [],
        loading: false,
        packageScanLimited: false,
        error: null,
      });
      return;
    }
    let cancelled = false;
    const sourceEpoch = invalidationEpoch;
    setState({
      key,
      folders: [],
      loading: true,
      packageScanLimited: false,
      error: null,
    });
    void Promise.all([
      runtime.loadLogicFolderCatalog(),
      store.loadDirectory({ kind: "all" }),
    ])
      .then(async ([catalog, all]) => {
        if (
          cancelled ||
          store.getSnapshot().invalidationEpoch !== sourceEpoch
        ) {
          return;
        }
        const candidates = all.packages.filter(
          (resource) => resource.has_items,
        );
        const directMatches = candidates.filter((resource) =>
          logicFilterMatches(resource.display_name, key),
        );
        const cachedIds = new Set(
          [...store.getSnapshot().packageTrees.entries()]
            .filter(([, loadState]) => loadState.data !== null)
            .map(([resourceId]) => resourceId),
        );
        const orderedIds = new Set<number>();
        for (const resource of [...directMatches, ...candidates]) {
          if (!cachedIds.has(resource.resource_id)) {
            orderedIds.add(resource.resource_id);
          }
        }
        const targets = [...orderedIds].slice(
          0,
          LOGIC_SEARCH_PACKAGE_SCAN_LIMIT,
        );
        const packageScanLimited = orderedIds.size > targets.length;
        setState({
          key,
          folders: catalog.folders,
          loading: targets.length > 0,
          packageScanLimited,
          error: null,
        });
        for (
          let offset = 0;
          offset < targets.length;
          offset += LOGIC_SEARCH_LOAD_CONCURRENCY
        ) {
          if (
            cancelled ||
            store.getSnapshot().invalidationEpoch !== sourceEpoch
          ) {
            return;
          }
          await Promise.all(
            targets
              .slice(offset, offset + LOGIC_SEARCH_LOAD_CONCURRENCY)
              .map((resourceId) =>
                store.loadPackageTree(resourceId).catch(() => undefined),
              ),
          );
        }
        if (
          cancelled ||
          store.getSnapshot().invalidationEpoch !== sourceEpoch
        ) {
          return;
        }
        setState({
          key,
          folders: catalog.folders,
          loading: false,
          packageScanLimited,
          error: null,
        });
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setState({
          key,
          folders: [],
          loading: false,
          packageScanLimited: false,
          error,
        });
      });
    return () => {
      cancelled = true;
    };
  }, [invalidationEpoch, key, runtime, store]);

  return state.key === key
    ? state
    : {
        key,
        folders: [],
        loading: key !== "",
        packageScanLimited: false,
        error: null,
      };
}

export function moveExternalLogicSnapshot(
  snapshot: ResourceManagerExternalLogicSnapshot,
  moduleId: string,
  externalResourceId: number,
  folderId: number | null,
): ResourceManagerExternalLogicSnapshot {
  const matches = (
    entry: Readonly<{ module_id: string; external_resource_id: number }>,
  ) =>
    entry.module_id === moduleId &&
    entry.external_resource_id === externalResourceId;
  for (
    let collectionIndex = 0;
    collectionIndex < snapshot.collections.length;
    collectionIndex += 1
  ) {
    const collection = snapshot.collections[collectionIndex];
    if (collection === undefined) continue;
    if (!matches(collection)) continue;
    const collections = [...snapshot.collections];
    collections[collectionIndex] = {
      ...collection,
      folder_id: folderId,
    };
    return { collections, loose_items: snapshot.loose_items };
  }
  return snapshot;
}

export function externalLogicCollectionCanOpen(
  collection: ResourceManagerExternalLogicCollection,
): boolean {
  return collection.items.length > 0;
}

export function externalLogicCollectionCanUse(
  collection: ResourceManagerExternalLogicCollection,
): boolean {
  return (
    collection.usage_pipeline !== null &&
    collection.usage_pipeline !== undefined
  );
}

function externalLogicCollectionAsItem(
  collection: ResourceManagerExternalLogicCollection,
): ResourceManagerExternalLogicItem {
  return {
    external_resource_id: collection.external_resource_id,
    folder_id: collection.folder_id ?? null,
    display_name: collection.display_name,
    module_id: collection.module_id,
    remote_status: "active",
    canonical_url: collection.canonical_url ?? null,
    usage_pipeline: collection.usage_pipeline ?? null,
  };
}

function externalLogicFolderId(
  snapshot: ResourceManagerExternalLogicSnapshot,
  moduleId: string,
  externalResourceId: number,
): number | null | undefined {
  for (const collection of snapshot.collections) {
    if (
      collection.module_id === moduleId &&
      collection.external_resource_id === externalResourceId
    ) {
      return collection.folder_id;
    }
  }
  return undefined;
}

function directoryLabel(directory: ResourceManagerLogicDirectoryRef): string {
  switch (directory.kind) {
    case "root":
      return "资源根目录";
    case "all":
      return "全部资源";
    case "unclassified":
      return "未分类";
    case "folder":
      return "逻辑文件夹";
  }
}

function logicTargetSelector(target: ResourceManagerLogicTarget) {
  return {
    resource_id: target.resource_id,
    item_id: target.kind === "item" ? target.item_id : null,
  };
}

function readDragPayload(
  event: DragEvent<HTMLElement>,
): LogicDragPayload | null {
  const raw = event.dataTransfer.getData(LOGIC_DRAG_MIME);
  if (raw === "") return null;
  try {
    const parsed = JSON.parse(raw) as Partial<LogicDragPayload>;
    if (
      parsed.kind === "folder" &&
      typeof parsed.folderId === "number" &&
      Number.isSafeInteger(parsed.folderId)
    ) {
      return { kind: "folder", folderId: parsed.folderId };
    }
    if (
      parsed.kind === "package" &&
      typeof parsed.resourceId === "number" &&
      Number.isSafeInteger(parsed.resourceId) &&
      (parsed.folderId === null ||
        (typeof parsed.folderId === "number" &&
          Number.isSafeInteger(parsed.folderId)))
    ) {
      return {
        kind: "package",
        resourceId: parsed.resourceId,
        folderId: parsed.folderId,
      };
    }
    if (
      parsed.kind === "external" &&
      typeof parsed.moduleId === "string" &&
      parsed.moduleId.length > 0 &&
      typeof parsed.externalResourceId === "number" &&
      Number.isSafeInteger(parsed.externalResourceId)
    ) {
      return {
        kind: "external",
        moduleId: parsed.moduleId,
        externalResourceId: parsed.externalResourceId,
      };
    }
  } catch {
    return null;
  }
  return null;
}

function beginDrag(event: DragEvent<HTMLElement>, payload: LogicDragPayload) {
  event.dataTransfer.effectAllowed = "move";
  event.dataTransfer.setData(LOGIC_DRAG_MIME, JSON.stringify(payload));
}

function focusAdjacentTreeRow(
  event: KeyboardEvent<HTMLElement>,
  direction: -1 | 1,
) {
  const tree = event.currentTarget.closest('[role="tree"]');
  if (tree === null) return;
  const rows = [
    ...tree.querySelectorAll<HTMLElement>('[role="treeitem"]'),
  ].filter((row) => row.offsetParent !== null);
  const current = rows.indexOf(event.currentTarget);
  const next = rows[current + direction];
  if (next === undefined) return;
  event.preventDefault();
  next.focus();
}

function menuCoordinates(event: MouseEvent<HTMLElement>) {
  const rect = event.currentTarget.getBoundingClientRect();
  const document = event.currentTarget.ownerDocument;
  const viewport = document.documentElement;
  const window = document.defaultView;
  const viewportWidth = window?.innerWidth ?? viewport.clientWidth;
  const viewportHeight = window?.innerHeight ?? viewport.clientHeight;
  const clientX = Number.isFinite(event.clientX) ? event.clientX : 0;
  const clientY = Number.isFinite(event.clientY) ? event.clientY : 0;
  const requestedX = clientX === 0 ? rect.right : clientX;
  const requestedY = clientY === 0 ? rect.bottom : clientY;
  return {
    x: Math.max(
      CONTEXT_MENU_VIEWPORT_GAP,
      Math.min(
        requestedX,
        viewportWidth - CONTEXT_MENU_MAX_WIDTH - CONTEXT_MENU_VIEWPORT_GAP,
      ),
    ),
    y: Math.max(
      CONTEXT_MENU_VIEWPORT_GAP,
      Math.min(
        requestedY,
        viewportHeight - CONTEXT_MENU_MAX_HEIGHT - CONTEXT_MENU_VIEWPORT_GAP,
      ),
    ),
  };
}

function LogicRow({
  nodeKey,
  depth,
  expanded,
  expandable,
  selected,
  icon,
  label,
  menuLabel,
  draggable,
  onToggle,
  onSelect,
  onActivate,
  onMenu,
  onDragStart,
  onDragOver,
  onDrop,
  onKeyCommand,
}: Readonly<{
  nodeKey: string;
  depth: number;
  expanded?: boolean | undefined;
  expandable?: boolean | undefined;
  selected?: boolean | undefined;
  icon?: ReactNode | undefined;
  label: string;
  menuLabel?: string | undefined;
  draggable?: boolean | undefined;
  onToggle?: (() => void) | undefined;
  onSelect?: (() => void) | undefined;
  onActivate?: (() => void) | undefined;
  onMenu?: ((event: MouseEvent<HTMLElement>) => void) | undefined;
  onDragStart?: ((event: DragEvent<HTMLElement>) => void) | undefined;
  onDragOver?: ((event: DragEvent<HTMLElement>) => void) | undefined;
  onDrop?: ((event: DragEvent<HTMLElement>) => void) | undefined;
  onKeyCommand?: ((key: string) => void) | undefined;
}>) {
  const selection = useContext(LogicTreeSelectionContext);
  const rowSelected = selected ?? selection.selectedKey === nodeKey;
  return (
    <div
      className="resource-logic__row"
      role="treeitem"
      aria-expanded={expandable ? expanded : undefined}
      aria-selected={rowSelected}
      data-depth={depth}
      tabIndex={0}
      draggable={draggable}
      title={label}
      style={{ "--resource-logic-depth": depth } as CSSProperties}
      onClick={() => {
        selection.select(nodeKey);
        onSelect?.();
      }}
      onDoubleClick={onActivate}
      onContextMenu={(event) => {
        if (onMenu === undefined) return;
        event.preventDefault();
        event.stopPropagation();
        onMenu(event);
      }}
      onDragStart={onDragStart}
      onDragOver={onDragOver}
      onDrop={onDrop}
      {...effectAttributes("press_feedback")}
      onKeyDown={(event) => {
        if (event.key === "ArrowUp") focusAdjacentTreeRow(event, -1);
        if (event.key === "ArrowDown") focusAdjacentTreeRow(event, 1);
        if (event.key === "Enter") onActivate?.();
        if (event.key === "ArrowRight" && expandable && !expanded) onToggle?.();
        if (event.key === "ArrowLeft" && expandable && expanded) onToggle?.();
        if (event.key === "F2" || event.key === "Delete") {
          onKeyCommand?.(event.key);
        }
        if (event.key === "F10" && event.shiftKey) {
          event.preventDefault();
          onMenu?.(event as unknown as MouseEvent<HTMLElement>);
        }
      }}
    >
      {expandable ? (
        <button
          className="resource-logic__disclosure"
          type="button"
          aria-label={expanded ? `折叠${label}` : `展开${label}`}
          aria-expanded={expanded}
          onClick={(event) => {
            event.stopPropagation();
            onToggle?.();
          }}
          {...effectAttributes("press_feedback")}
        >
          {expanded ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        </button>
      ) : (
        <span className="resource-logic__disclosure" aria-hidden="true" />
      )}
      <span className="resource-logic__icon" aria-hidden={icon === undefined}>
        {icon}
      </span>
      <span className="resource-logic__name">{label}</span>
      {onMenu === undefined ? (
        <span className="resource-logic__menu-spacer" />
      ) : (
        <button
          className="resource-logic__menu-button"
          type="button"
          aria-label={menuLabel ?? `${label}菜单`}
          title={menuLabel ?? `${label}菜单`}
          onClick={(event) => {
            event.stopPropagation();
            onMenu(event);
          }}
          {...effectAttributes("press_feedback")}
        >
          <MoreHorizontal size={16} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

function PackageBranch({
  runtime,
  store,
  resource,
  depth,
  editable,
  commands,
  onMenu,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  resource: ResourceManagerLogicPackageSummary;
  depth: number;
  editable: boolean;
  commands: TreeCommands;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const expansion = useContext(LogicTreeExpansionContext);
  const search = useContext(LogicTreeSearchContext);
  const searchProjection = search.projection;
  const packageKey = `package:${resource.resource_id}`;
  const searchDefault =
    searchProjection?.expandedPackageIds.has(resource.resource_id) === true;
  const expanded = expansion.isExpanded(packageKey, searchDefault);
  const togglePackage = () => expansion.toggle(packageKey, searchDefault);
  const treeState = store.getSnapshot().packageTrees.get(resource.resource_id);
  const [visibleChildLimit, setVisibleChildLimit] = useState(
    LOGIC_NESTED_BATCH_SIZE,
  );
  const packageTree = treeState?.data;
  const showFullPackage =
    searchProjection === null ||
    searchProjection.fullPackageIds.has(resource.resource_id);
  const rootItems = showFullPackage
    ? (packageTree?.root_items ?? [])
    : (packageTree?.root_items.filter((item) =>
        searchProjection.visibleRootItemIds
          .get(resource.resource_id)
          ?.has(item.item_id),
      ) ?? []);
  const groups = (packageTree?.groups ?? [])
    .map((group, index) => ({ group, index }))
    .filter(
      ({ index }) =>
        showFullPackage ||
        searchProjection.visibleGroupKeys.has(
          logicSearchGroupKey(resource.resource_id, index),
        ),
    );
  const visibleRootItems = rootItems.slice(0, visibleChildLimit) ?? [];
  const visibleGroups = groups.slice(
    0,
    Math.max(0, visibleChildLimit - visibleRootItems.length),
  );
  const packageChildCount = rootItems.length + groups.length;
  const invalidationEpoch = store.getSnapshot().invalidationEpoch;

  // biome-ignore lint/correctness/useExhaustiveDependencies: invalidationEpoch deliberately reloads the package tree after cache invalidation.
  useEffect(() => {
    if (!expanded || !resource.has_items) return;
    void store.loadPackageTree(resource.resource_id).catch(() => undefined);
  }, [
    expanded,
    resource.has_items,
    resource.resource_id,
    store,
    invalidationEpoch,
  ]);

  return (
    <>
      <LogicRow
        nodeKey={`package:${resource.resource_id}`}
        depth={depth}
        expandable={resource.has_items}
        expanded={expanded}
        icon={<Package size={16} aria-label="本地资源包" />}
        label={resource.display_name || `未命名资源包 ${resource.resource_id}`}
        draggable={editable}
        onToggle={togglePackage}
        onActivate={() => {
          if (resource.has_items) togglePackage();
        }}
        onMenu={(event) => {
          const coordinates = menuCoordinates(event);
          onMenu({ kind: "package", resource, ...coordinates });
        }}
        onDragStart={(event) =>
          beginDrag(event, {
            kind: "package",
            resourceId: resource.resource_id,
            folderId: resource.folder_id,
          })
        }
        onKeyCommand={(key) => {
          if (key === "Delete" && resource.folder_id !== null) {
            commands.returnPackageToUnclassified?.(resource);
          }
        }}
      />
      {!expanded || !resource.has_items ? null : treeState?.loading &&
        treeState.data === null ? (
        <p
          className="resource-logic__inline-state"
          style={{ marginLeft: 32 + depth * 18 }}
        >
          正在读取资源项
        </p>
      ) : treeState?.error !== null &&
        treeState?.error !== undefined &&
        treeState.data === null ? (
        <p
          className="resource-logic__inline-state resource-logic__inline-state--error"
          role="alert"
          style={{ marginLeft: 32 + depth * 18 }}
        >
          {resourceLogicErrorLabel(treeState.error, "资源包暂时无法展开")}
        </p>
      ) : treeState?.data === null || treeState?.data === undefined ? null : (
        <>
          {visibleRootItems.map((item) => (
            <ItemRow
              key={item.item_id}
              runtime={runtime}
              resourceId={resource.resource_id}
              item={item}
              depth={depth + 1}
              onMenu={onMenu}
            />
          ))}
          {visibleGroups.map(({ group, index }) => {
            const searchGroupKey = logicSearchGroupKey(
              resource.resource_id,
              index,
            );
            const groupKey = `group:${searchGroupKey}`;
            const groupSearchDefault =
              searchProjection?.fullPackageIds.has(resource.resource_id) ===
                true ||
              searchProjection?.expandedGroupKeys.has(searchGroupKey) === true;
            const groupExpanded = expansion.isExpanded(
              groupKey,
              groupSearchDefault,
            );
            const visibleItemIds =
              searchProjection === null ||
              searchProjection.fullGroupKeys.has(searchGroupKey)
                ? null
                : (searchProjection.visibleGroupItemIds.get(searchGroupKey) ??
                  new Set<string>());
            return (
              <SourceGroupBranch
                key={`${group.display_name}:${index}`}
                runtime={runtime}
                groupKey={groupKey}
                resourceId={resource.resource_id}
                group={group}
                depth={depth + 1}
                expanded={groupExpanded}
                onToggle={() => expansion.toggle(groupKey, groupSearchDefault)}
                onMenu={onMenu}
                visibleItemIds={visibleItemIds}
              />
            );
          })}
          {packageChildCount > visibleChildLimit ? (
            <button
              type="button"
              className="resource-logic__load-more"
              onClick={() =>
                setVisibleChildLimit(
                  (current) => current + LOGIC_NESTED_BATCH_SIZE,
                )
              }
              {...effectAttributes("press_feedback")}
            >
              显示更多包内项目
            </button>
          ) : null}
          {treeState.data.root_items.length === 0 &&
          treeState.data.groups.length === 0 ? (
            <p
              className="resource-logic__inline-state"
              style={{ marginLeft: 32 + depth * 18 }}
            >
              包内没有可显示的资源项
            </p>
          ) : null}
        </>
      )}
    </>
  );
}

function SourceGroupBranch({
  runtime,
  groupKey,
  resourceId,
  group,
  depth,
  expanded,
  onToggle,
  onMenu,
  visibleItemIds,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  groupKey: string;
  resourceId: number;
  group: ResourceManagerLogicSourceGroupSummary;
  depth: number;
  expanded: boolean;
  onToggle: () => void;
  onMenu: (menu: LogicMenuState) => void;
  visibleItemIds: ReadonlySet<string> | null;
}>) {
  const [visibleItemLimit, setVisibleItemLimit] = useState(
    LOGIC_NESTED_BATCH_SIZE,
  );
  const visibleItems =
    visibleItemIds === null
      ? group.items
      : group.items.filter((item) => visibleItemIds.has(item.item_id));
  return (
    <>
      <LogicRow
        nodeKey={`group:${groupKey}`}
        depth={depth}
        expandable={visibleItems.length > 0}
        expanded={expanded}
        label={group.display_name || "未命名包含组"}
        onToggle={onToggle}
        onActivate={onToggle}
      />
      {!expanded
        ? null
        : visibleItems
            .slice(0, visibleItemLimit)
            .map((item) => (
              <ItemRow
                key={item.item_id}
                runtime={runtime}
                resourceId={resourceId}
                item={item}
                depth={depth + 1}
                onMenu={onMenu}
              />
            ))}
      {!expanded || visibleItems.length <= visibleItemLimit ? null : (
        <button
          type="button"
          className="resource-logic__load-more"
          onClick={() =>
            setVisibleItemLimit((current) => current + LOGIC_NESTED_BATCH_SIZE)
          }
          {...effectAttributes("press_feedback")}
        >
          显示更多分组项目
        </button>
      )}
    </>
  );
}

function ItemRow({
  runtime,
  resourceId,
  item,
  depth,
  onMenu,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  resourceId: number;
  item: ResourceManagerLogicItemSummary;
  depth: number;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const activation = useContext(LogicTreeActivationContext);
  return (
    <LogicRow
      nodeKey={`item:${resourceId}:${item.item_id}`}
      depth={depth}
      icon={
        <ResourceItemIcon
          descriptor={resourceItemIconDescriptor(null, item.icon)}
          runtime={runtime}
          entryId={item.entry_id}
          itemId={item.item_id}
          size={16}
        />
      }
      label={item.display_name || `未命名资源项 ${item.item_id}`}
      onActivate={() =>
        void activation.activateLocal?.(resourceId, item.item_id)
      }
      onMenu={(event) => {
        const coordinates = menuCoordinates(event);
        onMenu({ kind: "item", resourceId, item, ...coordinates });
      }}
    />
  );
}

function FolderBranch({
  runtime,
  store,
  invalidationEpoch,
  externalSnapshot,
  folder,
  depth,
  selectedDirectory,
  editable,
  commands,
  onActivateDirectory,
  onMenu,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  invalidationEpoch: number;
  externalSnapshot: ResourceManagerExternalLogicSnapshot | null;
  folder: ResourceManagerLogicFolderSummary;
  depth: number;
  selectedDirectory: ResourceManagerLogicDirectoryRef;
  editable: boolean;
  commands: TreeCommands;
  onActivateDirectory?:
    | ((directory: ResourceManagerLogicDirectoryRef) => void)
    | undefined;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const expansion = useContext(LogicTreeExpansionContext);
  const search = useContext(LogicTreeSearchContext);
  const folderKey = `folder:${folder.folder_id}`;
  const searchDefault =
    search.projection?.expandedFolderIds.has(folder.folder_id) === true;
  const expanded = expansion.isExpanded(folderKey, searchDefault);
  const toggleFolder = () => expansion.toggle(folderKey, searchDefault);
  const directory = useMemo<ResourceManagerLogicDirectoryRef>(
    () => ({ kind: "folder", folder_id: folder.folder_id }),
    [folder.folder_id],
  );
  const hasChildren = folder.child_folder_count > 0 || folder.package_count > 0;

  return (
    <>
      <LogicRow
        nodeKey={`folder:${folder.folder_id}`}
        depth={depth}
        expandable={hasChildren}
        expanded={expanded}
        icon={<Folder size={16} />}
        label={folder.name}
        draggable={editable}
        onToggle={toggleFolder}
        onActivate={() => onActivateDirectory?.(directory)}
        onMenu={
          editable
            ? (event) => {
                const coordinates = menuCoordinates(event);
                onMenu({ kind: "folder", folder, ...coordinates });
              }
            : undefined
        }
        onDragStart={(event) =>
          beginDrag(event, { kind: "folder", folderId: folder.folder_id })
        }
        onDragOver={(event) => {
          if (!editable) return;
          event.preventDefault();
          event.dataTransfer.dropEffect = "move";
        }}
        onDrop={(event) => {
          if (!editable) return;
          event.preventDefault();
          event.stopPropagation();
          const payload = readDragPayload(event);
          if (payload?.kind === "folder") {
            commands.dropFolder?.(payload.folderId, folder.folder_id);
          }
          if (payload?.kind === "package") {
            commands.dropPackage?.(
              payload.resourceId,
              folder.folder_id,
              payload.folderId,
            );
          }
          if (payload?.kind === "external") {
            commands.dropExternalPackage?.(
              payload.moduleId,
              payload.externalResourceId,
              folder.folder_id,
            );
          }
        }}
        onKeyCommand={(key) => {
          if (key === "F2") commands.renameFolder?.(folder);
          if (key === "Delete") commands.deleteFolder?.(folder);
        }}
      />
      {!expanded || !hasChildren ? null : (
        <DirectoryChildren
          runtime={runtime}
          store={store}
          invalidationEpoch={invalidationEpoch}
          externalSnapshot={externalSnapshot}
          directory={directory}
          depth={depth + 1}
          selectedDirectory={selectedDirectory}
          editable={editable}
          commands={commands}
          onActivateDirectory={onActivateDirectory}
          onMenu={onMenu}
        />
      )}
    </>
  );
}

function BuiltinBranch({
  runtime,
  store,
  invalidationEpoch,
  directory,
  externalSnapshot,
  depth,
  selectedDirectory,
  editable,
  commands,
  onActivateDirectory,
  onMenu,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  invalidationEpoch: number;
  externalSnapshot: ResourceManagerExternalLogicSnapshot | null;
  directory: Extract<
    ResourceManagerLogicDirectoryRef,
    { kind: "all" | "unclassified" }
  >;
  depth: number;
  selectedDirectory: ResourceManagerLogicDirectoryRef;
  editable: boolean;
  commands: TreeCommands;
  onActivateDirectory?:
    | ((directory: ResourceManagerLogicDirectoryRef) => void)
    | undefined;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const expansion = useContext(LogicTreeExpansionContext);
  const search = useContext(LogicTreeSearchContext);
  const builtinKey = `builtin:${directory.kind}`;
  const searchDefault =
    directory.kind === "unclassified" &&
    search.projection?.expandUnclassified === true;
  const expanded = expansion.isExpanded(builtinKey, searchDefault);
  const toggleBuiltin = () => expansion.toggle(builtinKey, searchDefault);
  return (
    <>
      <LogicRow
        nodeKey={directory.kind}
        depth={depth}
        expandable
        expanded={expanded}
        label={directoryLabel(directory)}
        onToggle={toggleBuiltin}
        onActivate={() => onActivateDirectory?.(directory)}
        onDragOver={(event) => {
          if (!editable || directory.kind !== "unclassified") return;
          event.preventDefault();
          event.dataTransfer.dropEffect = "move";
        }}
        onDrop={(event) => {
          if (!editable || directory.kind !== "unclassified") return;
          event.preventDefault();
          const payload = readDragPayload(event);
          if (payload?.kind === "package") {
            commands.dropPackage?.(payload.resourceId, null, payload.folderId);
          }
          if (payload?.kind === "external") {
            commands.dropExternalPackage?.(
              payload.moduleId,
              payload.externalResourceId,
              null,
            );
          }
        }}
      />
      {!expanded ? null : (
        <DirectoryChildren
          runtime={runtime}
          store={store}
          invalidationEpoch={invalidationEpoch}
          externalSnapshot={externalSnapshot}
          directory={directory}
          depth={depth + 1}
          selectedDirectory={selectedDirectory}
          editable={editable}
          commands={commands}
          onActivateDirectory={onActivateDirectory}
          onMenu={onMenu}
        />
      )}
      {!expanded ||
      directory.kind !== "unclassified" ||
      externalSnapshot === null ? null : (
        <ExternalDirectoryBranches
          folderId={null}
          depth={depth + 1}
          editable={editable}
          onMenu={onMenu}
        />
      )}
    </>
  );
}

function ExternalDirectoryBranches({
  folderId,
  depth,
  editable,
  onMenu,
}: Readonly<{
  folderId: number | null;
  depth: number;
  editable: boolean;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const directoryIndex = useContext(ExternalLogicDirectoryIndexContext);
  const search = useContext(LogicTreeSearchContext);
  const projection = search.projection;
  const bucket = directoryIndex.get(folderId) ?? EMPTY_EXTERNAL_LOGIC_BUCKET;
  const pageKey = `${folderId ?? "unclassified"}\u0000${projection?.query.toLocaleLowerCase() ?? ""}`;
  const [page, setPage] = useState(() => ({
    key: pageKey,
    limit: LOGIC_TREE_BATCH_SIZE,
  }));
  const visibleLimit =
    page.key === pageKey ? page.limit : LOGIC_TREE_BATCH_SIZE;
  const matchingCollections = useMemo(
    () =>
      projection === null
        ? bucket.collections
        : bucket.collections.filter((collection) =>
            projection.visibleExternalCollectionKeys.has(
              externalLogicEntryKey(collection),
            ),
          ),
    [bucket.collections, projection],
  );
  const matchingLooseItems = useMemo(
    () =>
      projection === null
        ? bucket.looseItems
        : bucket.looseItems.filter((item) =>
            projection.visibleExternalItemKeys.has(externalLogicEntryKey(item)),
          ),
    [bucket.looseItems, projection],
  );
  const visibleCollections = matchingCollections.slice(0, visibleLimit);
  const remaining = Math.max(0, visibleLimit - visibleCollections.length);
  const visibleLooseItems = matchingLooseItems.slice(0, remaining);
  const total = matchingCollections.length + matchingLooseItems.length;
  return (
    <>
      {visibleCollections.map((collection) => (
        <ExternalCollectionBranch
          key={`${collection.module_id}:${collection.external_resource_id}`}
          collection={collection}
          depth={depth}
          editable={editable}
          onMenu={onMenu}
        />
      ))}
      {visibleLooseItems.map((item) => (
        <ExternalPackageBranch
          key={`${item.module_id}:${item.external_resource_id}`}
          item={item}
          depth={depth}
          editable={editable}
          onMenu={onMenu}
        />
      ))}
      {total <= visibleLimit ? null : (
        <button
          type="button"
          className="resource-logic__load-more"
          onClick={() =>
            setPage({
              key: pageKey,
              limit: visibleLimit + LOGIC_TREE_BATCH_SIZE,
            })
          }
          {...effectAttributes("press_feedback")}
        >
          显示更多外部资源
        </button>
      )}
    </>
  );
}

function DirectoryChildren({
  runtime,
  store,
  invalidationEpoch,
  directory,
  externalSnapshot,
  depth,
  selectedDirectory,
  editable,
  commands,
  onActivateDirectory,
  onMenu,
  includeBuiltins = false,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  invalidationEpoch: number;
  externalSnapshot: ResourceManagerExternalLogicSnapshot | null;
  directory: ResourceManagerLogicDirectoryRef;
  depth: number;
  selectedDirectory: ResourceManagerLogicDirectoryRef;
  editable: boolean;
  commands: TreeCommands;
  onActivateDirectory?:
    | ((directory: ResourceManagerLogicDirectoryRef) => void)
    | undefined;
  onMenu: (menu: LogicMenuState) => void;
  includeBuiltins?: boolean | undefined;
}>) {
  const key = resourceLogicDirectoryKey(directory);
  const stableDirectory = useMemo<ResourceManagerLogicDirectoryRef>(() => {
    if (key.startsWith("folder:")) {
      return { kind: "folder", folder_id: Number(key.slice(7)) };
    }
    return { kind: key as "root" | "all" | "unclassified" };
  }, [key]);
  const state = store.getSnapshot().directories.get(key);
  const search = useContext(LogicTreeSearchContext);
  const projection = search.projection;
  const externalDirectoryIndex = useContext(ExternalLogicDirectoryIndexContext);
  const externalBucket =
    directory.kind === "folder"
      ? (externalDirectoryIndex.get(directory.folder_id) ??
        EMPTY_EXTERNAL_LOGIC_BUCKET)
      : EMPTY_EXTERNAL_LOGIC_BUCKET;
  const pageKey = `${key}\u0000${projection?.query.toLocaleLowerCase() ?? ""}`;
  const [page, setPage] = useState(() => ({
    key: pageKey,
    limit: LOGIC_TREE_BATCH_SIZE,
  }));
  const visibleEntryLimit =
    page.key === pageKey ? page.limit : LOGIC_TREE_BATCH_SIZE;

  useEffect(() => {
    void store.loadDirectory(stableDirectory).catch(() => undefined);
  }, [stableDirectory, store]);

  const folders = useMemo(
    () => sortedFolders(state?.data?.folders ?? []),
    [state?.data?.folders],
  );
  const resources = useMemo(
    () => sortedPackages(state?.data?.packages ?? []),
    [state?.data?.packages],
  );
  const matchingFolders = useMemo(
    () =>
      projection === null
        ? folders
        : folders.filter((folder) =>
            projection.visibleFolderIds.has(folder.folder_id),
          ),
    [folders, projection],
  );
  const matchingResources = useMemo(
    () =>
      projection === null
        ? resources
        : resources.filter((resource) =>
            projection.visiblePackageIds.has(resource.resource_id),
          ),
    [projection, resources],
  );
  const visibleFolders = matchingFolders.slice(0, visibleEntryLimit);
  const visibleResources = matchingResources.slice(
    0,
    Math.max(0, visibleEntryLimit - visibleFolders.length),
  );
  const localMatchCount = matchingFolders.length + matchingResources.length;

  if (state?.data === null || state?.data === undefined) {
    return (
      <p
        className={`resource-logic__inline-state${
          state?.error === null || state?.error === undefined
            ? ""
            : " resource-logic__inline-state--error"
        }`}
        role={
          state?.error === null || state?.error === undefined
            ? undefined
            : "alert"
        }
        style={{ marginLeft: 32 + depth * 18 }}
      >
        {state?.error === null || state?.error === undefined
          ? "正在读取目录"
          : resourceLogicErrorLabel(state.error)}
      </p>
    );
  }

  return (
    <>
      {includeBuiltins &&
      (projection === null || projection.showUnclassified) ? (
        <>
          <BuiltinBranch
            runtime={runtime}
            store={store}
            invalidationEpoch={invalidationEpoch}
            externalSnapshot={externalSnapshot}
            directory={{ kind: "unclassified" }}
            depth={depth}
            selectedDirectory={selectedDirectory}
            editable={editable}
            commands={commands}
            onActivateDirectory={onActivateDirectory}
            onMenu={onMenu}
          />
        </>
      ) : null}
      {directory.kind === "all" || directory.kind === "unclassified"
        ? null
        : visibleFolders.map((folder) => (
            <FolderBranch
              key={folder.folder_id}
              runtime={runtime}
              store={store}
              invalidationEpoch={invalidationEpoch}
              externalSnapshot={externalSnapshot}
              folder={folder}
              depth={depth}
              selectedDirectory={selectedDirectory}
              editable={editable}
              commands={commands}
              onActivateDirectory={onActivateDirectory}
              onMenu={onMenu}
            />
          ))}
      {directory.kind === "root" || directory.kind === "all"
        ? null
        : visibleResources.map((resource) => (
            <PackageBranch
              key={resource.resource_id}
              runtime={runtime}
              store={store}
              resource={resource}
              depth={depth}
              editable={editable}
              commands={commands}
              onMenu={onMenu}
            />
          ))}
      {directory.kind === "all" ||
      localMatchCount <= visibleEntryLimit ? null : (
        <button
          type="button"
          className="resource-logic__load-more"
          onClick={() =>
            setPage({
              key: pageKey,
              limit: visibleEntryLimit + LOGIC_TREE_BATCH_SIZE,
            })
          }
          {...effectAttributes("press_feedback")}
        >
          显示更多本地目录内容
        </button>
      )}
      {directory.kind !== "folder" ? null : (
        <ExternalDirectoryBranches
          folderId={directory.folder_id}
          depth={depth}
          editable={editable}
          onMenu={onMenu}
        />
      )}
      {state.error === null || state.error === undefined ? null : (
        <p
          className="resource-logic__inline-state resource-logic__inline-state--error"
          role="alert"
          style={{ marginLeft: 32 + depth * 18 }}
        >
          {resourceLogicErrorLabel(state.error, "刷新失败，正在显示上次结果")}
        </p>
      )}
      {!state.loading &&
      !includeBuiltins &&
      folders.length === 0 &&
      resources.length === 0 &&
      externalBucket.collections.length === 0 &&
      externalBucket.looseItems.length === 0 ? (
        <p
          className="resource-logic__inline-state"
          style={{ marginLeft: 32 + depth * 18 }}
        >
          当前目录为空
        </p>
      ) : null}
    </>
  );
}

function ExternalPackageBranch({
  item,
  depth,
  editable,
  onMenu,
}: Readonly<{
  item: ResourceManagerExternalLogicItem;
  depth: number;
  editable: boolean;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const activation = useContext(LogicTreeActivationContext);
  return (
    <LogicRow
      nodeKey={`external-item:${item.module_id}:${item.external_resource_id}`}
      depth={depth}
      icon={<ExternalLogicItemIcon item={item} size={16} />}
      label={item.display_name || `外部资源 ${item.external_resource_id}`}
      onActivate={() => void activation.activateExternal?.(item)}
      onMenu={
        editable
          ? (event) => {
              const coordinates = menuCoordinates(event);
              onMenu({
                kind: "external",
                item,
                movable: false,
                ...coordinates,
              });
            }
          : undefined
      }
    />
  );
}

function ExternalCollectionBranch({
  collection,
  depth,
  editable,
  onMenu,
}: Readonly<{
  collection: ResourceManagerExternalLogicCollection;
  depth: number;
  editable: boolean;
  onMenu: (menu: LogicMenuState) => void;
}>) {
  const expansion = useContext(LogicTreeExpansionContext);
  const activation = useContext(LogicTreeActivationContext);
  const search = useContext(LogicTreeSearchContext);
  const [visibleItemLimit, setVisibleItemLimit] = useState(
    LOGIC_NESTED_BATCH_SIZE,
  );
  const collectionKey = externalLogicEntryKey(collection);
  const expansionKey = `external-collection:${collectionKey}`;
  const searchDefault =
    search.projection?.expandedExternalCollectionKeys.has(collectionKey) ===
    true;
  const expanded = expansion.isExpanded(expansionKey, searchDefault);
  const toggle = () => expansion.toggle(expansionKey, searchDefault);
  const visibleItems =
    search.projection === null ||
    search.projection.fullExternalCollectionKeys.has(collectionKey)
      ? collection.items
      : collection.items.filter((item) =>
          search.projection?.visibleExternalItemKeys.has(
            externalLogicEntryKey(item),
          ),
        );
  return (
    <>
      <LogicRow
        nodeKey={`external-collection:${collection.module_id}:${collection.external_resource_id}`}
        depth={depth}
        expandable={visibleItems.length > 0}
        expanded={expanded}
        icon={<ResourceLogicExternalCollectionIcon />}
        label={
          collection.display_name ||
          `外部合集 ${collection.external_resource_id}`
        }
        draggable={editable}
        onToggle={toggle}
        onActivate={
          externalLogicCollectionCanUse(collection)
            ? () =>
                void activation.activateExternal?.(
                  externalLogicCollectionAsItem(collection),
                )
            : toggle
        }
        onMenu={
          editable
            ? (event) => {
                const coordinates = menuCoordinates(event);
                onMenu({
                  kind: "external",
                  movable: true,
                  item: externalLogicCollectionAsItem(collection),
                  ...coordinates,
                });
              }
            : undefined
        }
        onDragStart={(event) =>
          beginDrag(event, {
            kind: "external",
            moduleId: collection.module_id,
            externalResourceId: collection.external_resource_id,
          })
        }
      />
      {!expanded
        ? null
        : visibleItems
            .slice(0, visibleItemLimit)
            .map((item) => (
              <ExternalPackageBranch
                key={`${item.module_id}:${item.external_resource_id}`}
                item={item}
                depth={depth + 1}
                editable={editable}
                onMenu={onMenu}
              />
            ))}
      {!expanded || visibleItems.length <= visibleItemLimit ? null : (
        <button
          type="button"
          className="resource-logic__load-more"
          onClick={() =>
            setVisibleItemLimit((current) => current + LOGIC_NESTED_BATCH_SIZE)
          }
          {...effectAttributes("press_feedback")}
        >
          显示更多外部资源
        </button>
      )}
    </>
  );
}

export function ResourceLogicTree({
  runtime = resourceManagerRuntime,
  directory = { kind: "root" },
  selectedDirectory = directory,
  showRoot = true,
  editable = false,
  commands = {},
  externalSnapshot: controlledExternalSnapshot,
  filterText = "",
  onActivateDirectory,
  onUseLocal,
  onUseExternal,
  onViewInIndex,
  onLocateExternal,
  onActionError,
}: Readonly<{
  runtime?: ResourceManagerRuntimePort;
  directory?: ResourceManagerLogicDirectoryRef;
  selectedDirectory?: ResourceManagerLogicDirectoryRef;
  showRoot?: boolean;
  editable?: boolean;
  commands?: TreeCommands;
  externalSnapshot?: ResourceManagerExternalLogicSnapshot | null;
  filterText?: string;
  onActivateDirectory?:
    | ((directory: ResourceManagerLogicDirectoryRef) => void)
    | undefined;
  onUseLocal?:
    | ((resourceId: number, itemId: string) => void | Promise<void>)
    | undefined;
  onUseExternal?:
    | ((item: ResourceManagerExternalLogicItem) => void | Promise<void>)
    | undefined;
  onViewInIndex?:
    | ((target: ResourceManagerLogicTarget) => void | Promise<void>)
    | undefined;
  onLocateExternal?:
    | ((item: ResourceManagerExternalLogicItem) => void)
    | undefined;
  onActionError?: ((message: string) => void) | undefined;
}>) {
  const { store, snapshot } = useResourceLogicStore(runtime);
  const normalizedFilterText = filterText.trim();
  const expansionContext = useSearchExpansion<string>({
    query: normalizedFilterText,
    initialExpandedKeys: ["root"],
  });
  const [selectedKey, setSelectedKey] = useState(() =>
    resourceLogicDirectoryKey(selectedDirectory),
  );
  const [menu, setMenu] = useState<LogicMenuState | null>(null);
  const internalExternalProjection = useExternalLogicProjection(
    runtime,
    controlledExternalSnapshot === undefined,
  );
  const externalSnapshot =
    controlledExternalSnapshot !== undefined
      ? controlledExternalSnapshot
      : internalExternalProjection.snapshot;
  const externalDirectoryIndex = useMemo(
    () => buildExternalLogicDirectoryIndex(externalSnapshot),
    [externalSnapshot],
  );
  const searchSource = useResourceLogicSearchSource(
    runtime,
    store,
    snapshot.invalidationEpoch,
    normalizedFilterText,
  );
  const searchFolders = useMemo(() => {
    const folders = new Map<number, ResourceManagerLogicFolder>();
    for (const folder of searchSource.folders) {
      folders.set(folder.folder_id, folder);
    }
    for (const folder of observedLogicFolders(snapshot)) {
      folders.set(folder.folder_id, folder);
    }
    return [...folders.values()];
  }, [searchSource.folders, snapshot]);
  const searchPackages = useMemo(
    () => observedLogicPackages(snapshot),
    [snapshot],
  );
  const searchPackageTrees = useMemo(
    () =>
      [...snapshot.packageTrees.values()].flatMap((state) =>
        state.data === null ? [] : [state.data],
      ),
    [snapshot.packageTrees],
  );
  const searchProjection = useMemo(
    () =>
      normalizedFilterText === ""
        ? null
        : buildResourceLogicSearchProjection({
            query: normalizedFilterText,
            folders: searchFolders,
            packages: searchPackages,
            packageTrees: searchPackageTrees,
            externalSnapshot,
            packageScanLimited: searchSource.packageScanLimited,
          }),
    [
      externalSnapshot,
      normalizedFilterText,
      searchFolders,
      searchPackageTrees,
      searchPackages,
      searchSource.packageScanLimited,
    ],
  );
  const searchContext = useMemo<LogicTreeSearchContextValue>(
    () => ({
      projection: searchProjection,
      loading: searchSource.loading,
      error: searchSource.error,
    }),
    [searchProjection, searchSource.error, searchSource.loading],
  );

  useEffect(() => {
    setSelectedKey(resourceLogicDirectoryKey(selectedDirectory));
  }, [selectedDirectory]);

  useEffect(() => {
    if (menu === null || typeof document === "undefined") return;
    const close = () => setMenu(null);
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [menu]);

  async function reveal(
    target: ResourceManagerLogicTarget,
    mode: "open_directory" | "select_target",
  ) {
    setMenu(null);
    try {
      await runtime.revealLogicTarget({ ...logicTargetSelector(target), mode });
    } catch (error) {
      onActionError?.(resourceLogicErrorLabel(error, "无法打开资源位置"));
    }
  }

  async function viewInIndex(target: ResourceManagerLogicTarget) {
    setMenu(null);
    try {
      await onViewInIndex?.(target);
    } catch (error) {
      onActionError?.(resourceLogicErrorLabel(error, "无法在资源索引中定位"));
    }
  }

  function openExternalLink(item: ResourceManagerExternalLogicItem) {
    setMenu(null);
    if (item.canonical_url !== null && item.canonical_url !== undefined) {
      window.open(item.canonical_url, "_blank", "noopener,noreferrer");
    } else {
      onActionError?.("该外部资源没有网址");
    }
  }

  return (
    <ExternalLogicDirectoryIndexContext.Provider value={externalDirectoryIndex}>
      <LogicTreeSelectionContext.Provider
        value={{ selectedKey, select: setSelectedKey }}
      >
        <LogicTreeSearchContext.Provider value={searchContext}>
          <LogicTreeActivationContext.Provider
            value={{
              ...(onUseLocal === undefined
                ? {}
                : { activateLocal: onUseLocal }),
              ...(onUseExternal === undefined
                ? {}
                : { activateExternal: onUseExternal }),
            }}
          >
            <LogicTreeExpansionContext.Provider value={expansionContext}>
              <div
                className="resource-logic__tree"
                role="tree"
                aria-label="资源逻辑目录"
              >
                {showRoot ? (
                  <>
                    <LogicRow
                      nodeKey="root"
                      depth={0}
                      expandable
                      expanded={expansionContext.isExpanded(
                        "root",
                        searchProjection !== null,
                      )}
                      label="资源根目录"
                      onToggle={() =>
                        expansionContext.toggle(
                          "root",
                          searchProjection !== null,
                        )
                      }
                      onActivate={() => onActivateDirectory?.({ kind: "root" })}
                      onDragOver={(event) => {
                        if (!editable) return;
                        event.preventDefault();
                        event.dataTransfer.dropEffect = "move";
                      }}
                      onDrop={(event) => {
                        if (!editable) return;
                        event.preventDefault();
                        const payload = readDragPayload(event);
                        if (payload?.kind === "folder") {
                          commands.dropFolder?.(payload.folderId, null);
                        }
                      }}
                    />
                    {!expansionContext.isExpanded(
                      "root",
                      searchProjection !== null,
                    ) ? null : (
                      <>
                        <DirectoryChildren
                          runtime={runtime}
                          store={store}
                          invalidationEpoch={snapshot.invalidationEpoch}
                          externalSnapshot={externalSnapshot}
                          directory={{ kind: "root" }}
                          depth={1}
                          selectedDirectory={selectedDirectory}
                          editable={editable}
                          commands={commands}
                          onActivateDirectory={onActivateDirectory}
                          onMenu={setMenu}
                          includeBuiltins
                        />
                      </>
                    )}
                  </>
                ) : (
                  <DirectoryChildren
                    runtime={runtime}
                    store={store}
                    invalidationEpoch={snapshot.invalidationEpoch}
                    externalSnapshot={externalSnapshot}
                    directory={directory}
                    depth={0}
                    selectedDirectory={selectedDirectory}
                    editable={editable}
                    commands={commands}
                    onActivateDirectory={onActivateDirectory}
                    onMenu={setMenu}
                    includeBuiltins={directory.kind === "root"}
                  />
                )}
                {searchProjection === null ? null : searchSource.loading ? (
                  <p className="resource-logic__inline-state" role="status">
                    正在搜索已索引资源
                  </p>
                ) : !searchProjection.hasMatches ? (
                  <p className="resource-logic__inline-state">
                    没有符合搜索条件的资源
                  </p>
                ) : searchProjection.limited ? (
                  <p className="resource-logic__inline-state" role="status">
                    已显示有界搜索结果，可继续展开查看更多内容
                  </p>
                ) : null}
                {searchContext.error === null ? null : (
                  <p
                    className="resource-logic__inline-state resource-logic__inline-state--error"
                    role="alert"
                  >
                    搜索仅显示已加载内容
                  </p>
                )}
                {menu === null ? null : (
                  <ResourceLogicContextMenu
                    menu={menu}
                    editable={editable}
                    onClose={() => setMenu(null)}
                    onReveal={reveal}
                    onViewInIndex={viewInIndex}
                    onOpenExternalLink={openExternalLink}
                    {...(onLocateExternal === undefined
                      ? {}
                      : { onLocateExternal })}
                    commands={commands}
                  />
                )}
              </div>
            </LogicTreeExpansionContext.Provider>
          </LogicTreeActivationContext.Provider>
        </LogicTreeSearchContext.Provider>
      </LogicTreeSelectionContext.Provider>
    </ExternalLogicDirectoryIndexContext.Provider>
  );
}

function ResourceLogicContextMenu({
  menu,
  editable,
  onClose,
  onReveal,
  onViewInIndex,
  onOpenExternalLink,
  onLocateExternal,
  commands,
}: Readonly<{
  menu: LogicMenuState;
  editable: boolean;
  onClose: () => void;
  onReveal: (
    target: ResourceManagerLogicTarget,
    mode: "open_directory" | "select_target",
  ) => void;
  onViewInIndex: (target: ResourceManagerLogicTarget) => void;
  onOpenExternalLink?: (item: ResourceManagerExternalLogicItem) => void;
  onLocateExternal?: (item: ResourceManagerExternalLogicItem) => void;
  commands: TreeCommands;
}>) {
  const target: ResourceManagerLogicTarget | null =
    menu.kind === "package"
      ? { kind: "package", resource_id: menu.resource.resource_id }
      : menu.kind === "item"
        ? {
            kind: "item",
            resource_id: menu.resourceId,
            item_id: menu.item.item_id,
          }
        : null;
  return (
    <div
      className="resource-logic__context-menu"
      role="menu"
      aria-label="资源操作"
      style={{ left: menu.x, top: menu.y }}
      onPointerDown={(event) => event.stopPropagation()}
    >
      {menu.kind === "background" ? (
        <>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.createFolder?.(menu.parentFolderId);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            新建逻辑文件夹
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.refreshDirectory?.(
                menu.parentFolderId === null
                  ? { kind: "root" }
                  : { kind: "folder", folder_id: menu.parentFolderId },
              );
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            刷新
          </button>
        </>
      ) : menu.kind === "external" ? (
        <>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              onOpenExternalLink?.(menu.item);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            打开原址
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              onLocateExternal?.(menu.item);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            定位到外部索引
          </button>
          {!editable || !menu.movable ? null : (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  commands.moveExternalPackage?.(menu.item);
                  onClose();
                }}
                {...effectAttributes("press_feedback")}
              >
                移动到逻辑文件夹...
              </button>
              {menu.item.folder_id === null ? null : (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    commands.returnExternalPackageToUnclassified?.(menu.item);
                    onClose();
                  }}
                  {...effectAttributes("press_feedback")}
                >
                  移回未分类
                </button>
              )}
            </>
          )}
        </>
      ) : menu.kind === "folder" ? (
        <>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.createFolder?.(menu.folder.folder_id);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            新建子文件夹
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.renameFolder?.(menu.folder);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            重命名
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.moveFolder?.(menu.folder);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            移动到
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.deleteFolder?.(menu.folder);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            删除逻辑文件夹
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              commands.refreshFolder?.(menu.folder);
              onClose();
            }}
            {...effectAttributes("press_feedback")}
          >
            刷新
          </button>
        </>
      ) : (
        <>
          <button
            type="button"
            role="menuitem"
            onClick={() => onReveal(target!, "open_directory")}
            {...effectAttributes("press_feedback")}
          >
            打开对应文件夹
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={() => onViewInIndex(target!)}
            {...effectAttributes("press_feedback")}
          >
            在资源索引中查看
          </button>
          {!editable || menu.kind !== "package" ? null : (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  commands.movePackage?.(menu.resource);
                  onClose();
                }}
                {...effectAttributes("press_feedback")}
              >
                移动到逻辑文件夹...
              </button>
              {menu.resource.folder_id === null ? null : (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    commands.returnPackageToUnclassified?.(menu.resource);
                    onClose();
                  }}
                  {...effectAttributes("press_feedback")}
                >
                  移回未分类
                </button>
              )}
            </>
          )}
        </>
      )}
    </div>
  );
}

export function ResourceLogicSidebar({
  runtime = resourceManagerRuntime,
  onOpenManager,
  onOpenIndexTarget,
  onOpenComponent,
}: Readonly<{
  runtime?: ResourceManagerRuntimePort;
  onOpenManager: () => void;
  onOpenIndexTarget: (target: ResourceManagerLogicIndexTargetResult) => void;
  onOpenComponent?: (
    componentId: string,
    instanceId?: string | null,
    createNew?: boolean,
  ) => Promise<Readonly<{ status: string }>>;
}>) {
  const [error, setError] = useState<string | null>(null);
  const [searchDraft, setSearchDraft] = useState("");
  const [searchTerm, setSearchTerm] = useState("");
  const resourceUse = useMemo(
    () => createResourceUseCoordinator(onOpenComponent),
    [onOpenComponent],
  );

  async function useLocal(resourceId: number, itemId: string): Promise<void> {
    setError(null);
    try {
      const result = await resourceUse.use({
        kind: "local",
        resource_id: resourceId,
        item_id: itemId,
      });
      if (result.status === "unsupported") {
        setError("当前软件不支持该格式文件的运用");
      }
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "无法使用该本地资源"));
    }
  }

  async function useExternal(
    item: ResourceManagerExternalLogicItem,
  ): Promise<void> {
    setError(null);
    try {
      const result = await resourceUse.use(
        {
          kind: "external",
          module_id: item.module_id,
          module_resource_id: item.external_resource_id,
        },
        { instancePolicy: "always_create" },
      );
      if (result.status === "unsupported") {
        setError("当前软件不支持该外部资源的使用管道");
      }
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "无法使用该外部资源"));
    }
  }

  return (
    <section className="sidebar-surface resource-logic-sidebar">
      <header className="sidebar-heading">
        <Folder size={20} aria-hidden="true" />
        <div>
          <h1>资源管理器</h1>
          <p>资源根目录</p>
        </div>
      </header>
      <search className="resource-logic-sidebar__search">
        <input
          value={searchDraft}
          aria-label="搜索资源目录"
          placeholder="搜索资源"
          onChange={(event) => setSearchDraft(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") setSearchTerm(searchDraft.trim());
          }}
        />
        <button
          type="button"
          title="搜索"
          aria-label="搜索"
          onClick={() => setSearchTerm(searchDraft.trim())}
          {...effectAttributes("press_feedback")}
        >
          <Search size={15} aria-hidden="true" />
        </button>
        <button
          type="button"
          title="取消搜索"
          aria-label="取消搜索"
          disabled={searchDraft === "" && searchTerm === ""}
          onClick={() => {
            setSearchDraft("");
            setSearchTerm("");
          }}
          {...effectAttributes("press_feedback")}
        >
          <X size={15} aria-hidden="true" />
        </button>
      </search>
      <ResourceLogicTree
        runtime={runtime}
        filterText={searchTerm}
        onUseLocal={useLocal}
        onUseExternal={useExternal}
        onActionError={setError}
        onViewInIndex={async (target) => {
          const resolved = await runtime.resolveLogicIndexTarget(
            logicTargetSelector(target),
          );
          onOpenIndexTarget(resolved);
        }}
      />
      {error === null ? null : (
        <p className="sidebar-error" role="alert">
          {error}
        </p>
      )}
      <button
        className="sidebar-primary-command"
        type="button"
        onClick={onOpenManager}
        {...effectAttributes("press_feedback")}
      >
        打开资源管理器
      </button>
    </section>
  );
}

function externalResourceVisual(item: ResourceManagerExternalLogicItem) {
  const kind =
    item.usage_pipeline === "external.audio"
      ? "音乐"
      : item.usage_pipeline === "external.video"
        ? "视频"
        : item.usage_pipeline === "external.web"
          ? "网页"
          : "外部";
  return {
    icon: <ExternalLogicItemIcon item={item} size={38} />,
    kind,
  };
}

function ExternalLogicItemIcon({
  item,
  size,
}: Readonly<{
  item: Pick<ResourceManagerExternalLogicItem, "module_id" | "cover_ref">;
  size: number;
}>) {
  const fallback = (
    <ResourceItemIcon
      descriptor={resourceItemIconDescriptor(null)}
      size={size}
    />
  );
  const coverRef = item.cover_ref;
  if (typeof coverRef !== "string" || coverRef.length === 0) return fallback;
  return (
    <ExternalEntryCover
      entry={{ module_id: item.module_id, cover_ref: coverRef }}
      size={size}
      fallback={fallback}
    />
  );
}

function externalCollectionVisual() {
  return {
    icon: (
      <span className="resource-logic__external-collection-tile-icon">
        <FolderOpen size={38} strokeWidth={1.3} aria-hidden="true" />
        <Network size={18} strokeWidth={1.6} aria-hidden="true" />
      </span>
    ),
    kind: "外部包",
  };
}

function ResourceDesktopTile({
  tileKey,
  icon,
  label,
  badge,
  kindClass,
  selected,
  onSelect,
  onActivate,
  onMenu,
  draggable,
  onDragStart,
  onDragOver,
  onDrop,
}: Readonly<{
  tileKey: string;
  icon: ReactNode;
  label: string;
  badge?: string | undefined;
  kindClass?: string | undefined;
  selected: boolean;
  onSelect: (key: string) => void;
  onActivate?: (() => void) | undefined;
  onMenu?: ((event: MouseEvent<HTMLElement>) => void) | undefined;
  draggable?: boolean | undefined;
  onDragStart?: ((event: DragEvent<HTMLElement>) => void) | undefined;
  onDragOver?: ((event: DragEvent<HTMLElement>) => void) | undefined;
  onDrop?: ((event: DragEvent<HTMLElement>) => void) | undefined;
}>) {
  const classes = [
    "resource-logic__desktop-item",
    selected ? "is-selected" : "",
    kindClass ?? "",
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <button
      type="button"
      className={classes}
      title={label}
      aria-pressed={selected}
      draggable={draggable}
      onDragStart={onDragStart}
      onDragOver={onDragOver}
      onDrop={onDrop}
      onClick={(event) => {
        event.stopPropagation();
        onSelect(tileKey);
      }}
      onDoubleClick={onActivate}
      onContextMenu={(event) => {
        if (onMenu === undefined) return;
        event.preventDefault();
        event.stopPropagation();
        onSelect(tileKey);
        onMenu(event);
      }}
      onKeyDown={(event) => {
        if (event.key === "Enter") onActivate?.();
      }}
      {...effectAttributes("press_feedback")}
    >
      <span className="resource-logic__desktop-icon" aria-hidden="true">
        {icon}
      </span>
      {badge === undefined ? null : (
        <span className="resource-logic__desktop-badge">{badge}</span>
      )}
      <span className="resource-logic__desktop-label">{label}</span>
      <span className="resource-logic__desktop-kind">{kindClass?.includes("--folder") ? "逻辑目录" : badge === "本地" ? "资源包" : badge || "资源"}</span>
      <span className="resource-logic__desktop-source">{kindClass?.includes("--external") ? "外部" : badge === "本地" ? "本地" : ""}</span>
    </button>
  );
}

function ResourcePackageItemRow({
  runtime,
  item,
  onActivate,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  item: ResourceManagerLogicItemSummary;
  onActivate?: () => void;
}>) {
  return (
    <button
      type="button"
      className="resource-logic__package-item"
      title={item.display_name}
      onDoubleClick={onActivate}
      onKeyDown={(event) => {
        if (event.key === "Enter") onActivate?.();
      }}
      {...effectAttributes("press_feedback")}
    >
      <ResourceItemIcon
        descriptor={resourceItemIconDescriptor(null, item.icon)}
        runtime={runtime}
        entryId={item.entry_id}
        itemId={item.item_id}
        size={16}
      />
      <span>{item.display_name || `未命名资源项 ${item.item_id}`}</span>
    </button>
  );
}

function ResourcePackageInline({
  runtime,
  store,
  resource,
  onUseLocal,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  resource: ResourceManagerLogicPackageSummary;
  onUseLocal?: (resourceId: number, itemId: string) => void | Promise<void>;
}>) {
  const treeState = store.getSnapshot().packageTrees.get(resource.resource_id);
  const invalidationEpoch = store.getSnapshot().invalidationEpoch;
  const [error, setError] = useState<string | null>(null);
  const [visibleItemLimit, setVisibleItemLimit] = useState(
    LOGIC_NESTED_BATCH_SIZE,
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: invalidationEpoch deliberately reloads the package tree after cache invalidation.
  useEffect(() => {
    let cancelled = false;
    void store.loadPackageTree(resource.resource_id).catch((cause) => {
      if (!cancelled) {
        setError(resourceLogicErrorLabel(cause, "资源包暂时无法打开"));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [resource.resource_id, store, invalidationEpoch]);

  const data = treeState?.data ?? null;
  const items = data?.root_items ?? [];
  const groups = data?.groups ?? [];
  const empty = data !== null && items.length === 0 && groups.length === 0;
  const visibleItems = items.slice(0, visibleItemLimit);
  let remainingItemSlots = Math.max(0, visibleItemLimit - visibleItems.length);
  const visibleGroups: Array<
    Readonly<{
      group: ResourceManagerLogicSourceGroupSummary;
      items: readonly ResourceManagerLogicItemSummary[];
    }>
  > = [];
  for (const group of groups) {
    if (remainingItemSlots === 0) break;
    remainingItemSlots -= 1;
    const visibleGroupItems = group.items.slice(0, remainingItemSlots);
    remainingItemSlots -= visibleGroupItems.length;
    visibleGroups.push({ group, items: visibleGroupItems });
  }
  let observedPackageEntryCount = items.length;
  for (const group of groups) {
    if (observedPackageEntryCount > visibleItemLimit) break;
    observedPackageEntryCount += 1 + group.items.length;
  }

  return (
    <section
      className="resource-logic__package-inline"
      aria-label={`${resource.display_name || `资源包 ${resource.resource_id}`} 的资源项`}
    >
      <header>
        <Package size={16} aria-hidden="true" />
        <strong>
          {resource.display_name || `未命名资源包 ${resource.resource_id}`}
        </strong>
        <button
          type="button"
          onClick={() => {
            void runtime
              .revealLogicTarget({
                resource_id: resource.resource_id,
                item_id: null,
                mode: "open_directory",
              })
              .catch((cause) =>
                setError(resourceLogicErrorLabel(cause, "无法打开资源位置")),
              );
          }}
          {...effectAttributes("press_feedback")}
        >
          打开对应文件夹
        </button>
      </header>
      {treeState?.loading && data === null ? (
        <p className="resource-logic__inline-state">正在读取资源项</p>
      ) : null}
      {error === null ? null : (
        <p
          className="resource-logic__inline-state resource-logic__inline-state--error"
          role="alert"
        >
          {error}
        </p>
      )}
      {data === null ? null : (
        <div className="resource-logic__package-inline-items">
          {visibleItems.map((item) => (
            <ResourcePackageItemRow
              key={item.item_id}
              runtime={runtime}
              item={item}
              onActivate={() =>
                void onUseLocal?.(resource.resource_id, item.item_id)
              }
            />
          ))}
          {visibleGroups.map(({ group, items: visibleGroupItems }) => (
            <section
              key={group.display_name}
              className="resource-logic__package-group"
            >
              <h3>{group.display_name}</h3>
              {visibleGroupItems.map((item) => (
                <ResourcePackageItemRow
                  key={item.item_id}
                  runtime={runtime}
                  item={item}
                  onActivate={() =>
                    void onUseLocal?.(resource.resource_id, item.item_id)
                  }
                />
              ))}
            </section>
          ))}
          {empty ? (
            <p className="resource-logic__inline-state">
              包内没有可显示的资源项
            </p>
          ) : null}
          {observedPackageEntryCount > visibleItemLimit ? (
            <button
              type="button"
              className="resource-logic__load-more"
              onClick={() =>
                setVisibleItemLimit(
                  (current) => current + LOGIC_NESTED_BATCH_SIZE,
                )
              }
              {...effectAttributes("press_feedback")}
            >
              显示更多包内项目
            </button>
          ) : null}
        </div>
      )}
    </section>
  );
}

type LogicDisplaySelection = Readonly<{ name: string; kind: string; source: string; icon?: ReactNode }>;

function ResourceLogicExplorerFrame({ address, navigation, search, actions, selection, countLabel, descending, onSort, activeSearch, locationKey, statusMessage, children }: Readonly<{
  address: ReactNode;
  navigation: ReactNode;
  search: ReactNode;
  actions: ReactNode;
  selection?: LogicDisplaySelection | null;
  countLabel: string;
  descending?: boolean;
  onSort?: () => void;
  activeSearch?: string;
  locationKey?: string;
  statusMessage?: string | null;
  children: ReactNode;
}>) {
  const [grid, setGrid] = useState(false);
  const [navigationOpen, setNavigationOpen] = useState(false);
  const [navigationCollapsed, setNavigationCollapsed] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [width, setWidth] = useState(1200);
  const frame = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const element = frame.current;
    if (!element) return;
    const measure = () => setWidth(element.clientWidth);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure); observer.observe(element);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    if (!activeSearch) return;
    setNavigationCollapsed(false);
    if (width <= 700) { setNavigationOpen(true); setDetailsOpen(false); }
  }, [activeSearch, width]);
  useEffect(() => setNavigationOpen(false), [locationKey]);
  const closeNavigation = () => { setNavigationOpen(false); if (width > 700) setNavigationCollapsed(true); };
  return <div ref={frame} className="resource-logic__desktop-pane resource-logic__explorer" data-view={grid ? "grid" : "list"}
    data-navigation-open={navigationOpen} data-navigation-collapsed={navigationCollapsed}>
    <div className="resource-logic__location-row"><button type="button" title="逻辑目录导航" aria-label="逻辑目录导航"
      aria-expanded={width <= 700 ? navigationOpen : !navigationCollapsed} onClick={() => {
        if (width <= 700) { setNavigationOpen(value => !value); setDetailsOpen(false); } else setNavigationCollapsed(value => !value);
      }}><PanelLeft size={17} /></button>{address}{search}</div>
    <div className="resource-logic__command-row" role="toolbar" aria-label="逻辑组织操作">{actions}
      {onSort === undefined ? null : <button type="button" title={descending ? "名称降序" : "名称升序"} aria-label={descending ? "名称降序" : "名称升序"} onClick={onSort}><ArrowDownAZ size={17} /><span>{descending ? "名称降序" : "名称升序"}</span></button>}
      <span className="resource-logic__command-spacer" /><button type="button" title={grid ? "列表视图" : "网格视图"} aria-label={grid ? "列表视图" : "网格视图"}
        onClick={() => setGrid(value => !value)}>{grid ? <List size={17} /> : <LayoutGrid size={17} />}</button>
      <button type="button" title="资源详情" aria-label="资源详情" aria-expanded={detailsOpen} onClick={() => { setDetailsOpen(value => !value); setNavigationOpen(false); }}><PanelRight size={17} /></button>
    </div>
    <div className="resource-logic__explorer-body">
      <aside className="resource-logic__folder-pane" aria-label="逻辑文件夹树" onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); closeNavigation(); } }}>
        <div className="resource-logic__panel-heading"><strong>逻辑目录</strong><button type="button" title="关闭逻辑目录导航" aria-label="关闭逻辑目录导航" onClick={closeNavigation}><X size={16} /></button></div>{navigation}
      </aside>
      {navigationOpen && width <= 700 ? <button type="button" className="resource-logic__panel-backdrop" aria-label="收起逻辑目录导航" onClick={() => setNavigationOpen(false)} /> : null}
      <div className="resource-logic__explorer-content">{children}</div>
      {detailsOpen ? <aside className="resource-logic__details" aria-label="逻辑资源详情" onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); setDetailsOpen(false); } }}>
        <div className="resource-logic__panel-heading"><strong>详情</strong><button type="button" title="关闭资源详情" aria-label="关闭资源详情" onClick={() => setDetailsOpen(false)}><X size={16} /></button></div>
        {selection ? <><div className="resource-logic__detail-symbol">{selection.icon ?? <WorkspaceItemIcon kind={selection.kind === "逻辑目录" ? "folder" : "package"} size={52} />}</div><h2>{selection.name}</h2><dl><dt>类型</dt><dd>{selection.kind}</dd>{selection.source ? <><dt>来源</dt><dd>{selection.source}</dd></> : null}</dl></> : <p>未选择项目</p>}
      </aside> : null}
    </div><footer className="resource-logic__status"><span>{countLabel}</span><span>{selection ? `已选择 ${selection.name}` : "未选择"}</span>
      {statusMessage ? <span className="resource-logic__status-message" role="status" title={statusMessage}>{statusMessage}</span> : null}</footer>
  </div>;
}

function ResourceLogicTileOrder({ children, descending }: Readonly<{ children: ReactNode; descending: boolean }>) {
  const entries = Children.toArray(children);
  const tiles = entries.filter(entry => isValidElement<{ label: string; kindClass?: string; tileKey: string }>(entry) && entry.type === ResourceDesktopTile);
  const tail = entries.filter(entry => !tiles.includes(entry));
  tiles.sort((left, right) => {
    if (!isValidElement<{ label: string; kindClass?: string; tileKey: string }>(left) || !isValidElement<{ label: string; kindClass?: string; tileKey: string }>(right)) return 0;
    const folder = Number(right.props.kindClass?.includes("--folder") === true) - Number(left.props.kindClass?.includes("--folder") === true);
    return folder || (descending ? -1 : 1) * nameCollator.compare(left.props.label, right.props.label) || nameCollator.compare(left.props.tileKey, right.props.tileKey);
  });
  return <>{tiles}{tail}</>;
}

function ResourceLogicDesktopActions({
  busy,
  directory,
  commands,
  onReloadExternal,
}: Readonly<{
  busy: boolean;
  directory: ResourceManagerLogicDirectoryRef;
  commands: TreeCommands;
  onReloadExternal?: (() => void) | undefined;
}>) {
  return (
    <div className="resource-logic__desktop-actions">
      <button
        type="button"
        disabled={busy || commands.createFolder === undefined}
        title="在当前位置新建逻辑文件夹"
        aria-label="新建逻辑文件夹"
        onClick={() =>
          commands.createFolder?.(
            directory.kind === "folder" ? directory.folder_id : null,
          )
        }
        {...effectAttributes("press_feedback")}
      >
        <FolderPlus size={15} aria-hidden="true" />
        <span>新建逻辑文件夹</span>
      </button>
      <button
        type="button"
        disabled={busy || commands.refreshDirectory === undefined}
        title="刷新当前目录"
        aria-label="刷新当前目录"
        onClick={() => {
          commands.refreshDirectory?.(directory);
          onReloadExternal?.();
        }}
        {...effectAttributes("press_feedback")}
      >
        <RefreshCw size={15} aria-hidden="true" />
        <span>刷新</span>
      </button>
    </div>
  );
}

function ResourceLogicDesktopPane({
  runtime,
  store,
  snapshot,
  directory,
  editable,
  busy,
  commands,
  externalSnapshot: controlledExternalSnapshot,
  onReloadExternal,
  onActivateDirectory,
  onUseLocal,
  onUseExternal,
  onMenu,
  navigation,
  search,
  activeSearch,
  statusMessage,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  store: ResourceLogicStore;
  snapshot: ReturnType<typeof useResourceLogicStore>["snapshot"];
  directory: ResourceManagerLogicDirectoryRef;
  editable: boolean;
  busy: boolean;
  commands: TreeCommands;
  externalSnapshot?: ResourceManagerExternalLogicSnapshot | null;
  onReloadExternal?: () => void;
  onActivateDirectory?:
    | ((directory: ResourceManagerLogicDirectoryRef) => void)
    | undefined;
  onUseLocal?:
    | ((resourceId: number, itemId: string) => void | Promise<void>)
    | undefined;
  onUseExternal?:
    | ((item: ResourceManagerExternalLogicItem) => void | Promise<void>)
    | undefined;
  onMenu: (menu: LogicMenuState) => void;
  navigation: ReactNode;
  search: ReactNode;
  activeSearch: string;
  statusMessage: string | null;
}>) {
  const key = resourceLogicDirectoryKey(directory);
  const state = snapshot.directories.get(key);
  const internalExternalProjection = useExternalLogicProjection(
    runtime,
    controlledExternalSnapshot === undefined,
  );
  const externalSnapshot =
    controlledExternalSnapshot !== undefined
      ? controlledExternalSnapshot
      : internalExternalProjection.snapshot;
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [descending, setDescending] = useState(false);
  const [openedPackage, setOpenedPackage] =
    useState<ResourceManagerLogicPackageSummary | null>(null);
  const [openedExternalCollection, setOpenedExternalCollection] =
    useState<ResourceManagerExternalLogicCollection | null>(null);
  const [visibleEntryLimit, setVisibleEntryLimit] = useState(
    LOGIC_DESKTOP_BATCH_SIZE,
  );
  const previousDirectoryKeyRef = useRef(key);
  const externalDirectoryIndex = useMemo(
    () => buildExternalLogicDirectoryIndex(externalSnapshot),
    [externalSnapshot],
  );
  const folders = useMemo(
    () => {
      const result = sortedFolders(state?.data?.folders ?? []);
      return descending ? [...result].reverse() : result;
    },
    [state?.data?.folders, descending],
  );
  const resources = useMemo(
    () => {
      const result = sortedPackages(state?.data?.packages ?? []);
      return descending ? [...result].reverse() : result;
    },
    [state?.data?.packages, descending],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: invalidationEpoch deliberately reloads the directory after cache invalidation.
  useEffect(() => {
    void store.loadDirectory(directory).catch(() => undefined);
  }, [directory, store, snapshot.invalidationEpoch]);

  useEffect(() => {
    if (previousDirectoryKeyRef.current === key) return;
    previousDirectoryKeyRef.current = key;
    setSelectedKey(null);
    setOpenedPackage(null);
    setOpenedExternalCollection(null);
    setVisibleEntryLimit(LOGIC_DESKTOP_BATCH_SIZE);
  }, [key]);

  const parentFolderId =
    directory.kind === "folder" ? directory.folder_id : null;
  const parentDirectory: ResourceManagerLogicDirectoryRef | null =
    directory.kind === "unclassified"
      ? { kind: "root" }
      : directory.kind !== "folder"
        ? null
        : state?.data?.current_folder?.parent_folder_id == null
          ? { kind: "root" }
          : {
              kind: "folder",
              folder_id: state.data.current_folder.parent_folder_id,
            };

  if (state?.data === null || state?.data === undefined) {
    return (
      <ResourceLogicExplorerFrame navigation={navigation} search={search} activeSearch={activeSearch} locationKey={key} statusMessage={statusMessage}
        actions={<ResourceLogicDesktopActions busy={busy} directory={directory} commands={commands} onReloadExternal={onReloadExternal} />} countLabel="目录尚未就绪"
        address={<nav className="resource-logic__desktop-breadcrumb" aria-label="当前位置"><button type="button" onClick={() => onActivateDirectory?.({ kind: "root" })}><Home size={16} />资源根目录</button></nav>}>
        <p
          className={`resource-logic__inline-state${
            state?.error === null || state?.error === undefined
              ? ""
              : " resource-logic__inline-state--error"
          }`}
          role={
            state?.error === null || state?.error === undefined
              ? undefined
              : "alert"
          }
        >
          {state?.error === null || state?.error === undefined
            ? "正在读取目录"
            : resourceLogicErrorLabel(state.error)}
        </p>
      </ResourceLogicExplorerFrame>
    );
  }

  const unclassifiedDirectory = directory.kind === "unclassified";
  const externalBucket =
    unclassifiedDirectory || directory.kind === "folder"
      ? (externalDirectoryIndex.get(
          directory.kind === "folder" ? directory.folder_id : null,
        ) ?? EMPTY_EXTERNAL_LOGIC_BUCKET)
      : EMPTY_EXTERNAL_LOGIC_BUCKET;
  const externalCollections = externalBucket.collections;
  const externalLoose = externalBucket.looseItems;
  let remainingEntrySlots = visibleEntryLimit;
  const visibleFolders = folders.slice(0, remainingEntrySlots);
  remainingEntrySlots -= visibleFolders.length;
  const visibleResources = resources.slice(0, remainingEntrySlots);
  remainingEntrySlots -= visibleResources.length;
  const visibleExternalCollections = externalCollections.slice(
    0,
    remainingEntrySlots,
  );
  remainingEntrySlots -= visibleExternalCollections.length;
  const visibleExternalLoose = externalLoose.slice(0, remainingEntrySlots);
  const directoryEntryCount =
    folders.length +
    resources.length +
    externalCollections.length +
    externalLoose.length;
  const empty =
    folders.length === 0 &&
    resources.length === 0 &&
    externalCollections.length === 0 &&
    externalLoose.length === 0;
  const selectedFolder = folders.find(folder => selectedKey === `folder:${folder.folder_id}`);
  const selectedPackage = resources.find(resource => selectedKey === `package:${resource.resource_id}`);
  const selectedCollection = externalCollections.find(collection => selectedKey === `external-collection:${collection.module_id}:${collection.external_resource_id}`);
  const selectedLoose = externalLoose.find(item => selectedKey === `external-item:${item.module_id}:${item.external_resource_id}`);
  const selectedExternal = selectedCollection ? externalLogicCollectionAsItem(selectedCollection) : selectedLoose;
  const selectedInfo: LogicDisplaySelection | null = selectedFolder ? { name: selectedFolder.name, kind: "逻辑目录", source: "" }
    : selectedKey === "folder:unclassified" ? { name: "未分类", kind: "逻辑目录", source: "" }
      : selectedPackage ? { name: selectedPackage.display_name || `未命名资源包 ${selectedPackage.resource_id}`, kind: "资源包", source: "本地" }
        : selectedExternal ? { name: selectedExternal.display_name, kind: selectedCollection ? "外部资源集合" : externalResourceVisual(selectedExternal).kind,
          source: selectedExternal.module_id, icon: <ExternalLogicItemIcon item={selectedExternal} size={52} /> } : null;
  const selectedCommands = <>
    {selectedFolder ? <>
      <button type="button" title="重命名逻辑文件夹" aria-label="重命名逻辑文件夹" disabled={busy || !commands.renameFolder} onClick={() => commands.renameFolder?.(selectedFolder)}><Pencil size={17} /></button>
      <button type="button" title="移动逻辑文件夹" aria-label="移动逻辑文件夹" disabled={busy || !commands.moveFolder} onClick={() => commands.moveFolder?.(selectedFolder)}><FolderInput size={17} /></button>
      <button type="button" title="移除逻辑文件夹关系" aria-label="移除逻辑文件夹关系" disabled={busy || !commands.deleteFolder} onClick={() => commands.deleteFolder?.(selectedFolder)}><Trash2 size={17} /></button>
    </> : selectedPackage ? <>
      <button type="button" title="移动资源包" aria-label="移动资源包" disabled={busy || !commands.movePackage} onClick={() => commands.movePackage?.(selectedPackage)}><FolderInput size={17} /></button>
      {selectedPackage.folder_id === null ? null : <button type="button" title="退回未分类" aria-label="退回未分类" disabled={busy || !commands.returnPackageToUnclassified} onClick={() => commands.returnPackageToUnclassified?.(selectedPackage)}><ArrowUp size={17} /></button>}
    </> : selectedCollection && selectedExternal ? <>
      <button type="button" title="移动外部资源包" aria-label="移动外部资源包" disabled={busy || !commands.moveExternalPackage} onClick={() => commands.moveExternalPackage?.(selectedExternal)}><FolderInput size={17} /></button>
      {directory.kind !== "folder" ? null : <button type="button" title="退回未分类" aria-label="退回未分类" disabled={busy || !commands.returnExternalPackageToUnclassified} onClick={() => commands.returnExternalPackageToUnclassified?.(selectedExternal)}><ArrowUp size={17} /></button>}
    </> : null}
  </>;

  if (openedPackage !== null) {
    return (
      <ResourceLogicExplorerFrame navigation={navigation} search={search} activeSearch={activeSearch} locationKey={key} statusMessage={statusMessage} actions={null} countLabel="资源包内容"
        selection={{ name: openedPackage.display_name || `未命名资源包 ${openedPackage.resource_id}`, kind: "资源包", source: "本地" }}
        address={<div className="resource-logic__desktop-toolbar">
          <button
            type="button"
            className="resource-logic__desktop-up"
            title="返回上级目录"
            aria-label="返回上级目录"
            onClick={() => setOpenedPackage(null)}
            {...effectAttributes("press_feedback")}
          >
            <ArrowUp size={17} aria-hidden="true" /><span>向上</span>
          </button>
          <nav
            className="resource-logic__desktop-breadcrumb"
            aria-label="当前位置"
          >
            <button
              type="button"
              onClick={() => onActivateDirectory?.({ kind: "root" })}
              {...effectAttributes("press_feedback")}
            >
              资源根目录
            </button>
            {directory.kind === "unclassified" ? (
              <span key="crumb:unclassified">
                <span aria-hidden="true">/</span>
                <button
                  type="button"
                  onClick={() =>
                    onActivateDirectory?.({ kind: "unclassified" })
                  }
                  {...effectAttributes("press_feedback")}
                >
                  未分类
                </button>
              </span>
            ) : null}
            <span>
              <span aria-hidden="true">/</span>
              <button
                type="button"
                aria-current="page"
                {...effectAttributes("press_feedback")}
              >
                {openedPackage.display_name ||
                  `未命名资源包 ${openedPackage.resource_id}`}
              </button>
            </span>
          </nav>
        </div>}>
        <ResourcePackageInline
          runtime={runtime}
          store={store}
          resource={openedPackage}
          {...(onUseLocal === undefined ? {} : { onUseLocal })}
        />
      </ResourceLogicExplorerFrame>
    );
  }

  if (openedExternalCollection !== null) {
    return (
      <ResourceLogicExplorerFrame navigation={navigation} search={search} activeSearch={activeSearch} locationKey={key} statusMessage={statusMessage} actions={null} countLabel={`${openedExternalCollection.items.length} 个资源项`}
        selection={{ name: openedExternalCollection.display_name, kind: "外部资源集合", source: openedExternalCollection.module_id,
          icon: <ExternalLogicItemIcon item={externalLogicCollectionAsItem(openedExternalCollection)} size={52} /> }}
        address={<div className="resource-logic__desktop-toolbar">
          <button
            type="button"
            className="resource-logic__desktop-up"
            title="返回上级目录"
            aria-label="返回上级目录"
            onClick={() => setOpenedExternalCollection(null)}
            {...effectAttributes("press_feedback")}
          >
            <ArrowUp size={17} aria-hidden="true" /><span>向上</span>
          </button>
          <nav
            className="resource-logic__desktop-breadcrumb"
            aria-label="当前位置"
          >
            <button
              type="button"
              onClick={() => onActivateDirectory?.({ kind: "root" })}
              {...effectAttributes("press_feedback")}
            >
              资源根目录
            </button>
            <span>
              <span aria-hidden="true">/</span>
              <button
                type="button"
                aria-current="page"
                {...effectAttributes("press_feedback")}
              >
                {openedExternalCollection.display_name ||
                  `外部资源包 ${openedExternalCollection.external_resource_id}`}
              </button>
            </span>
          </nav>
        </div>}>
        <div className="resource-logic__external-collection">
          {openedExternalCollection.items.length === 0 ? (
            <p className="resource-logic__inline-state">
              该外部资源包没有资源项
            </p>
          ) : (
            <ul className="resource-logic__external-collection-items">
              {openedExternalCollection.items
                .slice(0, visibleEntryLimit)
                .map((item) => (
                  <li key={`${item.module_id}:${item.external_resource_id}`}>
                    <ExternalLogicItemIcon item={item} size={22} />
                    <span className="resource-logic__external-collection-item-name">
                      {item.display_name ||
                        `外部资源 ${item.external_resource_id}`}
                    </span>
                    <button
                      type="button"
                      onClick={() => void onUseExternal?.(item)}
                      {...effectAttributes("press_feedback")}
                    >
                      使用
                    </button>
                  </li>
                ))}
              {openedExternalCollection.items.length <=
              visibleEntryLimit ? null : (
                <li>
                  <button
                    type="button"
                    className="resource-logic__load-more"
                    onClick={() =>
                      setVisibleEntryLimit(
                        (current) => current + LOGIC_NESTED_BATCH_SIZE,
                      )
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    显示更多外部资源
                  </button>
                </li>
              )}
            </ul>
          )}
        </div>
      </ResourceLogicExplorerFrame>
    );
  }

  return (
    <ResourceLogicExplorerFrame navigation={navigation} search={search} activeSearch={activeSearch} locationKey={key} statusMessage={statusMessage} selection={selectedInfo}
      countLabel={`${directoryEntryCount + (directory.kind === "root" ? 1 : 0)} 个项目`} descending={descending} onSort={() => setDescending(value => !value)}
      actions={<><ResourceLogicDesktopActions busy={busy} directory={directory} commands={commands} onReloadExternal={onReloadExternal} />{selectedCommands}</>}
      address={<div className="resource-logic__desktop-toolbar">
        <button
          type="button"
          className="resource-logic__desktop-up"
          disabled={parentDirectory === null}
          title="返回上一级"
          aria-label="返回上一级"
          onClick={() => {
            if (parentDirectory !== null)
              onActivateDirectory?.(parentDirectory);
          }}
          {...effectAttributes("press_feedback")}
        >
          <ArrowUp size={15} aria-hidden="true" />
          向上
        </button>
        <nav
          className="resource-logic__desktop-breadcrumb"
          aria-label="当前位置"
        >
          <button
            type="button"
            aria-current={directory.kind === "root" ? "page" : undefined}
            onClick={() => onActivateDirectory?.({ kind: "root" })}
            {...effectAttributes("press_feedback")}
          >
            资源根目录
          </button>
          {directory.kind === "unclassified" ? (
            <span key="crumb:unclassified">
              <span aria-hidden="true">/</span>
              <button
                type="button"
                aria-current="page"
                onClick={() => onActivateDirectory?.({ kind: "unclassified" })}
                {...effectAttributes("press_feedback")}
              >
                未分类
              </button>
            </span>
          ) : null}
          {(state.data.breadcrumbs ?? []).map((entry) => (
            <span key={`crumb:${entry.folder_id}`}>
              <span aria-hidden="true">/</span>
              <button
                type="button"
                aria-current={
                  directory.kind === "folder" &&
                  directory.folder_id === entry.folder_id
                    ? "page"
                    : undefined
                }
                onClick={() =>
                  onActivateDirectory?.({
                    kind: "folder",
                    folder_id: entry.folder_id,
                  })
                }
                {...effectAttributes("press_feedback")}
              >
                {entry.name}
              </button>
            </span>
          ))}
        </nav>
      </div>}>
      <section
        className="resource-logic__desktop"
        aria-label="当前目录内容"
        onClick={() => setSelectedKey(null)}
        onKeyDown={(event) => {
          if (event.key === "Escape") setSelectedKey(null);
        }}
        onContextMenu={(event) => {
          if (!editable || directory.kind === "unclassified") return;
          event.preventDefault();
          onMenu({
            kind: "background",
            parentFolderId,
            ...menuCoordinates(event as unknown as MouseEvent<HTMLElement>),
          });
        }}
      >
        <div className="resource-logic__columns" aria-hidden="true"><span>名称</span><span>类型</span><span>来源</span></div>
        <ResourceLogicTileOrder descending={descending}>
        {directory.kind === "root" ? (
          <ResourceDesktopTile
            key="folder:unclassified"
            tileKey="folder:unclassified"
            icon={<WorkspaceItemIcon kind="folder" size={38} />}
            label="未分类"
            kindClass="resource-logic__desktop-item--folder"
            selected={selectedKey === "folder:unclassified"}
            onSelect={setSelectedKey}
            onActivate={() => onActivateDirectory?.({ kind: "unclassified" })}
            onDragOver={(event) => {
              if (!editable) return;
              event.preventDefault();
              event.dataTransfer.dropEffect = "move";
            }}
            onDrop={(event) => {
              if (!editable) return;
              event.preventDefault();
              event.stopPropagation();
              const payload = readDragPayload(event);
              if (payload?.kind === "package") {
                commands.dropPackage?.(
                  payload.resourceId,
                  null,
                  payload.folderId,
                );
              }
              if (payload?.kind === "external") {
                commands.dropExternalPackage?.(
                  payload.moduleId,
                  payload.externalResourceId,
                  null,
                );
              }
            }}
          />
        ) : null}
        {visibleFolders.map((folder) => (
          <ResourceDesktopTile
            key={`folder:${folder.folder_id}`}
            tileKey={`folder:${folder.folder_id}`}
            icon={<WorkspaceItemIcon kind="folder" size={38} />}
            label={folder.name}
            kindClass="resource-logic__desktop-item--folder"
            selected={selectedKey === `folder:${folder.folder_id}`}
            onSelect={setSelectedKey}
            onActivate={() =>
              onActivateDirectory?.({
                kind: "folder",
                folder_id: folder.folder_id,
              })
            }
            draggable={editable}
            onDragStart={(event) =>
              beginDrag(event, { kind: "folder", folderId: folder.folder_id })
            }
            onDragOver={(event) => {
              if (!editable) return;
              event.preventDefault();
              event.dataTransfer.dropEffect = "move";
            }}
            onDrop={(event) => {
              if (!editable) return;
              event.preventDefault();
              event.stopPropagation();
              const payload = readDragPayload(event);
              if (payload?.kind === "folder") {
                commands.dropFolder?.(payload.folderId, folder.folder_id);
              }
              if (payload?.kind === "package") {
                commands.dropPackage?.(
                  payload.resourceId,
                  folder.folder_id,
                  payload.folderId,
                );
              }
              if (payload?.kind === "external") {
                commands.dropExternalPackage?.(
                  payload.moduleId,
                  payload.externalResourceId,
                  folder.folder_id,
                );
              }
            }}
            onMenu={
              editable
                ? (event) => {
                    onMenu({
                      kind: "folder",
                      folder,
                      ...menuCoordinates(event),
                    });
                  }
                : undefined
            }
          />
        ))}
        {visibleResources.map((resource) => (
          <ResourceDesktopTile
            key={`package:${resource.resource_id}`}
            tileKey={`package:${resource.resource_id}`}
            icon={<WorkspaceItemIcon kind="package" size={38} />}
            label={
              resource.display_name || `未命名资源包 ${resource.resource_id}`
            }
            badge="本地"
            kindClass="resource-logic__desktop-item--package"
            selected={selectedKey === `package:${resource.resource_id}`}
            onSelect={setSelectedKey}
            onActivate={() => setOpenedPackage(resource)}
            draggable={editable}
            onDragStart={(event) =>
              beginDrag(event, {
                kind: "package",
                resourceId: resource.resource_id,
                folderId: resource.folder_id,
              })
            }
            onMenu={
              editable
                ? (event) => {
                    onMenu({
                      kind: "package",
                      resource,
                      ...menuCoordinates(event),
                    });
                  }
                : undefined
            }
          />
        ))}
        {visibleExternalCollections.map((collection) => {
          const item = externalLogicCollectionAsItem(collection);
          const visual = externalLogicCollectionCanUse(collection)
            ? externalResourceVisual(item)
            : externalCollectionVisual();
          return (
            <ResourceDesktopTile
              key={`external-collection:${collection.module_id}:${collection.external_resource_id}`}
              tileKey={`external-collection:${collection.module_id}:${collection.external_resource_id}`}
              icon={visual.icon}
              label={collection.display_name}
              badge={visual.kind}
              kindClass="resource-logic__desktop-item--external"
              selected={
                selectedKey ===
                `external-collection:${collection.module_id}:${collection.external_resource_id}`
              }
              onSelect={setSelectedKey}
              onActivate={
                externalLogicCollectionCanUse(collection)
                  ? () => void onUseExternal?.(item)
                  : externalLogicCollectionCanOpen(collection)
                    ? () => {
                        setVisibleEntryLimit(LOGIC_NESTED_BATCH_SIZE);
                        setOpenedExternalCollection(collection);
                      }
                    : undefined
              }
              draggable={editable}
              onDragStart={(event) =>
                beginDrag(event, {
                  kind: "external",
                  moduleId: collection.module_id,
                  externalResourceId: collection.external_resource_id,
                })
              }
              onMenu={
                editable
                  ? (event) => {
                      onMenu({
                        kind: "external",
                        item,
                        movable: true,
                        ...menuCoordinates(event),
                      });
                    }
                  : undefined
              }
            />
          );
        })}
        {visibleExternalLoose.map((item) => {
          const visual = externalResourceVisual(item);
          return (
            <ResourceDesktopTile
              key={`external-item:${item.module_id}:${item.external_resource_id}`}
              tileKey={`external-item:${item.module_id}:${item.external_resource_id}`}
              icon={visual.icon}
              label={item.display_name}
              badge={visual.kind}
              kindClass="resource-logic__desktop-item--external"
              selected={
                selectedKey ===
                `external-item:${item.module_id}:${item.external_resource_id}`
              }
              onSelect={setSelectedKey}
              onActivate={() => void onUseExternal?.(item)}
              onMenu={
                editable
                  ? (event) => {
                      onMenu({
                        kind: "external",
                        item,
                        movable: false,
                        ...menuCoordinates(event),
                      });
                    }
                  : undefined
              }
            />
          );
        })}
        {empty && directory.kind !== "root" ? (
          <p className="resource-logic__inline-state">当前目录为空</p>
        ) : null}
        {directoryEntryCount <= visibleEntryLimit ? null : (
          <button
            type="button"
            className="resource-logic__load-more resource-logic__load-more--desktop"
            onClick={(event) => {
              event.stopPropagation();
              setVisibleEntryLimit(
                (current) => current + LOGIC_DESKTOP_BATCH_SIZE,
              );
            }}
            {...effectAttributes("press_feedback")}
          >
            显示更多资源
          </button>
        )}
        </ResourceLogicTileOrder>
      </section>
    </ResourceLogicExplorerFrame>
  );
}

async function collectFolders(
  store: ResourceLogicStore,
  runtime: ResourceManagerRuntimePort,
): Promise<readonly FolderDestination[]> {
  const invalidationEpoch = store.getSnapshot().invalidationEpoch;
  const cached = folderDestinationCache.get(store);
  if (cached?.invalidationEpoch === invalidationEpoch) return cached.operation;
  const visited = new Set<number>();
  async function visit(
    directory: ResourceManagerLogicDirectoryRef,
    depth: number,
  ): Promise<FolderDestination[]> {
    const data = await store.readDirectoryForTraversal(directory);
    const folders = sortedFolders(data.folders).filter((folder) => {
      if (visited.has(folder.folder_id)) return false;
      visited.add(folder.folder_id);
      return true;
    });
    const result: FolderDestination[] = [];
    for (let offset = 0; offset < folders.length; offset += 8) {
      const batch = folders.slice(offset, offset + 8);
      const descendants = await Promise.all(
        batch.map((folder) =>
          visit({ kind: "folder", folder_id: folder.folder_id }, depth + 1),
        ),
      );
      batch.forEach((folder, index) => {
        result.push(
          {
            folderId: folder.folder_id,
            parentFolderId: folder.parent_folder_id,
            name: folder.name,
            depth,
          },
          ...(descendants[index] ?? []),
        );
      });
    }
    return result;
  }
  async function loadFlatCatalog(): Promise<FolderDestination[]> {
    if (typeof runtime.loadLogicFolderCatalog !== "function") {
      return visit({ kind: "root" }, 0);
    }
    const catalog = await runtime.loadLogicFolderCatalog();
    const childrenByParent = new Map<
      number | null,
      Array<(typeof catalog.folders)[number]>
    >();
    for (const folder of catalog.folders) {
      const children = childrenByParent.get(folder.parent_folder_id) ?? [];
      children.push(folder);
      childrenByParent.set(folder.parent_folder_id, children);
    }
    for (const children of childrenByParent.values()) {
      children.sort(
        (left, right) =>
          nameCollator.compare(left.name, right.name) ||
          left.folder_id - right.folder_id,
      );
    }
    const result: FolderDestination[] = [];
    const pending = (childrenByParent.get(null) ?? [])
      .slice()
      .reverse()
      .map((folder) => ({ folder, depth: 0 }));
    while (pending.length > 0) {
      const current = pending.pop();
      if (current === undefined) break;
      result.push({
        folderId: current.folder.folder_id,
        parentFolderId: current.folder.parent_folder_id,
        name: current.folder.name,
        depth: current.depth,
      });
      const children = childrenByParent.get(current.folder.folder_id) ?? [];
      for (let index = children.length - 1; index >= 0; index -= 1) {
        const child = children[index];
        if (child !== undefined) {
          pending.push({ folder: child, depth: current.depth + 1 });
        }
      }
    }
    return result;
  }
  const operation = loadFlatCatalog().catch((error: unknown) => {
    const current = folderDestinationCache.get(store);
    if (current?.operation === operation) folderDestinationCache.delete(store);
    throw error;
  });
  folderDestinationCache.set(store, { invalidationEpoch, operation });
  return operation;
}

const folderDestinationCache = new WeakMap<
  ResourceLogicStore,
  Readonly<{
    invalidationEpoch: number;
    operation: Promise<readonly FolderDestination[]>;
  }>
>();

function folderSubtree(
  destinations: readonly FolderDestination[],
  folderId: number,
): ReadonlySet<number> {
  const folderIds = new Set<number>([folderId]);
  const childrenByParent = new Map<number, number[]>();
  for (const destination of destinations) {
    if (destination.parentFolderId === null) continue;
    const children = childrenByParent.get(destination.parentFolderId) ?? [];
    children.push(destination.folderId);
    childrenByParent.set(destination.parentFolderId, children);
  }
  const pending = [folderId];
  while (pending.length > 0) {
    const current = pending.pop();
    if (current === undefined) break;
    for (const child of childrenByParent.get(current) ?? []) {
      if (folderIds.has(child)) continue;
      folderIds.add(child);
      pending.push(child);
    }
  }
  return folderIds;
}

export function ResourceLogicManagerPage({
  runtime = resourceManagerRuntime,
  onViewInIndex,
  onLocateExternal,
  onOpenComponent,
}: Readonly<{
  runtime?: ResourceManagerRuntimePort;
  onViewInIndex: (target: ResourceManagerLogicIndexTargetResult) => void;
  onLocateExternal?: (
    target: Readonly<{
      moduleId: string;
      externalResourceId: number;
    }>,
  ) => void;
  onOpenComponent?: (
    componentId: string,
    instanceId?: string | null,
    createNew?: boolean,
  ) => Promise<Readonly<{ status: string }>>;
}>) {
  const { store, snapshot } = useResourceLogicStore(runtime);
  const [directory, setDirectory] = useState<ResourceManagerLogicDirectoryRef>({
    kind: "root",
  });
  const [menu, setMenu] = useState<LogicMenuState | null>(null);
  const [dialog, setDialog] = useState<FolderDialogState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [searchDraft, setSearchDraft] = useState("");
  const [searchTerm, setSearchTerm] = useState("");
  const externalProjection = useExternalLogicProjection(
    runtime,
    true,
    (cause) => {
      setError(resourceLogicErrorLabel(cause, "外部索引读取失败"));
    },
  );
  const externalSnapshot = externalProjection.snapshot;
  const setExternalSnapshot = externalProjection.setSnapshot;
  const reloadExternal = externalProjection.reload;
  const resourceUse = useMemo(
    () => createResourceUseCoordinator(onOpenComponent),
    [onOpenComponent],
  );
  const currentState = snapshot.directories.get(
    resourceLogicDirectoryKey(directory),
  );

  const useLocal = useCallback(
    async (resourceId: number, itemId: string): Promise<void> => {
      setError(null);
      try {
        const result = await resourceUse.use({
          kind: "local",
          resource_id: resourceId,
          item_id: itemId,
        });
        if (result.status === "unsupported") {
          setError("当前软件不支持该格式文件的运用");
        }
      } catch (cause) {
        setError(resourceLogicErrorLabel(cause, "无法使用该本地资源"));
      }
    },
    [resourceUse],
  );

  const useExternal = useCallback(
    async (item: ResourceManagerExternalLogicItem): Promise<void> => {
      setError(null);
      try {
        const result = await resourceUse.use(
          {
            kind: "external",
            module_id: item.module_id,
            module_resource_id: item.external_resource_id,
          },
          { instancePolicy: "always_create" },
        );
        if (result.status === "unsupported") {
          setError("当前软件不支持该外部资源的使用管道");
        }
      } catch (cause) {
        setError(resourceLogicErrorLabel(cause, "无法使用该外部资源"));
      }
    },
    [resourceUse],
  );

  useEffect(() => {
    void store.loadDirectory(directory).catch(() => undefined);
  }, [directory, store]);

  useEffect(() => {
    if (menu === null || typeof document === "undefined") return;
    const close = () => setMenu(null);
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, [menu]);

  async function runMutation(
    operation: () => Promise<unknown>,
    success: string,
    options: Readonly<{
      invalidateDirectories?: boolean;
      afterSuccess?: () => void;
    }> = {},
  ) {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await operation();
      setDialog(null);
      options.afterSuccess?.();
      if (options.invalidateDirectories !== false) {
        store.invalidateDirectories();
        void store.loadDirectory(directory, true).catch(() => undefined);
      }
      setNotice(success);
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "整理操作未完成"));
    } finally {
      setBusy(false);
    }
  }

  async function reveal(
    target: ResourceManagerLogicTarget,
    mode: "open_directory" | "select_target",
  ) {
    setMenu(null);
    try {
      await runtime.revealLogicTarget({ ...logicTargetSelector(target), mode });
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "无法打开资源位置"));
    }
  }

  async function viewInIndex(target: ResourceManagerLogicTarget) {
    setMenu(null);
    try {
      const resolved = await runtime.resolveLogicIndexTarget(
        logicTargetSelector(target),
      );
      onViewInIndex(resolved);
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "无法在资源索引中定位"));
    }
  }

  function openExternalLink(item: ResourceManagerExternalLogicItem) {
    setMenu(null);
    if (item.canonical_url !== null && item.canonical_url !== undefined) {
      window.open(item.canonical_url, "_blank", "noopener,noreferrer");
    } else {
      setError("该外部资源没有网址");
    }
  }

  function locateExternal(item: ResourceManagerExternalLogicItem) {
    setMenu(null);
    onLocateExternal?.({
      moduleId: item.module_id,
      externalResourceId: item.external_resource_id,
    });
  }

  function applyExternalPackageMove(
    moduleId: string,
    externalResourceId: number,
    folderId: number | null,
    knownPreviousFolderId?: number | null,
  ) {
    const previousFolderId =
      knownPreviousFolderId === undefined
        ? externalSnapshot === null
          ? undefined
          : externalLogicFolderId(
              externalSnapshot,
              moduleId,
              externalResourceId,
            )
        : knownPreviousFolderId;
    if (previousFolderId !== undefined) {
      store.applyExternalPackageMove(previousFolderId, folderId);
    }
    setExternalSnapshot((current) =>
      current === null
        ? current
        : moveExternalLogicSnapshot(
            current,
            moduleId,
            externalResourceId,
            folderId,
          ),
    );
  }

  function applyLocalPackageMove(
    resourceId: number,
    previousFolderId: number | null,
    folderId: number | null,
  ) {
    store.applyPackageMove(resourceId, previousFolderId, folderId);
  }

  function finishFolderDelete(folder: ResourceManagerLogicFolderSummary) {
    const selectedFolderWasDeleted =
      directory.kind === "folder" &&
      (directory.folder_id === folder.folder_id ||
        (currentState?.data?.breadcrumbs.some(
          (breadcrumb) => breadcrumb.folder_id === folder.folder_id,
        ) ??
          false));
    if (selectedFolderWasDeleted) {
      const nextDirectory: ResourceManagerLogicDirectoryRef =
        folder.parent_folder_id === null
          ? { kind: "root" }
          : { kind: "folder", folder_id: folder.parent_folder_id };
      setDirectory(nextDirectory);
      setDialog(null);
      store.invalidate();
      void store.loadDirectory(nextDirectory, true).catch(() => undefined);
      setNotice("逻辑文件夹已删除，资源包未被删除");
      return;
    }
    setDialog(null);
    store.invalidate();
    void store.loadDirectory(directory, true).catch(() => undefined);
    setNotice("逻辑文件夹已删除，资源包未被删除");
  }

  async function prepareFolderMove(folder: ResourceManagerLogicFolderSummary) {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const destinations = await collectFolders(store, runtime);
      const subtree = folderSubtree(destinations, folder.folder_id);
      setDialog({
        kind: "move_folder",
        folder,
        destinationId: folder.parent_folder_id,
        destinations: destinations.filter(
          (candidate) => !subtree.has(candidate.folderId),
        ),
      });
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause));
    } finally {
      setBusy(false);
    }
  }

  async function preparePackageMove(
    resource: ResourceManagerLogicPackageSummary,
  ) {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setDialog({
        kind: "move_package",
        resource,
        destinationId: resource.folder_id,
        destinations: await collectFolders(store, runtime),
      });
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause));
    } finally {
      setBusy(false);
    }
  }

  async function prepareExternalPackageMove(
    item: ResourceManagerExternalLogicItem,
  ) {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      setDialog({
        kind: "move_external_package",
        item,
        destinationId: item.folder_id,
        destinations: await collectFolders(store, runtime),
      });
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause));
    } finally {
      setBusy(false);
    }
  }

  async function prepareFolderDelete(
    folder: ResourceManagerLogicFolderSummary,
  ) {
    if (busy) return;
    if (folder.child_folder_count === 0 && folder.package_count === 0) {
      setDialog({
        kind: "delete",
        folder,
        childFolderCount: 0,
        packageCount: 0,
      });
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const preview = await runtime.deleteLogicFolder({
        folder_id: folder.folder_id,
        confirm_non_empty: false,
        expected_descendant_folder_count: null,
        expected_package_location_count: null,
      });
      if (preview.requires_confirmation && !preview.deleted) {
        setDialog({
          kind: "delete",
          folder,
          childFolderCount: preview.descendant_folder_count,
          packageCount: preview.package_location_count,
        });
      } else if (preview.deleted) {
        finishFolderDelete(folder);
      } else {
        setError("无法确认逻辑文件夹的当前内容");
      }
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause));
    } finally {
      setBusy(false);
    }
  }

  async function confirmFolderDelete(
    state: Extract<FolderDialogState, { kind: "delete" }>,
  ) {
    if (busy) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const confirmNonEmpty =
        state.childFolderCount > 0 || state.packageCount > 0;
      const result = await runtime.deleteLogicFolder({
        folder_id: state.folder.folder_id,
        confirm_non_empty: confirmNonEmpty,
        expected_descendant_folder_count: confirmNonEmpty
          ? state.childFolderCount
          : null,
        expected_package_location_count: confirmNonEmpty
          ? state.packageCount
          : null,
      });
      if (result.deleted) {
        finishFolderDelete(state.folder);
      } else if (result.requires_confirmation) {
        setDialog({
          ...state,
          childFolderCount: result.descendant_folder_count,
          packageCount: result.package_location_count,
        });
        setNotice("目录内容已经变化，请按最新数量再次确认");
      } else {
        setError("逻辑文件夹未删除");
      }
    } catch (cause) {
      setError(resourceLogicErrorLabel(cause, "逻辑文件夹未删除"));
    } finally {
      setBusy(false);
    }
  }

  const commands: TreeCommands = {
    createFolder: (parentFolderId) =>
      setDialog({ kind: "create", parentFolderId, name: "" }),
    renameFolder: (folder) =>
      setDialog({ kind: "rename", folder, name: folder.name }),
    moveFolder: (folder) => void prepareFolderMove(folder),
    deleteFolder: (folder) => void prepareFolderDelete(folder),
    refreshFolder: (folder) => {
      store.invalidateResourceProjection();
      void store
        .loadDirectory({ kind: "folder", folder_id: folder.folder_id }, true)
        .catch((cause) => setError(resourceLogicErrorLabel(cause)));
    },
    refreshDirectory: (directory) => {
      store.invalidateResourceProjection();
      void store
        .loadDirectory(directory, true)
        .catch((cause) => setError(resourceLogicErrorLabel(cause)));
    },
    movePackage: (resource) => void preparePackageMove(resource),
    moveExternalPackage: (item) => void prepareExternalPackageMove(item),
    returnPackageToUnclassified: (resource) =>
      void runMutation(
        () =>
          runtime.moveLogicPackage({
            resource_id: resource.resource_id,
            folder_id: null,
          }),
        "资源包已移回未分类",
        {
          invalidateDirectories: false,
          afterSuccess: () =>
            applyLocalPackageMove(
              resource.resource_id,
              resource.folder_id,
              null,
            ),
        },
      ),
    returnExternalPackageToUnclassified: (item) =>
      void runMutation(
        () =>
          runtime.moveExternalLogicPackage({
            module_id: item.module_id,
            external_resource_id: item.external_resource_id,
            folder_id: null,
          }),
        "外部资源包已移回未分类",
        {
          invalidateDirectories: false,
          afterSuccess: () =>
            applyExternalPackageMove(
              item.module_id,
              item.external_resource_id,
              null,
              item.folder_id,
            ),
        },
      ),
    dropFolder: (folderId, parentFolderId) =>
      void runMutation(
        () =>
          runtime.moveLogicFolder({
            folder_id: folderId,
            parent_folder_id: parentFolderId,
          }),
        "逻辑文件夹已移动",
      ),
    dropPackage: (resourceId, folderId, previousFolderId) =>
      void runMutation(
        () =>
          runtime.moveLogicPackage({
            resource_id: resourceId,
            folder_id: folderId,
          }),
        folderId === null ? "资源包已移回未分类" : "资源包已移动",
        previousFolderId === undefined
          ? {}
          : {
              invalidateDirectories: false,
              afterSuccess: () =>
                applyLocalPackageMove(resourceId, previousFolderId, folderId),
            },
      ),
    dropExternalPackage: (moduleId, externalResourceId, folderId) =>
      void runMutation(
        () =>
          runtime.moveExternalLogicPackage({
            module_id: moduleId,
            external_resource_id: externalResourceId,
            folder_id: folderId,
          }),
        folderId === null ? "外部资源包已移回未分类" : "外部资源包已移动",
        {
          invalidateDirectories: false,
          afterSuccess: () =>
            applyExternalPackageMove(moduleId, externalResourceId, folderId),
        },
      ),
  };

  return (
    <section
      className="system-surface resource-logic"
      aria-label="资源逻辑管理"
    >
      <header className="resource-logic__identity"><WorkspaceItemIcon kind="package" size={20} /><h1>资源逻辑管理</h1></header>
      {error === null ? null : (
        <div className="resource-logic__feedback">
          {error === null ? null : <p role="alert">{error}</p>}
        </div>
      )}
      <div className="resource-logic__workspace" aria-busy={busy}>
        <main
          className="resource-logic__directory-pane"
          aria-label="当前目录内容"
        >
          <ResourceLogicDesktopPane
            activeSearch={searchTerm}
            statusMessage={notice}
            navigation={<ResourceLogicTree runtime={runtime} selectedDirectory={directory} editable commands={commands}
              externalSnapshot={externalSnapshot} filterText={searchTerm} onActivateDirectory={setDirectory}
              onUseLocal={useLocal} onUseExternal={useExternal} onActionError={setError}
              onViewInIndex={async (target) => {
                const resolved = await runtime.resolveLogicIndexTarget(logicTargetSelector(target)); onViewInIndex(resolved);
              }} onLocateExternal={locateExternal} />}
            search={<search className="resource-logic__search"><Search size={16} aria-hidden="true" /><input value={searchDraft}
              aria-label="搜索资源逻辑目录" placeholder="搜索逻辑目录" onChange={event => setSearchDraft(event.currentTarget.value)}
              onKeyDown={event => { if (event.key === "Enter") setSearchTerm(searchDraft.trim()); }} />
              <button type="button" title="搜索" aria-label="搜索资源逻辑目录" onClick={() => setSearchTerm(searchDraft.trim())}><Search size={15} /></button>
              <button type="button" title="取消搜索" aria-label="取消资源逻辑搜索" disabled={searchDraft === "" && searchTerm === ""}
                onClick={() => { setSearchDraft(""); setSearchTerm(""); }}><X size={15} /></button></search>}
            runtime={runtime}
            store={store}
            snapshot={snapshot}
            directory={directory}
            editable
            busy={busy}
            commands={commands}
            externalSnapshot={externalSnapshot}
            onReloadExternal={reloadExternal}
            onActivateDirectory={setDirectory}
            onUseLocal={useLocal}
            onUseExternal={useExternal}
            onMenu={setMenu}
          />
        </main>
      </div>
      {dialog === null ? null : (
        <ResourceLogicDialog
          state={dialog}
          busy={busy}
          onChange={setDialog}
          onCancel={() => setDialog(null)}
          onConfirm={() => {
            if (dialog.kind === "create") {
              void runMutation(
                () =>
                  runtime.createLogicFolder({
                    parent_folder_id: dialog.parentFolderId,
                    name: dialog.name.trim(),
                  }),
                "逻辑文件夹已建立",
              );
            }
            if (dialog.kind === "rename") {
              void runMutation(
                () =>
                  runtime.renameLogicFolder({
                    folder_id: dialog.folder.folder_id,
                    name: dialog.name.trim(),
                  }),
                "逻辑文件夹已重命名",
              );
            }
            if (dialog.kind === "delete") {
              void confirmFolderDelete(dialog);
            }
            if (dialog.kind === "move_folder") {
              void runMutation(
                () =>
                  runtime.moveLogicFolder({
                    folder_id: dialog.folder.folder_id,
                    parent_folder_id: dialog.destinationId,
                  }),
                "逻辑文件夹已移动",
              );
            }
            if (dialog.kind === "move_package") {
              void runMutation(
                () =>
                  runtime.moveLogicPackage({
                    resource_id: dialog.resource.resource_id,
                    folder_id: dialog.destinationId,
                  }),
                dialog.destinationId === null
                  ? "资源包已移回未分类"
                  : "资源包已移动",
                {
                  invalidateDirectories: false,
                  afterSuccess: () =>
                    applyLocalPackageMove(
                      dialog.resource.resource_id,
                      dialog.resource.folder_id,
                      dialog.destinationId,
                    ),
                },
              );
            }
            if (dialog.kind === "move_external_package") {
              void runMutation(
                () =>
                  runtime.moveExternalLogicPackage({
                    module_id: dialog.item.module_id,
                    external_resource_id: dialog.item.external_resource_id,
                    folder_id: dialog.destinationId,
                  }),
                dialog.destinationId === null
                  ? "外部资源包已移回未分类"
                  : "外部资源包已移动",
                {
                  invalidateDirectories: false,
                  afterSuccess: () =>
                    applyExternalPackageMove(
                      dialog.item.module_id,
                      dialog.item.external_resource_id,
                      dialog.destinationId,
                      dialog.item.folder_id,
                    ),
                },
              );
            }
          }}
        />
      )}
      {menu === null ? null : (
        <ResourceLogicContextMenu
          menu={menu}
          editable
          onClose={() => setMenu(null)}
          onReveal={reveal}
          onViewInIndex={viewInIndex}
          onOpenExternalLink={openExternalLink}
          onLocateExternal={locateExternal}
          commands={commands}
        />
      )}
    </section>
  );
}

function FolderDestinationPicker({
  destinations,
  value,
  onChange,
  disabled,
  rootLabel,
}: Readonly<{
  destinations: readonly FolderDestination[];
  value: number | null;
  onChange: (folderId: number | null) => void;
  disabled: boolean;
  rootLabel: string;
}>) {
  return (
    <div
      className="resource-logic__folder-picker"
      role="listbox"
      aria-label="目标位置"
    >
      <button
        type="button"
        role="option"
        aria-selected={value === null}
        className={value === null ? "is-selected" : undefined}
        disabled={disabled}
        onClick={() => onChange(null)}
        {...effectAttributes("press_feedback")}
      >
        <Folder size={14} aria-hidden="true" />
        <span>{rootLabel}</span>
        <Check
          className="resource-logic__folder-picker-check"
          size={14}
          aria-hidden="true"
        />
      </button>
      {destinations.map((destination) => (
        <button
          key={destination.folderId}
          type="button"
          role="option"
          aria-selected={value === destination.folderId}
          className={value === destination.folderId ? "is-selected" : undefined}
          disabled={disabled}
          style={
            {
              "--resource-logic-picker-depth": destination.depth,
            } as CSSProperties
          }
          onClick={() => onChange(destination.folderId)}
          {...effectAttributes("press_feedback")}
        >
          <Folder size={14} aria-hidden="true" />
          <span>{destination.name}</span>
          <Check
            className="resource-logic__folder-picker-check"
            size={14}
            aria-hidden="true"
          />
        </button>
      ))}
    </div>
  );
}

function ResourceLogicDialog({
  state,
  busy,
  onChange,
  onCancel,
  onConfirm,
}: Readonly<{
  state: FolderDialogState;
  busy: boolean;
  onChange: (state: FolderDialogState) => void;
  onCancel: () => void;
  onConfirm: () => void;
}>) {
  const isNameDialog = state.kind === "create" || state.kind === "rename";
  const nameInputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (isNameDialog) nameInputRef.current?.focus();
  }, [isNameDialog]);
  const title =
    state.kind === "create"
      ? "新建逻辑文件夹"
      : state.kind === "rename"
        ? "重命名逻辑文件夹"
        : state.kind === "delete"
          ? "删除逻辑文件夹"
          : state.kind === "move_folder"
            ? "移动逻辑文件夹"
            : state.kind === "move_external_package"
              ? "移动外部资源包"
              : "移动资源包";
  const nameValid =
    !isNameDialog ||
    (state.name.trim().length >= 1 && state.name.trim().length <= 128);
  return (
    <div className="resource-logic__modal-layer" role="presentation">
      <form
        className="resource-logic__dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="resource-logic-dialog-title"
        onSubmit={(event) => {
          event.preventDefault();
          if (nameValid) onConfirm();
        }}
      >
        <header>
          <h2 id="resource-logic-dialog-title">{title}</h2>
          <button
            type="button"
            aria-label="关闭"
            title="关闭"
            disabled={busy}
            onClick={onCancel}
            {...effectAttributes("press_feedback")}
          >
            <X size={17} aria-hidden="true" />
          </button>
        </header>
        <div className="resource-logic__dialog-content">
          {state.kind === "create" || state.kind === "rename" ? (
            <label>
              <span>文件夹名称</span>
              <input
                ref={nameInputRef}
                maxLength={128}
                value={state.name}
                onChange={(event) =>
                  onChange({ ...state, name: event.currentTarget.value })
                }
              />
              <small>1 至 128 个字符，同一级不能重名。</small>
            </label>
          ) : null}
          {state.kind === "delete" ? (
            <div className="resource-logic__delete-copy">
              <p>删除“{state.folder.name}”及其逻辑子树？</p>
              <dl>
                <div>
                  <dt>子文件夹</dt>
                  <dd>{state.childFolderCount}</dd>
                </div>
                <div>
                  <dt>资源包位置</dt>
                  <dd>{state.packageCount}</dd>
                </div>
              </dl>
              <p>
                只删除整理关系；资源包、资源项、索引记录和本机文件均不会删除。仍存在的资源包会回到未分类。
              </p>
            </div>
          ) : null}
          {state.kind === "move_folder" ||
          state.kind === "move_package" ||
          state.kind === "move_external_package" ? (
            <div className="resource-logic__dialog-field">
              <span>目标位置</span>
              <FolderDestinationPicker
                destinations={state.destinations}
                value={state.destinationId}
                disabled={busy}
                rootLabel={
                  state.kind === "move_folder" ? "资源根目录" : "未分类"
                }
                onChange={(destinationId) =>
                  onChange({ ...state, destinationId })
                }
              />
            </div>
          ) : null}
        </div>
        <footer>
          <button
            type="button"
            disabled={busy}
            onClick={onCancel}
            {...effectAttributes("press_feedback")}
          >
            取消
          </button>
          <button
            type="submit"
            className={
              state.kind === "delete"
                ? "resource-logic__danger-button"
                : undefined
            }
            disabled={busy || !nameValid}
            {...effectAttributes("press_feedback")}
          >
            {state.kind === "delete" ? (
              <Trash2 size={15} aria-hidden="true" />
            ) : null}
            {busy ? "正在处理" : "确认"}
          </button>
        </footer>
      </form>
    </div>
  );
}
