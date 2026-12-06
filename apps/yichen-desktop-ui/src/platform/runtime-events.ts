import { listen } from "@tauri-apps/api/event";

import type {
  BeichenConversationTerminalDelivery,
  BeichenConversationUpdate,
  DesktopExitRequestNotice,
  DesktopExitRequestSource,
  EventEnvelope,
} from "../../../../.tmp/yichen-contracts/index.js";
import { beichenRuntime } from "./beichen-runtime.js";
import type { DesktopBootstrapHealth } from "./desktop-runtime.js";
import { PROTOCOL_VERSION } from "./ipc-client.js";

const RUNTIME_READY_EVENT = "desktop.runtime_ready";
const RUNTIME_READY_CHANNEL = "desktop:runtime-ready";
const EXIT_REQUESTED_EVENT = "desktop.exit_requested";
const EXIT_REQUESTED_CHANNEL = "desktop:exit-requested";
const BEICHEN_CONVERSATION_EVENT = "beichen.conversation_update";
const BEICHEN_CONVERSATION_CHANNEL = "beichen:conversation-update";
const BEICHEN_OUTBOUND_NOTIFICATION_EVENT = "beichen.outbound_notification";
const BEICHEN_OUTBOUND_NOTIFICATION_CHANNEL = "beichen:outbound-notification";
const BEICHEN_CONVERSATION_TERMINAL_WAKE_EVENT =
  "beichen.conversation_terminal_wake";
const BEICHEN_CONVERSATION_TERMINAL_WAKE_CHANNEL =
  "beichen:conversation-terminal-wake";

export type FrontendRuntimeEvent =
  | Readonly<{ type: "runtime.ready"; health: DesktopBootstrapHealth }>
  | Readonly<{
      type: "desktop.exit_requested";
      source: DesktopExitRequestSource;
    }>
  | Readonly<{
      type: "beichen.conversation_update";
      update: BeichenConversationUpdate;
    }>
  | Readonly<{
      type: "beichen.conversation_terminal_delivery";
      delivery: BeichenConversationTerminalDelivery;
    }>
  | Readonly<{
      type: "beichen.outbound_notification";
      notification: BeichenOutboundNotification;
    }>
  | Readonly<{ type: "beichen.conversation_terminal_wake" }>;

export type BeichenOutboundNotification = Readonly<{
  delivery_id: string;
  session_id: string;
  text: string;
}> &
  (
    | Readonly<{ intent_id: string; response_id?: never }>
    | Readonly<{ response_id: string; intent_id?: never }>
  );

export async function replayBeichenTerminalDeliveries(
  listener: (event: FrontendRuntimeEvent) => void,
): Promise<void> {
  const result = await beichenRuntime.terminalDeliveries();
  const newest = [...result.deliveries].sort(
    (left, right) => right.created_at_unix_ms - left.created_at_unix_ms,
  )[0];
  const ordered = [...result.deliveries].sort((left, right) => {
    const leftPreferred = left.session_id === newest?.session_id;
    const rightPreferred = right.session_id === newest?.session_id;
    if (leftPreferred !== rightPreferred) return leftPreferred ? -1 : 1;
    return left.created_at_unix_ms - right.created_at_unix_ms;
  });
  for (const delivery of ordered) {
    listener({ type: "beichen.conversation_terminal_delivery", delivery });
  }
}

export async function subscribeRuntimeEvents(
  listener: (event: FrontendRuntimeEvent) => void,
): Promise<() => void> {
  const stopRuntime = await listen<EventEnvelope<DesktopBootstrapHealth>>(
    RUNTIME_READY_CHANNEL,
    ({ payload }) => {
      if (matches(payload, RUNTIME_READY_EVENT)) {
        listener({ type: "runtime.ready", health: payload.payload });
      }
    },
  );
  try {
    const stopExit = await listen<EventEnvelope<DesktopExitRequestNotice>>(
      EXIT_REQUESTED_CHANNEL,
      ({ payload }) => {
        if (matches(payload, EXIT_REQUESTED_EVENT)) {
          listener({
            type: "desktop.exit_requested",
            source: payload.payload.source,
          });
        }
      },
    );
    try {
      const stopBeichen = await listen<
        EventEnvelope<BeichenConversationUpdate>
      >(BEICHEN_CONVERSATION_CHANNEL, ({ payload }) => {
        if (matches(payload, BEICHEN_CONVERSATION_EVENT)) {
          listener({
            type: "beichen.conversation_update",
            update: payload.payload,
          });
        }
      });
      try {
        const stopOutbound = await listen<EventEnvelope<unknown>>(
          BEICHEN_OUTBOUND_NOTIFICATION_CHANNEL,
          ({ payload }) => {
            if (matches(payload, BEICHEN_OUTBOUND_NOTIFICATION_EVENT)) {
              const notification = parseBeichenOutboundNotification(
                payload.payload,
              );
              if (notification !== null) {
                listener({
                  type: "beichen.outbound_notification",
                  notification,
                });
              }
            }
          },
        );
        try {
          const stopTerminal = await listen<EventEnvelope<null>>(
            BEICHEN_CONVERSATION_TERMINAL_WAKE_CHANNEL,
            ({ payload }) => {
              if (matches(payload, BEICHEN_CONVERSATION_TERMINAL_WAKE_EVENT)) {
                listener({ type: "beichen.conversation_terminal_wake" });
              }
            },
          );
          return () => {
            stopTerminal();
            stopOutbound();
            stopBeichen();
            stopExit();
            stopRuntime();
          };
        } catch (error) {
          stopOutbound();
          throw error;
        }
      } catch (error) {
        stopBeichen();
        throw error;
      }
    } catch (error) {
      stopExit();
      throw error;
    }
  } catch (error) {
    stopRuntime();
    throw error;
  }
}

export function parseBeichenOutboundNotification(
  value: unknown,
): BeichenOutboundNotification | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null;
  }
  const record = value as Record<string, unknown>;
  if (
    Object.keys(record).length !== 4 ||
    !validIdentifier(record.delivery_id, 512) ||
    !(
      validOutboundIntentId(record.intent_id) ||
      (typeof record.response_id === "string" &&
        /^resp_[0-9a-f]{32}$/.test(record.response_id))
    ) ||
    !validIdentifier(record.session_id, 2_048) ||
    !validText(record.text, 16_000)
  ) {
    return null;
  }
  const body = {
    delivery_id: record.delivery_id,
    session_id: record.session_id,
    text: record.text,
  };
  return validOutboundIntentId(record.intent_id)
    ? { ...body, intent_id: record.intent_id }
    : { ...body, response_id: record.response_id as string };
}

function validIdentifier(value: unknown, maxLength: number): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= maxLength &&
    !hasControl(value)
  );
}

function validOutboundIntentId(value: unknown): value is string {
  return typeof value === "string" && /^out_[0-9a-f]{32}$/.test(value);
}

function validText(value: unknown, maxCharacters: number): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= maxCharacters &&
    !hasForbiddenControl(value)
  );
}

function hasForbiddenControl(value: string): boolean {
  return [...value].some((character) => {
    const code = character.codePointAt(0) ?? 0;
    return (
      (code <= 0x1f &&
        character !== "\n" &&
        character !== "\r" &&
        character !== "\t") ||
      code === 0x7f
    );
  });
}

function hasControl(value: string): boolean {
  return [...value].some((character) => {
    const code = character.codePointAt(0) ?? 0;
    return code <= 0x1f || code === 0x7f;
  });
}

function matches<T>(envelope: EventEnvelope<T>, event: string): boolean {
  return (
    envelope.event === event &&
    envelope.protocol_version.major === PROTOCOL_VERSION.major &&
    envelope.protocol_version.minor === PROTOCOL_VERSION.minor
  );
}
