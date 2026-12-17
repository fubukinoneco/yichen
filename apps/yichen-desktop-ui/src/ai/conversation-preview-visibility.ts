import { type RefObject, useLayoutEffect, useRef, useState } from "react";

type Visibility = Readonly<{ shown: boolean; intersecting: boolean }>;
type Slot = { intersecting: boolean; sync: () => void };
const hidden: Visibility = { shown: false, intersecting: false };
const watchers = new WeakMap<Document, {
  slots: Map<Element, Slot>;
  observer: IntersectionObserver | null;
  sync: () => void;
}>();

export function conversationPreviewAnchorShown(node: HTMLElement | null): boolean {
  return node !== null && node.isConnected && node.ownerDocument.visibilityState !== "hidden" &&
    node.closest("[hidden], [inert], [aria-hidden='true']") === null && node.getClientRects().length > 0 &&
    (node.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) ?? true);
}

function watch(node: HTMLElement, update: (value: Visibility) => void) {
  const doc = node.ownerDocument;
  let watcher = watchers.get(doc);
  if (watcher === undefined) {
    const slots = new Map<Element, Slot>();
    const Observer = doc.defaultView?.IntersectionObserver;
    const observer = typeof Observer !== "function" ? null : new Observer((entries) => {
      if (doc.visibilityState === "hidden") return;
      for (const entry of entries) {
        const slot = slots.get(entry.target);
        if (slot === undefined) continue;
        slot.intersecting = entry.isIntersecting && entry.intersectionRatio > 0;
        slot.sync();
      }
    }, { threshold: [0, 0.001] });
    const sync = () => {
      const active = doc.visibilityState !== "hidden";
      if (!active) observer?.takeRecords();
      slots.forEach((slot, element) => {
        // Reopening the window must obtain a fresh intersection after layout.
        slot.intersecting = false;
        if (active) observer?.observe(element);
        else observer?.unobserve(element);
        slot.sync();
      });
    };
    doc.addEventListener("visibilitychange", sync);
    watcher = { slots, observer, sync };
    watchers.set(doc, watcher);
  }
  const { slots, observer, sync } = watcher;
  const slot: Slot = {
    intersecting: false,
    sync: () => update({ shown: conversationPreviewAnchorShown(node), intersecting: slot.intersecting }),
  };
  slots.set(node, slot);
  if (doc.visibilityState !== "hidden") observer?.observe(node);
  slot.sync();
  return () => {
    slots.delete(node);
    observer?.unobserve(node);
    if (slots.size !== 0) return;
    observer?.disconnect();
    doc.removeEventListener("visibilitychange", sync);
    watchers.delete(doc);
  };
}

export function useConversationPreviewVisibility<T extends HTMLElement>(anchor: RefObject<T | null>, enabled: boolean) {
  const live = useRef(hidden);
  const [visibility, setVisibility] = useState(hidden);
  useLayoutEffect(() => {
    const node = anchor.current;
    live.current = hidden;
    setVisibility(hidden);
    if (!enabled || node === null) return;
    const stop = watch(node, (next) => {
      if (next.shown === live.current.shown && next.intersecting === live.current.intersecting) return;
      live.current = next;
      setVisibility(next);
    });
    return () => { live.current = hidden; stop(); };
  }, [anchor, enabled]);
  return { visibility, live };
}

const IMAGE_PREVIEW_CONCURRENCY = 2;
const queued = new Set<() => Promise<void>>();
let opening = 0;

function startQueuedImagePreviews() {
  while (opening < IMAGE_PREVIEW_CONCURRENCY) {
    const read = queued.values().next().value;
    if (read === undefined) return;
    queued.delete(read);
    opening += 1;
    const done = () => { opening -= 1; startQueuedImagePreviews(); };
    void Promise.resolve().then(read).then(done, done);
  }
}

// Native opens already in progress cannot be withdrawn; queued opens can.
export function queueConversationImagePreview(read: () => Promise<void>): () => void {
  queued.add(read);
  startQueuedImagePreviews();
  return () => { queued.delete(read); };
}
