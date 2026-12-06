type Pending = {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout> | undefined;
};

export type ComponentAuthorRpcOptions = Readonly<{
  maximumBytes: number;
  maximumPending: number;
  timeout: (method: string) => number | undefined;
  timeoutCode: (method: string) => string;
  busyCode: string;
  retiredCode: string;
  unavailableCode: string;
  oversizedCode: string;
}>;

const failure = (code: string) => Object.assign(new Error(code), { code });

/** Shared raw-realm correlation only. Native still admits a closed method set. */
export function createComponentAuthorRpc(
  postMessage: (message: string) => void,
  options: ComponentAuthorRpcOptions,
) {
  const pending = new Map<string, Pending>();
  const eventListeners = new Set<(value: unknown) => void>();
  let sequence = 0;
  let disposed = false;

  const call = <T>(method: string, args: Record<string, unknown>): Promise<T> => {
    if (disposed) return Promise.reject(failure(options.retiredCode));
    if (pending.size >= options.maximumPending)
      return Promise.reject(failure(options.busyCode));
    const requestId = `r${++sequence}`;
    const body = JSON.stringify({ request_id: requestId, method, args });
    if (new TextEncoder().encode(body).byteLength > options.maximumBytes)
      return Promise.reject(failure(options.oversizedCode));
    return new Promise<T>((resolve, reject) => {
      const wait = options.timeout(method);
      // A presentation timeout is not proof that the native operation ended.
      const timer = wait === undefined ? undefined : setTimeout(() => {
        pending.get(requestId)?.reject(failure(options.timeoutCode(method)));
      }, wait);
      pending.set(requestId, { resolve: value => resolve(value as T), reject, timer });
      try { postMessage(body); }
      catch {
        if (timer !== undefined) clearTimeout(timer);
        pending.delete(requestId);
        reject(failure(options.unavailableCode));
      }
    });
  };

  const receive = (reply: unknown) => {
    if (disposed || reply === null || typeof reply !== "object") return;
    const envelope = reply as Record<string, unknown>;
    if (typeof envelope.request_id !== "string" || typeof envelope.ok !== "boolean") {
      for (const listener of eventListeners) listener(reply);
      return;
    }
    const request = pending.get(envelope.request_id);
    if (!request) return;
    if (!envelope.ok && (typeof envelope.error !== "string" || !/^[a-z0-9_.]{1,128}$/u.test(envelope.error))) return;
    pending.delete(envelope.request_id);
    if (request.timer !== undefined) clearTimeout(request.timer);
    if (envelope.ok) request.resolve(envelope.value);
    else request.reject(failure(envelope.error as string));
  };

  return Object.freeze({
    call,
    receive,
    isCurrent: () => !disposed,
    subscribeEvents: (listener: (value: unknown) => void) => {
      if (disposed) throw failure(options.retiredCode);
      eventListeners.add(listener);
      return () => { eventListeners.delete(listener); };
    },
    dispose: () => {
      disposed = true;
      for (const request of pending.values()) {
        if (request.timer !== undefined) clearTimeout(request.timer);
        request.reject(failure(options.retiredCode));
      }
      pending.clear();
      eventListeners.clear();
    },
  });
}
