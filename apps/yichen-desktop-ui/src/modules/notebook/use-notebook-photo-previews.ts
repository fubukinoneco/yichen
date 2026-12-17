import { useCallback, useEffect, useRef, useState } from "react";

const CONCURRENT_READS = 2;
const MIN_VISIBLE_FRACTION = .15;
const RECENT_PHOTOS = 8;
const RECENT_PHOTO_BYTES = 64 * 1024 * 1024;

type ReadPhoto = (index: number) => Promise<Blob>;
type Slot = HTMLSpanElement;
type Preview = { url: string; bytes: number };

function observeOriginalPhotos(
  slots: Map<Slot, number>,
  readPhoto: ReadPhoto,
  publish: (urls: ReadonlyMap<number, string>) => void,
) {
  const visible = new Map<number, Slot>();
  const reading = new Set<number>();
  const unavailable = new Set<number>();
  const ready = new Map<number, Preview>();
  let readyBytes = 0;
  let closed = false;
  let paused = true;

  const update = () => publish(new Map([...ready].map(([index, photo]) => [index, photo.url])));
  const discard = (index: number) => {
    const photo = ready.get(index);
    if (!photo) return false;
    URL.revokeObjectURL(photo.url);
    ready.delete(index);
    readyBytes -= photo.bytes;
    return true;
  };

  function trim() {
    let changed = false;
    for (const index of ready.keys()) {
      if (ready.size <= RECENT_PHOTOS && readyBytes <= RECENT_PHOTO_BYTES) break;
      if (!visible.has(index)) changed = discard(index) || changed;
    }
    return changed;
  }

  function pump() {
    if (closed || paused) return;
    for (const [index, slot] of visible) {
      if (reading.size >= CONCURRENT_READS) break;
      if (reading.has(index) || unavailable.has(index) || ready.has(index)) continue;
      reading.add(index);
      void readPhoto(index).then((original) => {
        if (closed || slots.get(slot) !== index) return;
        ready.set(index, { url: URL.createObjectURL(original), bytes: original.size });
        readyBytes += original.size;
        trim();
        update();
      }).catch(() => {
        if (!closed && slots.get(slot) === index) unavailable.add(index);
      }).finally(() => {
        reading.delete(index);
        pump();
      });
    }
  }

  // The viewport observer also accounts for clipping by the list and the modal's scroll area.
  const observer = new IntersectionObserver((entries) => {
    if (closed) return;
    for (const entry of entries) {
      const slot = entry.target as Slot;
      const index = slots.get(slot);
      if (index === undefined) continue;
      if (entry.intersectionRatio >= MIN_VISIBLE_FRACTION) {
        visible.set(index, slot);
        const photo = ready.get(index);
        if (photo) {
          ready.delete(index);
          ready.set(index, photo);
        }
      } else visible.delete(index);
    }
    if (trim()) update();
    pump();
  }, { threshold: MIN_VISIBLE_FRACTION });

  return {
    observe: (slot: Slot) => observer.observe(slot),
    remove: (slot: Slot, index: number) => {
      observer.unobserve(slot);
      visible.delete(index);
      unavailable.delete(index);
      if (discard(index)) update();
    },
    fail: (index: number, url: string) => {
      if (ready.get(index)?.url !== url) return;
      unavailable.add(index);
      if (discard(index)) update();
    },
    pause: (next: boolean) => { paused = next; pump(); },
    close: () => {
      closed = true;
      observer.disconnect();
      for (const index of ready.keys()) discard(index);
    },
  };
}

export function useNotebookPhotoPreviews(readPhoto: ReadPhoto | undefined, paused: boolean) {
  const slots = useRef(new Map<Slot, number>());
  const current = useRef<ReturnType<typeof observeOriginalPhotos> | null>(null);
  const [urls, setUrls] = useState<ReadonlyMap<number, string>>(() => new Map());

  useEffect(() => {
    if (!readPhoto || typeof IntersectionObserver === "undefined") return;
    const observer = observeOriginalPhotos(slots.current, readPhoto, setUrls);
    current.current = observer;
    for (const slot of slots.current.keys()) observer.observe(slot);
    return () => { current.current = null; observer.close(); };
  }, [readPhoto]);

  useEffect(() => { current.current?.pause(paused); }, [paused, readPhoto]);

  const watch = useCallback((slot: Slot, index: number) => {
    slots.current.set(slot, index);
    current.current?.observe(slot);
    return () => {
      slots.current.delete(slot);
      current.current?.remove(slot, index);
    };
  }, []);
  const fail = (index: number, url: string) => current.current?.fail(index, url);
  return { urls, watch, fail };
}
