import { isTauri } from "@tauri-apps/api/core";
import { emitTo, listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { DesktopPetActionCue } from "../modules/ai-avatar/desktop-pet-pack.js";
import {
  type DesktopPetSurfaceAction,
  type DesktopPetSurfaceState,
  normalizeDesktopPetSurfaceAction,
  normalizeDesktopPetSurfaceState,
} from "../modules/ai-avatar/desktop-pet-surface-contract.js";

export const DESKTOP_PET_SURFACE_STATE_EVENT =
  "yichen://desktop-pet-surface-state";
export const DESKTOP_PET_SURFACE_ACTION_EVENT =
  "yichen://desktop-pet-surface-action";

const BROWSER_SURFACE_STATE_EVENT = "yichen:desktop-pet-surface-state";
const BROWSER_SURFACE_ACTION_EVENT = "yichen:desktop-pet-surface-action";
const MODEL_WINDOW_LABEL = "live2d";
let browserActionSequence = 0;
let publisherSurfaceIdentity: Readonly<{
  sessionOwner: string;
  generation: number;
}> | null = null;

function rememberPublishedSurfaceState(state: DesktopPetSurfaceState): void {
  if (!state.active) {
    if (
      publisherSurfaceIdentity?.sessionOwner === state.sessionOwner &&
      state.generation >= publisherSurfaceIdentity.generation
    ) {
      publisherSurfaceIdentity = null;
      browserActionSequence = 0;
    }
    return;
  }
  if (
    publisherSurfaceIdentity?.sessionOwner !== state.sessionOwner ||
    publisherSurfaceIdentity.generation !== state.generation
  ) {
    publisherSurfaceIdentity = {
      sessionOwner: state.sessionOwner,
      generation: state.generation,
    };
    browserActionSequence = 0;
  }
}

export async function publishDesktopPetSurfaceState(
  state: DesktopPetSurfaceState,
): Promise<void> {
  if (normalizeDesktopPetSurfaceState(state) === null) {
    throw new Error("desktop_pet.surface_state_invalid");
  }
  if (!isTauri()) {
    window.dispatchEvent(
      new CustomEvent<DesktopPetSurfaceState>(BROWSER_SURFACE_STATE_EVENT, {
        detail: state,
      }),
    );
    rememberPublishedSurfaceState(state);
    return;
  }
  await emitTo(MODEL_WINDOW_LABEL, DESKTOP_PET_SURFACE_STATE_EVENT, state);
  rememberPublishedSurfaceState(state);
}

export async function listenDesktopPetSurfaceState(
  handler: (state: DesktopPetSurfaceState) => void,
): Promise<UnlistenFn> {
  const receive = (value: unknown) => {
    const state = normalizeDesktopPetSurfaceState(value);
    if (state !== null) handler(state);
  };
  if (!isTauri()) {
    const listener = (event: Event) =>
      receive((event as CustomEvent<unknown>).detail);
    window.addEventListener(BROWSER_SURFACE_STATE_EVENT, listener);
    return () =>
      window.removeEventListener(BROWSER_SURFACE_STATE_EVENT, listener);
  }
  return listen<unknown>(DESKTOP_PET_SURFACE_STATE_EVENT, (event) =>
    receive(event.payload),
  );
}

export async function publishDesktopPetSurfaceAction(
  cue: DesktopPetActionCue,
  sequence?: number,
): Promise<void> {
  const identity = publisherSurfaceIdentity;
  if (identity === null) {
    throw new Error("desktop_pet.surface_action_identity_unavailable");
  }
  if (sequence === undefined) {
    browserActionSequence =
      browserActionSequence >= Number.MAX_SAFE_INTEGER
        ? 1
        : browserActionSequence + 1;
  }
  const action: DesktopPetSurfaceAction = {
    sessionOwner: identity.sessionOwner,
    generation: identity.generation,
    sequence: sequence ?? browserActionSequence,
    cue,
  };
  if (normalizeDesktopPetSurfaceAction(action) === null) {
    throw new Error("desktop_pet.surface_action_invalid");
  }
  if (!isTauri()) {
    window.dispatchEvent(
      new CustomEvent<DesktopPetSurfaceAction>(BROWSER_SURFACE_ACTION_EVENT, {
        detail: action,
      }),
    );
    return;
  }
  await emitTo(MODEL_WINDOW_LABEL, DESKTOP_PET_SURFACE_ACTION_EVENT, action);
}

export async function listenDesktopPetSurfaceAction(
  handler: (action: DesktopPetSurfaceAction) => void,
): Promise<UnlistenFn> {
  const receive = (value: unknown) => {
    const action = normalizeDesktopPetSurfaceAction(value);
    if (action !== null) handler(action);
  };
  if (!isTauri()) {
    const listener = (event: Event) =>
      receive((event as CustomEvent<unknown>).detail);
    window.addEventListener(BROWSER_SURFACE_ACTION_EVENT, listener);
    return () =>
      window.removeEventListener(BROWSER_SURFACE_ACTION_EVENT, listener);
  }
  return listen<unknown>(DESKTOP_PET_SURFACE_ACTION_EVENT, (event) =>
    receive(event.payload),
  );
}
