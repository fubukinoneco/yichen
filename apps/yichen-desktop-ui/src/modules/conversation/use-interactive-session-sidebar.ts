import { useEffect, useMemo, useRef, useState } from "react";
import { interactiveSidebarTarget, type InteractiveConversationRuntime, type InteractiveProject, type InteractiveSession, type InteractiveSidebarStatus } from "../../platform/interactive-conversation-runtime.js";
import { WORKBENCH_SESSION_PIN_LIMIT, workbenchPresentationStorage, workbenchSessionPinKey, type WorkbenchSessionPin } from "../../platform/workbench-presentation-storage.js";
import { interactiveReadRevoked } from "./interactive-event-reader.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

const initialPins: readonly WorkbenchSessionPin[] = [];
const noSessions: readonly InteractiveSession[] = [];
const noProjects: readonly InteractiveProject[] = [];
const noActivity: ReadonlyMap<string, InteractiveSidebarStatus> = new Map();
const refreshMs = 1_500;

function sameActivity(before: ReadonlyMap<string, InteractiveSidebarStatus>, after: ReadonlyMap<string, InteractiveSidebarStatus>) {
  return before.size === after.size && [...before].every(([key, value]) => after.get(key) === value);
}

export function useInteractiveSessionSidebar(read: InteractiveConversationRuntime["readSessionSidebar"], active: boolean,
  ownerId: string | null, workspaceId: string | null, directory: readonly InteractiveSession[],
  directoryRecovery?: Readonly<{ current: (() => void) | null }>) {
  const owner = useMemo(() => ownerId === null || workspaceId === null ? null : { ownerId, workspaceId }, [ownerId, workspaceId]);
  const saved = useMemo(() => owner === null ? initialPins : workbenchPresentationStorage.loadSessionPins(owner.ownerId, owner.workspaceId), [owner]);
  const [changed, setChanged] = useState<Readonly<{ owner: typeof owner; pins: readonly WorkbenchSessionPin[]; error: boolean }> | null>(null);
  const pins = changed?.owner === owner ? changed.pins : saved;
  const scope = useMemo(() => active && read !== undefined && owner !== null ? { read, owner } : null, [active, read, owner]);
  const currentScope = useRef(scope);
  currentScope.current = scope;
  const [snapshot, setSnapshot] = useState<Readonly<{ scope: typeof scope; pins: typeof pins; pinned: readonly InteractiveSession[];
    generation: number; sessions: readonly InteractiveSession[]; projects: readonly InteractiveProject[];
    activity: ReadonlyMap<string, InteractiveSidebarStatus> }> | null>(null);

  useEffect(() => {
    if (scope === null) return;
    let stopped = false;
    let inFlight = false;
    let timer: number | undefined;
    let generation: number | undefined;
    let pinned = noSessions;
    const current = () => !stopped && currentScope.current === scope;
    const visible = () => current() && document.visibilityState !== "hidden";
    const unconfirmActivity = () => setSnapshot((before) => {
      if (before?.scope !== scope || before.activity.size === 0) return before;
      const activity = new Map([...before.activity.keys()].map((key) => [key, "unconfirmed"] as const));
      return sameActivity(before.activity, activity) ? before : { ...before, activity };
    });
    async function poll() {
      if (!visible() || inFlight || scope === null) return;
      inFlight = true;
      const recovery = directoryRecovery?.current;
      let wait = refreshMs;
      try {
        const result = await scope.read(scope.owner.workspaceId, pins, generation);
        if (!visible()) return;
        generation = result.catalogGeneration;
        if (result.pinned !== null) pinned = result.pinned;
        const resolved = pinned;
        const activity = new Map(result.activity.map((row) => [workbenchSessionPinKey(row), row.status]));
        setSnapshot((before) => before?.scope === scope && before.pins === pins && before.pinned === resolved &&
          before.generation === result.catalogGeneration && sameActivity(before.activity, activity)
          ? before : { scope, pins, pinned: resolved, activity, generation: result.catalogGeneration,
            sessions: result.activity.map((row) => row.session), projects: result.projects });
        // Only a successful read started after the directory failure can wake its retry.
        if (recovery && directoryRecovery?.current === recovery) recovery();
      } catch (cause) {
        generation = undefined;
        wait = 2 * refreshMs;
        if (current() && interactiveReadRevoked(interactiveErrorCode(cause))) {
          pinned = noSessions;
          setSnapshot(null);
        } else if (visible()) unconfirmActivity();
      } finally {
        inFlight = false;
        if (visible()) timer = window.setTimeout(() => void poll(), wait);
      }
    }
    function updateVisibility() {
      window.clearTimeout(timer);
      if (visible()) void poll();
      else if (current()) unconfirmActivity();
    }
    document.addEventListener("visibilitychange", updateVisibility);
    updateVisibility();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", updateVisibility);
    };
  }, [scope, pins, directoryRecovery]);

  const currentSnapshot = snapshot?.scope === scope ? snapshot : null;
  const keys = useMemo(() => new Set(pins.map(workbenchSessionPinKey)), [pins]);
  const pinnedSessions = useMemo(() => {
    if (scope === null || pins.length === 0) return noSessions;
    const listed = new Map(directory.filter((row) => row.session.source_workspace_id === scope.owner.workspaceId)
      .map((row) => [workbenchSessionPinKey(interactiveSidebarTarget(row)), row]));
    const resolved = new Map(currentSnapshot?.pinned.map((row) => [workbenchSessionPinKey(interactiveSidebarTarget(row)), row]));
    return pins.flatMap((pin) => {
      const key = workbenchSessionPinKey(pin);
      const row = resolved.get(key);
      if (currentSnapshot?.pins === pins && row === undefined) return [];
      const shown = listed.get(key);
      if (shown !== undefined && (row === undefined || shown.revision >= row.revision)) return [shown];
      return row === undefined ? [] : [row];
    });
  }, [scope, currentSnapshot?.pinned, currentSnapshot?.pins, directory, pins]);

  return { pinnedSessions, keys, activity: currentSnapshot?.activity ?? noActivity, catalogGeneration: currentSnapshot?.generation ?? null,
    activeSessions: currentSnapshot?.sessions ?? noSessions, activeProjects: currentSnapshot?.projects ?? noProjects,
    available: scope !== null, full: pins.length >= WORKBENCH_SESSION_PIN_LIMIT, saveError: changed?.owner === owner && changed.error,
    setPinned(session: InteractiveSession, pinned: boolean) {
      if (scope === null || currentScope.current !== scope || owner === null || session.state !== "open" ||
        session.session.source_workspace_id !== owner.workspaceId) return;
      const next = workbenchPresentationStorage.setSessionPinned(owner.ownerId, owner.workspaceId, interactiveSidebarTarget(session), pinned);
      setChanged({ owner, pins: next ?? pins, error: next === null });
    },
  };
}
