export interface SceneAssetLease {
  src: string;
  width: number;
  height: number;
  release(): void;
}

export interface SceneAssetPort {
  scope: string;
  open(ref: string, signal: AbortSignal): Promise<SceneAssetLease>;
}

export interface SceneAssetBitmap {
  src: string;
  width: number;
  height: number;
  fallback: boolean;
}

const MAX_VIEW_ASSETS = 512;
let nextRuntimeId = 0;

/** One renderer view owns its leases; an asset ID is never a cross-workspace cache key. */
export class SceneAssetRuntime {
  readonly scope: string;
  readonly cacheId = ++nextRuntimeId;
  readonly #port: SceneAssetPort;
  #controller = new AbortController();
  #assets = new Map<string, Promise<SceneAssetLease>>();
  #leases = new Set<SceneAssetLease>();
  #sprites = new Map<string, Promise<SceneAssetBitmap>>();
  #disposed = false;

  constructor(port: SceneAssetPort) {
    this.#port = port;
    this.scope = port.scope;
  }

  get signal(): AbortSignal {
    return this.#controller.signal;
  }
  get disposed(): boolean {
    return this.#disposed;
  }

  activate(): void {
    if (!this.#disposed) return;
    this.#disposed = false;
    this.#controller = new AbortController();
  }

  open(ref: string): Promise<SceneAssetLease> {
    if (this.#disposed)
      return Promise.reject(new Error("pixel_room.scene_closed"));
    const cached = this.#assets.get(ref);
    if (cached) return cached;
    if (this.#assets.size >= MAX_VIEW_ASSETS)
      return Promise.reject(new Error("pixel_room.scene_asset_budget"));
    const signal = this.signal;
    const pending = Promise.resolve()
      .then(() => this.#port.open(ref, signal))
      .then((lease) => {
        if (signal.aborted) {
          lease.release();
          signal.throwIfAborted();
        }
        if (
          !lease.src ||
          !Number.isInteger(lease.width) ||
          !Number.isInteger(lease.height) ||
          lease.width < 1 ||
          lease.height < 1 ||
          lease.width * lease.height > 16_777_216
        ) {
          lease.release();
          throw new Error("pixel_room.scene_invalid_image");
        }
        this.#leases.add(lease);
        return lease;
      });
    this.#assets.set(ref, pending);
    return pending;
  }

  cached(
    key: string,
    create: () => Promise<SceneAssetBitmap>,
  ): Promise<SceneAssetBitmap> {
    const current = this.#sprites.get(key);
    if (current) return current;
    if (this.#disposed)
      return Promise.reject(new Error("pixel_room.scene_closed"));
    const pending = Promise.resolve().then(create);
    this.#sprites.set(key, pending);
    if (this.#sprites.size > MAX_VIEW_ASSETS)
      this.#sprites.delete(this.#sprites.keys().next().value!);
    return pending;
  }

  snapshot() {
    return {
      disposed: this.#disposed,
      assetRequests: this.#assets.size,
      assetLeases: this.#leases.size,
      cachedSprites: this.#sprites.size,
    };
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#controller.abort();
    for (const lease of this.#leases) {
      try {
        lease.release();
      } catch {
        // A failed host release must not retain other leases or skip cache cleanup.
      }
    }
    this.#leases.clear();
    this.#assets.clear();
    this.#sprites.clear();
  }
}
