import type {
  Live2dActivityPhase,
  Live2dControl,
  Live2dControlMessage,
} from "./contracts.js";

export type Live2dProjectedStatus = Readonly<{
  phase: Live2dActivityPhase;
  text: string;
}>;

export type Live2dProjectionState = Readonly<{
  reply: string;
  status: Live2dProjectedStatus | null;
}>;

export const emptyLive2dProjection: Live2dProjectionState = {
  reply: "",
  status: null,
};

export type Live2dControlCursor = Readonly<{
  reply: number;
  status: number;
}>;

export const emptyLive2dControlCursor: Live2dControlCursor = {
  reply: 0,
  status: 0,
};

export function acceptLive2dControlMessage(
  cursor: Live2dControlCursor,
  message: Live2dControlMessage,
): Readonly<{
  cursor: Live2dControlCursor;
  control: Live2dControl | null;
}> {
  const lane =
    message.control.kind === "reply"
      ? "reply"
      : message.control.kind === "status"
        ? "status"
        : null;
  if (lane === null) return { cursor, control: message.control };
  if (
    !Number.isSafeInteger(message.sequence) ||
    message.sequence <= cursor[lane]
  ) {
    return { cursor, control: null };
  }
  return {
    cursor: { ...cursor, [lane]: message.sequence },
    control: message.control,
  };
}

export function projectLive2dControl(
  state: Live2dProjectionState,
  control: Live2dControl,
): Live2dProjectionState {
  if (control.kind === "reply") return { ...state, reply: control.text };
  if (control.kind !== "status") return state;
  return {
    ...state,
    status:
      control.phase === null || control.text === null
        ? null
        : { phase: control.phase, text: control.text },
  };
}

export function clearLive2dProjectedReply(
  state: Live2dProjectionState,
): Live2dProjectionState {
  return state.reply === "" ? state : { ...state, reply: "" };
}
