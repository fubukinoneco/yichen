import { useCallback, useLayoutEffect, useRef, useState } from "react";
import type { InspirationGeneratorProps } from "./host-ports.js";
import {
  inspirationContentFingerprint,
  sharedInspirationDraft,
  type InspirationViewState,
} from "./model.js";

function content(view: InspirationViewState): string {
  return inspirationContentFingerprint(sharedInspirationDraft(view));
}

export function useDraftPersistence(
  { host, statePort, requireProjectionCurrent }: {
    host: InspirationGeneratorProps["host"];
    statePort: InspirationGeneratorProps["statePort"];
    requireProjectionCurrent: InspirationGeneratorProps["requireProjectionCurrent"];
  },
  view: InspirationViewState,
  restored: InspirationViewState | undefined,
  restore: (view: InspirationViewState) => void,
) {
  const [writer] = useState(() => Symbol("inspiration-draft-view"));
  const revision = useRef(statePort?.getDraftRevision?.() ?? 0);
  const observed = useRef<string | null>(null);
  const pending = useRef(Promise.resolve());
  const dirty = useRef(false);
  const notice = useRef<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);

  const accept = useCallback((next: InspirationViewState, nextRevision: number) => {
    revision.current = nextRevision;
    observed.current = content(next);
    restore(next);
  }, [restore]);

  useLayoutEffect(() => {
    if (!statePort?.subscribeBusinessDraft) return;
    const unsubscribe = statePort.subscribeDraft?.((next, nextRevision) => {
      // A commit broadcast can be our own older edit, or a competing writer.
      // Neither may replace an unacknowledged edit or advance its CAS base.
      if (dirty.current || nextRevision <= revision.current) return;
      accept(next, nextRevision);
    });
    return () => {
      unsubscribe?.();
      statePort.releaseDraftWriter?.(writer);
    };
  }, [accept, statePort, writer]);

  const enqueue = useCallback((next: InspirationViewState, discard = false) => {
    const message = notice.current;
    notice.current = null;
    if (!statePort?.subscribeBusinessDraft) {
      statePort?.updateViewState(next);
      if (message) host.notify(message, "success");
      return;
    }
    setFailure(null);
    dirty.current = true;
    const write = pending.current.catch(() => undefined).then(async () => {
      if (discard) {
        if (!statePort.refreshDraft) throw new Error("inspiration.draft_refresh_unavailable");
        await statePort.refreshDraft();
      } else {
        const proof = await requireProjectionCurrent?.();
        const receipt = await statePort.updateViewState(next, revision.current, writer, proof);
        if (typeof receipt !== "number") throw new Error("inspiration.draft_unconfirmed");
        revision.current = receipt;
      }
      if (pending.current !== write) return;
      dirty.current = false;
      const current = statePort.getDraftRevision?.() ?? revision.current;
      if (discard || current > revision.current) accept(statePort.getViewState(), current);
      else if (message) {
        try { host.notify(message, "success"); } catch { /* The draft is already committed. */ }
      }
    });
    pending.current = write;
    statePort.trackDraftWrite?.(writer, write);
    void write.catch(() => {
      if (pending.current !== write) return;
      setFailure(discard ? "重新读取失败，本地修改仍保留。" : "草稿尚未保存，可能已在其他窗口更改。本地修改仍保留。");
    });
  }, [accept, host, requireProjectionCurrent, statePort, writer]);

  useLayoutEffect(() => {
    const fingerprint = content(view);
    const previous = observed.current ?? (restored && content(restored));
    observed.current = fingerprint;
    if (statePort?.subscribeBusinessDraft && previous === fingerprint) return;
    enqueue(view);
  }, [enqueue, restored, statePort, view]);

  return {
    pending,
    failure,
    notifyOnCommit(message: string) { notice.current = message; },
    retry() { enqueue(view); },
    discard() { enqueue(view, true); },
  };
}
