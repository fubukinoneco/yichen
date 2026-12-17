import { Channel, invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";

export type NativeVisibleText = Readonly<{
  request_id: string;
  run_id: string;
  attempt_id: string;
  sequence: number;
  prior_text_utf16: number;
  text: string;
}>;

const maxVisibleBytes = 64 * 1024;
const unsigned32 = (value: unknown): value is number =>
  typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 0xffff_ffff;

export function decodeNativeVisibleText(value: unknown): NativeVisibleText | null {
  if (value === null || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== 6) return null;
  const { request_id, run_id, attempt_id, sequence, prior_text_utf16, text } = value as Record<string, unknown>;
  if (typeof request_id !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/u.test(request_id) ||
      typeof run_id !== "string" || !/^run_[0-9a-f]{32}$/u.test(run_id) ||
      typeof attempt_id !== "string" || !/^[A-Za-z0-9._:-]{1,96}$/u.test(attempt_id) ||
      !unsigned32(sequence) || sequence === 0 || !unsigned32(prior_text_utf16) ||
      typeof text !== "string" || text.length > maxVisibleBytes || new TextEncoder().encode(text).length > maxVisibleBytes) return null;
  return { request_id, run_id, attempt_id, sequence, prior_text_utf16, text };
}

export function advanceNativeVisibleText(current: NativeVisibleText | null, next: NativeVisibleText): NativeVisibleText {
  if (current?.request_id === next.request_id && (current.run_id !== next.run_id || current.sequence >= next.sequence)) return current;
  return next;
}

type TrackedRequests = Readonly<{
  activeRequestId: string | null;
  pendingRequestIds: readonly string[];
}>;

export function acceptsNativeVisibleText(state: TrackedRequests, requestId: string): boolean {
  return state.pendingRequestIds.includes(requestId) &&
    (state.activeRequestId === null || state.activeRequestId === requestId);
}

function watchNativeVisibleText(
  workspaceId: string,
  sessionId: string,
  accept: (value: NativeVisibleText | null) => void,
): () => void {
  const viewId = globalThis.crypto.randomUUID().replaceAll("-", "");
  let attached = true;
  let reading = false;
  let wakePending = false;
  const read = async () => {
    if (reading) return;
    reading = true;
    try {
      while (attached && wakePending) {
        wakePending = false;
        const reply = decodeNativeVisibleText(await invoke("beichen_visible_text_read", { viewId }));
        if (attached && reply !== null) accept(reply);
      }
    } catch {
      if (attached) accept(null);
    } finally {
      reading = false;
    }
  };
  const channel = new Channel<null>(() => {
    if (attached) {
      wakePending = true;
      void read();
    }
  });
  const registered = invoke("beichen_visible_text_subscribe", { viewId, workspaceId, sessionId, channel }).catch(() => {
    if (attached) accept(null);
  });
  return () => {
    attached = false;
    channel.onmessage = () => {};
    // A close that races registration still releases this exact view only.
    void registered.then(() => invoke("beichen_visible_text_unsubscribe", { viewId })).catch(() => undefined);
  };
}

export function useNativeVisibleText(scope: Readonly<{
  ownerId: string;
  workspaceId: string;
  sessionId: string;
}> | null, tracking: TrackedRequests) {
  const ownerId = scope?.ownerId;
  const workspaceId = scope?.workspaceId;
  const sessionId = scope?.sessionId;
  const scopeKey = scope === null ? null : JSON.stringify([ownerId, workspaceId, sessionId]);
  const tracked = useRef(tracking);
  tracked.current = tracking;
  const ignored = useRef<string | null>(null);
  const [value, setValue] = useState<Readonly<{ scopeKey: string; snapshot: NativeVisibleText }> | null>(null);
  useEffect(() => {
    setValue(null);
    if (scopeKey === null || workspaceId === undefined || sessionId === undefined || !("__TAURI_INTERNALS__" in window)) return;
    let stop: (() => void) | undefined;
    const syncVisibility = () => {
      stop?.();
      stop = undefined;
      if (document.visibilityState === "hidden") {
        setValue(null);
        return;
      }
      stop = watchNativeVisibleText(workspaceId, sessionId, (snapshot) => {
        if (snapshot === null) {
          setValue(null);
          return;
        }
        if (ignored.current === snapshot.request_id || !acceptsNativeVisibleText(tracked.current, snapshot.request_id)) return;
        setValue((previous) => {
          const old = previous?.scopeKey === scopeKey ? previous.snapshot : null;
          const next = advanceNativeVisibleText(old, snapshot);
          return next === old ? previous : { scopeKey, snapshot: next };
        });
      });
    };
    syncVisibility();
    document.addEventListener("visibilitychange", syncVisibility);
    return () => {
      document.removeEventListener("visibilitychange", syncVisibility);
      stop?.();
    };
  }, [scopeKey, workspaceId, sessionId]);

  return {
    snapshot: value?.scopeKey === scopeKey ? value.snapshot : null,
    ignore(requestId: string) {
      ignored.current = requestId;
      setValue((old) => old?.snapshot.request_id === requestId ? null : old);
    },
  };
}
