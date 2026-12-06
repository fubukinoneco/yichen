export interface PictureInPictureSnapshot {
  supported: boolean;
  eligible: boolean;
  active: boolean;
  error: string | null;
}

export interface PictureInPicturePort {
  snapshot(): Readonly<PictureInPictureSnapshot>;
  request(): Promise<void>;
  exit(): Promise<void>;
  subscribe(listener: (snapshot: Readonly<PictureInPictureSnapshot>) => void): () => void;
}

/** A presentation of the original video only, never a copied stream or decoder. */
export function createPictureInPicturePort(element: HTMLMediaElement, changed: () => void = () => undefined) {
  const video = element as HTMLVideoElement;
  const doc = element.ownerDocument;
  let disposed = false, error: string | null = null;
  let generation = 0, pending = false;
  const listeners = new Set<(snapshot: Readonly<PictureInPictureSnapshot>) => void>();
  const snapshot = (): Readonly<PictureInPictureSnapshot> => {
    const supported = !disposed && doc?.pictureInPictureEnabled === true && typeof video.requestPictureInPicture === "function";
    return Object.freeze({ supported, eligible: supported && video.videoWidth > 0 && video.videoHeight > 0 && video.readyState >= 2,
      active: !disposed && doc?.pictureInPictureElement === video, error });
  };
  const emit = () => {
    const state = snapshot();
    for (const listener of listeners) { try { listener(state); } catch { /* Isolate presentation observers. */ } }
    changed();
  };
  const failure = (cause: unknown): never => {
    error = cause instanceof Error && cause.name === "NotAllowedError" ? "请通过点击操作开启画中画" : "当前宿主无法开启画中画";
    emit(); throw new Error(error);
  };
  const exit = async () => {
    if (doc?.pictureInPictureElement !== video) return;
    if (typeof doc.exitPictureInPicture !== "function") throw new Error("当前宿主无法退出画中画");
    await doc.exitPictureInPicture();
  };
  const events = typeof video.requestPictureInPicture === "function" && typeof element.addEventListener === "function"
    ? ["enterpictureinpicture", "leavepictureinpicture", "loadeddata", "emptied", "resize"] : [];
  const event = () => { if (!disposed) { error = null; emit(); } };
  for (const name of events) element.addEventListener(name, event);
  const port: PictureInPicturePort = Object.freeze({
    snapshot,
    request: () => {
      if (pending) return Promise.reject(new Error("画中画请求仍在处理中"));
      if (!snapshot().eligible) return Promise.reject(new Error("当前媒体或宿主不支持画中画"));
      error = null;
      const version = generation;
      pending = true;
      // Do not await host work before this call: preserve the user's activation.
      try {
        return video.requestPictureInPicture().then(async () => {
          if (disposed || version !== generation) { await exit(); return; }
          emit();
        }, failure).finally(() => { pending = false; });
      } catch (cause) { pending = false; try { failure(cause); } catch (reason) { return Promise.reject(reason); } }
      return Promise.resolve();
    },
    exit,
    subscribe: (listener: (state: Readonly<PictureInPictureSnapshot>) => void) => {
      if (disposed) return () => undefined;
      listeners.add(listener); listener(snapshot()); return () => { listeners.delete(listener); };
    },
  });
  return { port, sourceChanged() { generation += 1; error = null; }, dispose() {
    if (disposed) return;
    disposed = true;
    generation += 1;
    for (const name of events) element.removeEventListener(name, event);
    void exit().catch(() => undefined);
    listeners.clear();
  } };
}
