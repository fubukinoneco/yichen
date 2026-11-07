type RawLease = {
  path: string;
  unknown: boolean;
  done: Promise<void>;
  finish: () => void;
};
type Registered = Readonly<{ ready: Promise<void> }>;
const failure = (code: string) => Object.assign(new Error(`component.local_bundle.${code}`), { code: `component.local_bundle.${code}` });
function pathKey(path: string): string {
  const segments = typeof path === "string" ? path.split("/") : [];
  if (typeof path !== "string" || path.length > 1024 || segments.length > 16
    || path !== "" && segments.some(part => part.length < 1 || part.length > 128 || part === "." || part === ".."
      || part.endsWith(".") || !/^[A-Za-z0-9._-]+$/u.test(part)
      || /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/u.test(part.split(".")[0]!.toUpperCase())))
    throw failure("relative_path_invalid");
  return path.toLowerCase();
}
const overlaps = (left: string, right: string) => left === "" || right === "" || left === right
  || left.startsWith(`${right}/`) || right.startsWith(`${left}/`);

/** Admission coordination only; all actual I/O still uses its original native port. */
export function createLocalComponentNamespaceGuard() {
  const documents = new Map<string, Registered>();
  const raw = new Set<RawLease>();
  let tail: Promise<unknown> = Promise.resolve();
  const exclusive = <T>(work: () => T | Promise<T>): Promise<T> => {
    const result = tail.then(work);
    tail = result.catch(() => undefined);
    return result;
  };
  return Object.freeze({
    register: async (root: Promise<string>): Promise<void> => {
      const registration = await exclusive(async () => {
        // The original document facade supplies this root, never author JSON.
        const key = pathKey(await root);
        let registered = documents.get(key);
        if (registered === undefined) {
          const pending = [...raw].filter(lease => overlaps(lease.path, key));
          const ready = Promise.all(pending.map(lease => lease.done)).then(() => {
            if (pending.some(lease => lease.unknown)) throw failure("document_registration_raw_unconfirmed");
          });
          void ready.catch(() => undefined);
          registered = Object.freeze({ ready });
          documents.set(key, registered);
        }
        // Do not hold the admission gate while unrelated native I/O settles.
        return registered;
      });
      await registration.ready;
    },
    withRaw: async <T>(path: string, mutating: boolean, work: () => Promise<T>): Promise<T> => {
      const key = pathKey(path);
      const lease = await exclusive(() => {
        if ([...documents.keys()].some(root => overlaps(root, key))) throw failure("document_operation_required");
        let finish!: () => void;
        const done = new Promise<void>(resolve => { finish = resolve; });
        const captured: RawLease = { path: key, done, finish, unknown: false };
        raw.add(captured);
        return captured;
      });
      try { return await work(); }
      catch (error) {
        // A failed mutation is not assumed to have had no effect. Only this
        // overlapping path stays unconfirmed; fresh namespaces remain usable.
        if (mutating) lease.unknown = true;
        throw error;
      } finally {
        lease.finish();
        if (!lease.unknown) raw.delete(lease);
      }
    },
  });
}

const guards = new WeakMap<object, ReturnType<typeof createLocalComponentNamespaceGuard>>();

/** Same native person/component data domain shares one object in main. */
export function localComponentNamespaceGuard(dataOwnerScope: object) {
  let guard = guards.get(dataOwnerScope);
  if (guard === undefined) { guard = createLocalComponentNamespaceGuard(); guards.set(dataOwnerScope, guard); }
  return guard;
}
