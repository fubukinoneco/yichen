import type {
  ResourceManagerCatalogLoadResult,
  ResourceManagerResourceInfo,
  ResourceManagerScanScope,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  listenResourceManagerCatalogChanged,
  type ResourceManagerRuntimePort,
} from "../../platform/resource-manager-runtime.js";
import { registerOwnedListener } from "./projection-refresh-owner.js";
import { resourceLogicStoreFor } from "./resource-logic-store.js";

export type LocalResourceCatalog = Readonly<{
  scope: ResourceManagerScanScope;
  resources: readonly ResourceManagerResourceInfo[];
  refreshedAtUnixMs: number;
  databasePublishedAtUnixMs: number | null;
  credentialReadPending: boolean;
}>;

export type LocalResourceCatalogStoreSnapshot = Readonly<{
  catalog: LocalResourceCatalog | null;
  loading: boolean;
  error: unknown | null;
}>;

function catalogFromLoadResult(
  result: ResourceManagerCatalogLoadResult,
): LocalResourceCatalog {
  return {
    scope: result.scope,
    resources: result.resources,
    refreshedAtUnixMs: result.loaded_at_unix_ms,
    databasePublishedAtUnixMs: result.database_published_at_unix_ms,
    credentialReadPending: result.credential_read_pending === true,
  };
}

function projectionVersion(catalog: LocalResourceCatalog): string {
  return `${catalog.scope.scan_scope_id}:${catalog.scope.generation}:${catalog.resources
    .map(
      (resource) =>
        `${resource.entry_id}:${resource.record_revision}:${resource.credential_revision}:${resource.item_count}`,
    )
    .join("|")}`;
}

export function settledIndexCatalogVersion(
  catalog: LocalResourceCatalog | null,
): string | null {
  if (catalog === null || catalog.credentialReadPending) return null;
  return catalog.resources.length === 0 ? "" : projectionVersion(catalog);
}

export class LocalResourceCatalogStore {
  private snapshot: LocalResourceCatalogStoreSnapshot = {
    catalog: null,
    loading: false,
    error: null,
  };
  private readonly listeners = new Set<
    (snapshot: LocalResourceCatalogStoreSnapshot) => void
  >();
  private active: Promise<LocalResourceCatalog> | null = null;
  private queued: Promise<LocalResourceCatalog> | null = null;
  private stopListening: (() => void) | null = null;

  constructor(private readonly runtime: ResourceManagerRuntimePort) {}

  getSnapshot(): LocalResourceCatalogStoreSnapshot {
    return this.snapshot;
  }

  attach(
    listener: (snapshot: LocalResourceCatalogStoreSnapshot) => void,
  ): Readonly<{ dispose: () => void }> {
    this.listeners.add(listener);
    listener(this.snapshot);
    if (this.stopListening === null) {
      const registration = listenResourceManagerCatalogChanged(() => {
        void this.refresh().catch(() => undefined);
      });
      this.stopListening = registerOwnedListener(
        () => registration,
        (cause) => this.commit({ ...this.snapshot, error: cause }),
      );
      void registration
        .then(() => (this.listeners.size === 0 ? undefined : this.refresh()))
        .catch(() => undefined);
    }
    return {
      dispose: () => {
        this.listeners.delete(listener);
        if (this.listeners.size === 0) {
          this.stopListening?.();
          this.stopListening = null;
        }
      },
    };
  }

  load(): Promise<LocalResourceCatalog> {
    const catalog = this.snapshot.catalog;
    if (catalog !== null) return Promise.resolve(catalog);
    return this.active ?? this.refresh();
  }

  refresh(): Promise<LocalResourceCatalog> {
    if (this.active !== null) {
      if (this.queued !== null) return this.queued;
      let next: Promise<LocalResourceCatalog>;
      next = this.active
        .catch(() => undefined)
        .then(() => {
          if (this.queued === next) this.queued = null;
          return this.refresh();
        });
      this.queued = next;
      return next;
    }
    this.commit({ ...this.snapshot, loading: true, error: null });
    const pending = this.runtime.load({}).then(catalogFromLoadResult);
    let tracked: Promise<LocalResourceCatalog>;
    tracked = pending
      .then((catalog) => {
        return this.publish(catalog);
      })
      .catch((cause) => {
        this.commit({ ...this.snapshot, loading: false, error: cause });
        throw cause;
      })
      .finally(() => {
        if (this.active === tracked) this.active = null;
      });
    this.active = tracked;
    return tracked;
  }

  publish(catalog: LocalResourceCatalog): LocalResourceCatalog {
    const current = this.snapshot.catalog;
    if (current === catalog) return catalog;
    if (
      current !== null &&
      current.scope.scan_scope_id === catalog.scope.scan_scope_id &&
      catalog.scope.generation < current.scope.generation
    ) {
      this.commit({ catalog: current, loading: false, error: null });
      return current;
    }
    const projectionChanged =
      current === null ||
      projectionVersion(current) !== projectionVersion(catalog);
    this.commit({ catalog, loading: false, error: null });
    if (projectionChanged) {
      resourceLogicStoreFor(this.runtime).invalidateResourceProjection();
    }
    return catalog;
  }

  private commit(snapshot: LocalResourceCatalogStoreSnapshot): void {
    this.snapshot = snapshot;
    for (const listener of this.listeners) listener(snapshot);
  }
}

const stores = new WeakMap<
  ResourceManagerRuntimePort,
  Map<string, LocalResourceCatalogStore>
>();

export function localResourceCatalogStoreFor(
  runtime: ResourceManagerRuntimePort,
  ownerId?: string | null,
  workspaceId?: string | null,
): LocalResourceCatalogStore {
  let byScope = stores.get(runtime);
  if (byScope === undefined) {
    byScope = new Map();
    stores.set(runtime, byScope);
  }
  const key = `${ownerId?.trim() || "default"}\u0000${workspaceId?.trim() || "default"}`;
  let store = byScope.get(key);
  if (store === undefined) {
    store = new LocalResourceCatalogStore(runtime);
    byScope.set(key, store);
  }
  return store;
}
