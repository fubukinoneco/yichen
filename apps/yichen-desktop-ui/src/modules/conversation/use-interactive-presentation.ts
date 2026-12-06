import { useLayoutEffect, useRef } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { InteractivePresentationRuntime, SidebarDisposition, SidebarIntent, SidebarTarget } from "../../platform/interactive-presentation-runtime.js";

const refreshMs = 1_500;
const displayBudgetMs = 7_000;
type Apply = (intent: SidebarIntent, isCurrent: () => boolean) => Promise<SidebarDisposition | null>;

function observe(runtime: InteractivePresentationRuntime, target: SidebarTarget, apply: Apply) {
  const projection = { ...target, projection_id: conversationSessionMutationId() };
  let live = true;
  let timer: number | undefined;
  let readFlight: Promise<SidebarIntent | null> | null = null;
  let generation = 0;
  let owned = false;
  const visible = () => live && document.visibilityState !== "hidden";

  async function poll() {
    if (!visible()) return;
    try {
      const until = performance.now() + displayBudgetMs;
      readFlight = runtime.read(projection);
      const intent = await readFlight;
      if (intent === null) return;
      owned = true;
      const version = ++generation;
      const current = () => visible() && version === generation && performance.now() < until;
      if (current()) void (async () => {
        try {
          const state = await apply(intent, current);
          if (state !== null && current()) await runtime.ack(projection, intent.intent_id, state);
        } catch { /* An unconfirmed display acknowledgement is not retried. */ }
      })();
    } catch { /* The owner keeps the terminal truth on transport failure. */ }
    finally {
      readFlight = null;
      if (visible()) timer = window.setTimeout(() => void poll(), refreshMs);
    }
  }

  void poll();
  return () => {
    live = false;
    window.clearTimeout(timer);
    const close = () => owned ? runtime.close(projection).catch(() => undefined) : undefined;
    if (readFlight === null) void close();
    else void readFlight.then(close, close);
  };
}

export function useInteractivePresentation(runtime: InteractivePresentationRuntime | undefined, target: SidebarTarget | null,
  enabled: boolean, apply: Apply) {
  const latest = useRef(apply);
  useLayoutEffect(() => { latest.current = apply; }, [apply]);
  useLayoutEffect(() => {
    if (!enabled || runtime === undefined || target === null) return;
    let stop: (() => void) | undefined;
    const update = () => {
      if (document.visibilityState === "hidden") { stop?.(); stop = undefined; }
      else stop ??= observe(runtime, target, (intent, current) => latest.current(intent, current));
    };
    document.addEventListener("visibilitychange", update);
    update();
    return () => { stop?.(); document.removeEventListener("visibilitychange", update); };
  }, [enabled, runtime, target]);
}
