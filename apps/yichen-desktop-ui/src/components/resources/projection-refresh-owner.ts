export type ProjectionRefreshOwner = Readonly<{
  refresh: () => Promise<void>;
  dispose: () => void;
}>;

export function registerOwnedListener(
  register: () => Promise<() => void>,
  fail: (cause: unknown) => void = () => undefined,
): () => void {
  let disposed = false;
  let unlisten: (() => void) | undefined;
  void register().then(
    (registeredUnlisten) => {
      if (disposed) registeredUnlisten();
      else unlisten = registeredUnlisten;
    },
    (cause) => {
      if (!disposed) fail(cause);
    },
  );
  return () => {
    disposed = true;
    unlisten?.();
  };
}

export function createProjectionRefreshOwner<T>({
  load,
  commit,
  fail = () => undefined,
}: Readonly<{
  load: () => Promise<T>;
  commit: (value: T) => void;
  fail?: (cause: unknown) => void;
}>): ProjectionRefreshOwner {
  let disposed = false;
  let requested = false;
  let active: Promise<void> | null = null;

  async function drain(): Promise<void> {
    try {
      while (requested && !disposed) {
        requested = false;
        try {
          const value = await load();
          if (!disposed && !requested) commit(value);
        } catch (cause) {
          if (!disposed && !requested) fail(cause);
        }
      }
    } finally {
      active = null;
    }
  }

  return {
    refresh() {
      if (disposed) return Promise.resolve();
      requested = true;
      if (active !== null) return active;
      active = Promise.resolve().then(drain);
      return active;
    },
    dispose() {
      disposed = true;
      requested = false;
    },
  };
}
