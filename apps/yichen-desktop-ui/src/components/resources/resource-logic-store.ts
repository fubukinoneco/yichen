import { useMemo, useSyncExternalStore } from "react";

import type {
  ResourceManagerLogicDirectoryRef,
  ResourceManagerLogicLoadResult,
  ResourceManagerLogicPackageTree,
  ResourceManagerRuntimePort,
} from "../../platform/resource-manager-runtime.js";

export type ResourceLogicLoadState<T> = Readonly<{
  data: T | null;
  loading: boolean;
  error: unknown | null;
}>;

export type ResourceLogicStoreSnapshot = Readonly<{
  revision: number;
  invalidationEpoch: number;
  directories: ReadonlyMap<
    string,
    ResourceLogicLoadState<ResourceManagerLogicLoadResult>
  >;
  packageTrees: ReadonlyMap<
    number,
    ResourceLogicLoadState<ResourceManagerLogicPackageTree>
  >;
}>;

export function resourceLogicDirectoryKey(
  directory: ResourceManagerLogicDirectoryRef,
): string {
  return directory.kind === "folder"
    ? `folder:${directory.folder_id}`
    : directory.kind;
}

function directoryRequest(directory: ResourceManagerLogicDirectoryRef) {
  return directory.kind === "folder"
    ? ({ scope: "folder", folder_id: directory.folder_id } as const)
    : ({ scope: directory.kind, folder_id: null } as const);
}

export class ResourceLogicStore {
  private readonly listeners = new Set<() => void>();
  private readonly directoryLoads = new Map<
    string,
    Promise<ResourceManagerLogicLoadResult>
  >();
  private readonly packageTreeLoads = new Map<
    number,
    Promise<ResourceManagerLogicPackageTree>
  >();
  private snapshot: ResourceLogicStoreSnapshot = {
    revision: 0,
    invalidationEpoch: 0,
    directories: new Map(),
    packageTrees: new Map(),
  };

  constructor(private readonly runtime: ResourceManagerRuntimePort) {}

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  readonly getSnapshot = (): ResourceLogicStoreSnapshot => this.snapshot;

  async loadDirectory(
    directory: ResourceManagerLogicDirectoryRef,
    force = false,
  ): Promise<ResourceManagerLogicLoadResult> {
    const key = resourceLogicDirectoryKey(directory);
    const current = this.snapshot.directories.get(key);
    if (!force && current?.data !== null && current?.data !== undefined) {
      return current.data;
    }
    const pending = this.directoryLoads.get(key);
    if (pending !== undefined) return pending;

    this.setDirectory(key, {
      data: current?.data ?? null,
      loading: true,
      error: null,
    });
    const operation: Promise<ResourceManagerLogicLoadResult> = this.runtime
      .loadLogic(directoryRequest(directory))
      .then((data) => {
        if (this.directoryLoads.get(key) === operation) {
          this.setDirectory(key, { data, loading: false, error: null });
        }
        return data;
      })
      .catch((error: unknown) => {
        if (this.directoryLoads.get(key) === operation) {
          this.setDirectory(key, {
            data: current?.data ?? null,
            loading: false,
            error,
          });
        }
        throw error;
      })
      .finally(() => {
        if (this.directoryLoads.get(key) === operation) {
          this.directoryLoads.delete(key);
        }
      });
    this.directoryLoads.set(key, operation);
    return operation;
  }

  async readDirectoryForTraversal(
    directory: ResourceManagerLogicDirectoryRef,
  ): Promise<ResourceManagerLogicLoadResult> {
    const key = resourceLogicDirectoryKey(directory);
    const cached = this.snapshot.directories.get(key)?.data;
    if (cached !== null && cached !== undefined) return cached;
    const pending = this.directoryLoads.get(key);
    if (pending !== undefined) return pending;
    return this.runtime.loadLogic(directoryRequest(directory));
  }

  async loadPackageTree(
    resourceId: number,
    force = false,
  ): Promise<ResourceManagerLogicPackageTree> {
    const current = this.snapshot.packageTrees.get(resourceId);
    if (!force && current?.data !== null && current?.data !== undefined) {
      return current.data;
    }
    const pending = this.packageTreeLoads.get(resourceId);
    if (pending !== undefined) return pending;

    this.setPackageTree(resourceId, {
      data: current?.data ?? null,
      loading: true,
      error: null,
    });
    const operation: Promise<ResourceManagerLogicPackageTree> = this.runtime
      .loadLogicPackageTree({ resource_id: resourceId })
      .then((data) => {
        if (this.packageTreeLoads.get(resourceId) === operation) {
          this.setPackageTree(resourceId, {
            data,
            loading: false,
            error: null,
          });
        }
        return data;
      })
      .catch((error: unknown) => {
        if (this.packageTreeLoads.get(resourceId) === operation) {
          this.setPackageTree(resourceId, {
            data: current?.data ?? null,
            loading: false,
            error,
          });
        }
        throw error;
      })
      .finally(() => {
        if (this.packageTreeLoads.get(resourceId) === operation) {
          this.packageTreeLoads.delete(resourceId);
        }
      });
    this.packageTreeLoads.set(resourceId, operation);
    return operation;
  }

  invalidate(): void {
    this.directoryLoads.clear();
    this.packageTreeLoads.clear();
    this.snapshot = {
      revision: this.snapshot.revision + 1,
      invalidationEpoch: this.snapshot.invalidationEpoch + 1,
      directories: new Map(),
      packageTrees: new Map(),
    };
    this.emit();
  }

  invalidateDirectories(): void {
    this.directoryLoads.clear();
    this.snapshot = {
      ...this.snapshot,
      revision: this.snapshot.revision + 1,
      invalidationEpoch: this.snapshot.invalidationEpoch + 1,
      directories: new Map(),
    };
    this.emit();
  }

  invalidateResourceProjection(): void {
    this.invalidate();
  }

  applyExternalPackageMove(
    previousFolderId: number | null,
    nextFolderId: number | null,
  ): void {
    if (previousFolderId === nextFolderId) return;

    let changed = false;
    const directories = new Map(this.snapshot.directories);
    for (const [key, state] of directories) {
      if (state.data === null) continue;
      let directoryChanged = false;
      const folders = state.data.folders.map((folder) => {
        let delta = 0;
        if (folder.folder_id === previousFolderId) delta -= 1;
        if (folder.folder_id === nextFolderId) delta += 1;
        if (delta === 0) return folder;
        directoryChanged = true;
        return {
          ...folder,
          package_count: Math.max(0, folder.package_count + delta),
        };
      });
      if (!directoryChanged) continue;
      changed = true;
      directories.set(key, {
        ...state,
        data: { ...state.data, folders },
      });
    }
    if (!changed) return;
    this.snapshot = {
      ...this.snapshot,
      revision: this.snapshot.revision + 1,
      directories,
    };
    this.emit();
  }

  applyPackageMove(
    resourceId: number,
    previousFolderId: number | null,
    nextFolderId: number | null,
  ): void {
    if (previousFolderId === nextFolderId) return;
    let summary: ResourceManagerLogicLoadResult["packages"][number] | undefined;
    for (const state of this.snapshot.directories.values()) {
      summary = state.data?.packages.find(
        (resource) => resource.resource_id === resourceId,
      );
      if (summary !== undefined) break;
    }
    if (summary === undefined) return;

    let changed = false;
    const directories = new Map(this.snapshot.directories);
    for (const [key, state] of directories) {
      if (state.data === null) continue;
      const data = state.data;
      const folderId = data.current_folder?.folder_id ?? null;
      const isSource =
        (data.scope === "unclassified" && previousFolderId === null) ||
        (data.scope === "folder" && folderId === previousFolderId);
      const isDestination =
        (data.scope === "unclassified" && nextFolderId === null) ||
        (data.scope === "folder" && folderId === nextFolderId);
      let packages = data.packages;
      if (data.scope === "all") {
        packages = packages.map((resource) =>
          resource.resource_id === resourceId
            ? { ...resource, folder_id: nextFolderId }
            : resource,
        );
      } else if (isSource) {
        packages = packages.filter(
          (resource) => resource.resource_id !== resourceId,
        );
      } else if (
        isDestination &&
        !packages.some((resource) => resource.resource_id === resourceId)
      ) {
        packages = [...packages, { ...summary, folder_id: nextFolderId }];
      }

      let foldersChanged = false;
      const folders = data.folders.map((folder) => {
        let delta = 0;
        if (folder.folder_id === previousFolderId) delta -= 1;
        if (folder.folder_id === nextFolderId) delta += 1;
        if (delta === 0) return folder;
        foldersChanged = true;
        return {
          ...folder,
          package_count: Math.max(0, folder.package_count + delta),
        };
      });
      const unclassifiedDelta =
        previousFolderId === null ? -1 : nextFolderId === null ? 1 : 0;
      if (
        packages === data.packages &&
        !foldersChanged &&
        unclassifiedDelta === 0
      ) {
        continue;
      }
      changed = true;
      directories.set(key, {
        ...state,
        data: {
          ...data,
          folders,
          packages,
          unclassified_package_count: Math.max(
            0,
            data.unclassified_package_count + unclassifiedDelta,
          ),
        },
      });
    }
    if (!changed) return;
    this.snapshot = {
      ...this.snapshot,
      revision: this.snapshot.revision + 1,
      directories,
    };
    this.emit();
  }

  private setDirectory(
    key: string,
    state: ResourceLogicLoadState<ResourceManagerLogicLoadResult>,
  ): void {
    const directories = new Map(this.snapshot.directories);
    directories.set(key, state);
    this.snapshot = {
      ...this.snapshot,
      revision: this.snapshot.revision + 1,
      directories,
    };
    this.emit();
  }

  private setPackageTree(
    resourceId: number,
    state: ResourceLogicLoadState<ResourceManagerLogicPackageTree>,
  ): void {
    const packageTrees = new Map(this.snapshot.packageTrees);
    packageTrees.set(resourceId, state);
    this.snapshot = {
      ...this.snapshot,
      revision: this.snapshot.revision + 1,
      packageTrees,
    };
    this.emit();
  }

  private emit(): void {
    for (const listener of this.listeners) listener();
  }
}

const stores = new WeakMap<ResourceManagerRuntimePort, ResourceLogicStore>();

export function resourceLogicStoreFor(
  runtime: ResourceManagerRuntimePort,
): ResourceLogicStore {
  const existing = stores.get(runtime);
  if (existing !== undefined) return existing;
  const store = new ResourceLogicStore(runtime);
  stores.set(runtime, store);
  return store;
}

export function useResourceLogicStore(runtime: ResourceManagerRuntimePort) {
  const store = useMemo(() => resourceLogicStoreFor(runtime), [runtime]);
  const snapshot = useSyncExternalStore(
    store.subscribe,
    store.getSnapshot,
    store.getSnapshot,
  );
  return { store, snapshot };
}
