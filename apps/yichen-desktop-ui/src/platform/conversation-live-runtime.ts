import { listen } from "@tauri-apps/api/event";
import type {
  BeichenActivitySnapshot,
  BeichenConversationLiveBodyEvent,
  BeichenConversationLiveReady,
  ConversationLiveBody,
  ConversationLivePollResult,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ConversationProjectionTarget } from "../modules/conversation/projection-target.js";
import { validActivitySnapshot } from "./beichen-activity-store.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type ConversationLiveActivity = Pick<
  BeichenActivitySnapshot,
  "stream_id" | "revision" | "channels"
>;

export type ConversationLivePrincipal = Readonly<{
  accountId: string;
  personId: string;
}>;
export type ConversationLiveDelivery = Readonly<{
  body: ConversationLiveBody;
  principal: ConversationLivePrincipal | null;
}>;
export type ConversationLivePorts = Readonly<{
  listen: (
    listener: (event: BeichenConversationLiveBodyEvent) => void,
  ) => Promise<() => void>;
  listenActivity?:
    | ((
        listener: (snapshot: BeichenActivitySnapshot) => void,
      ) => Promise<() => void>)
    | undefined;
  ready: (
    sessionId: string,
    subscriptionId: string,
  ) => Promise<BeichenConversationLiveReady>;
  epoch: () => string;
  setTimeout: (callback: () => void, delayMs: number) => unknown;
  clearTimeout: (handle: unknown) => void;
}>;
const defaultPorts: ConversationLivePorts = {
  listen: async (listener) =>
    listen<BeichenConversationLiveBodyEvent>(
      "beichen-conversation-live-body",
      ({ payload }) => listener(payload),
    ),
  listenActivity: async (listener) =>
    listen<BeichenActivitySnapshot>("beichen-activity-update", ({ payload }) =>
      listener(payload),
    ),
  ready: (sessionId, subscriptionId) =>
    invokeDesktopCommand(
      "beichen_conversation_live_ready",
      "beichen.conversation_live_ready",
      { session_id: sessionId, subscription_id: subscriptionId },
    ),
  epoch: () => globalThis.crypto.randomUUID(),
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (handle) =>
    globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};

export function validConversationLiveBody(
  value: unknown,
): value is ConversationLiveBody {
  if (
    !isRecord(value) ||
    Object.keys(value).some(
      (key) =>
        ![
          "sequence",
          "channel",
          "workspace_id",
          "conversation_id",
          "message_id",
          "author_id",
          "role",
          "text",
        ].includes(key),
    )
  )
    return false;
  return (
    Number.isSafeInteger(value.sequence) &&
    Number(value.sequence) > 0 &&
    ["native", "personal_framework", "server_framework"].includes(
      String(value.channel),
    ) &&
    ["user", "assistant"].includes(String(value.role)) &&
    [
      value.workspace_id,
      value.conversation_id,
      value.message_id,
      value.author_id,
    ].every(validIdentifier) &&
    typeof value.text === "string" &&
    value.text.trim() !== "" &&
    Array.from(value.text).length <= 8192
  );
}
function validIdentifier(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= 256 &&
    !Array.from(value).some((character) => {
      const code = character.codePointAt(0) ?? 0;
      return code < 32 || code === 127;
    })
  );
}
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function parseConversationLivePoll(
  result: WorkspaceRemoteCapabilityInvokeResult,
  target: Exclude<
    ConversationProjectionTarget,
    { kind: "native" | "personal-thread" }
  >,
  epoch: string,
): {
  event: ConversationLiveBody | null;
  principal: ConversationLivePrincipal | null;
  activity: ConversationLiveActivity | null;
} {
  const server = target.kind === "server";
  if (
    result.content_id !==
      (server ? "server.conversation" : "framework.beichen") ||
    result.action !==
      (server ? "conversation.live_poll" : "framework.live_poll") ||
    !isRecord(result.data)
  )
    throw new Error("conversation.live_poll_envelope_invalid");
  const projection = server ? result.data.projection : result.data;
  if (
    !isRecord(projection) ||
    projection.epoch !== epoch ||
    (projection.event !== null && !validConversationLiveBody(projection.event))
  )
    throw new Error("conversation.live_poll_payload_invalid");
  const event = projection.event as ConversationLivePollResult["event"];
  if (
    event !== null &&
    (event.workspace_id !== target.workspaceId ||
      event.channel !== (server ? "server_framework" : "personal_framework") ||
      (target.conversationId !== undefined && event.conversation_id !== target.conversationId))
  )
    throw new Error("conversation.live_poll_scope_mismatch");
  const principal =
    !server &&
    validIdentifier(result.data.caller_account_id) &&
    validIdentifier(result.data.caller_person_id)
      ? {
          accountId: result.data.caller_account_id,
          personId: result.data.caller_person_id,
        }
      : null;
  if (
    !server &&
    event !== null &&
    (target.conversationId !== undefined
      ? principal === null || event.author_id !== (event.role === "user" ? principal.accountId : "beichen")
      : principal !== null && event.conversation_id !== principal.accountId)
  )
    throw new Error("conversation.live_poll_principal_mismatch");
  const activity = result.data.activity;
  if (
    activity !== undefined &&
    activity !== null &&
    (!isRecord(activity) ||
      Object.keys(activity).some(
        (key) => !["stream_id", "revision", "channels"].includes(key),
      ) ||
      !validActivitySnapshot({
        stream_id: activity.stream_id as string,
        revision: activity.revision as BeichenActivitySnapshot["revision"],
        channels: activity.channels as BeichenActivitySnapshot["channels"],
        owner_id: "authenticated-host",
        workspace_id: target.workspaceId,
        updated_at_unix_ms: 0,
      }))
  )
    throw new Error("conversation.live_activity_invalid");
  return {
    event,
    principal,
    activity: (activity ?? null) as ConversationLiveActivity | null,
  };
}

export function parsePersonalConversationLivePoll(
  value: unknown,
  workspaceId: string,
  conversationId: string,
  epoch: string,
): ConversationLivePollResult {
  if (
    !isRecord(value) ||
    Object.keys(value).length !== 2 ||
    value.epoch !== epoch ||
    (value.event !== null && !validConversationLiveBody(value.event))
  )
    throw new Error("conversation.live_poll_payload_invalid");
  const event = value.event as ConversationLiveBody | null;
  if (
    event !== null &&
    (event.channel !== "personal_framework" ||
      event.workspace_id !== workspaceId ||
      event.conversation_id !== conversationId)
  )
    throw new Error("conversation.live_poll_scope_mismatch");
  return { epoch, event };
}

/** A view epoch is live-only: it owns no replay cursor, history queue, or recovery delivery. */
export function subscribeConversationLive(
  target: ConversationProjectionTarget,
  ownerId: string,
  onBody: (delivery: ConversationLiveDelivery) => void,
  onReset: () => void,
  ports: ConversationLivePorts = defaultPorts,
  onActivity?: (activity: ConversationLiveActivity | null) => void,
): () => void {
  let active = true;
  let generation = 0;
  let epoch = ports.epoch();
  let ready: BeichenConversationLiveReady | null = null;
  let stopEvents: (() => void) | undefined;
  let stopConnection: (() => void) | undefined;
  let stopActivity: (() => void) | undefined;
  let registrationFlight = false;
  let timer: unknown;
  const seen = new Set<string>();
  const retiredStreams = new Set<string>();
  const reset = () => {
    generation += 1;
    epoch = ports.epoch();
    ready = null;
    seen.clear();
    onReset();
  };
  const register = () => {
    if (registrationFlight || !active) return;
    if (timer !== undefined) ports.clearTimeout(timer);
    timer = undefined;
    reset();
    const expectedGeneration = generation;
    const subscriptionId = epoch;
    if (target.kind !== "native") return;
    let retry = 0;
    const attempt = async () => {
      if (!active || expectedGeneration !== generation) return;
      registrationFlight = true;
      try {
        const acknowledgement = await ports.ready(
          target.conversationId,
          subscriptionId,
        );
        if (!active || expectedGeneration !== generation) return;
        if (
          acknowledgement.owner_id !== ownerId ||
          acknowledgement.workspace_id !== target.workspaceId ||
          acknowledgement.session_id !== target.conversationId ||
          acknowledgement.subscription_id !== subscriptionId ||
          !validIdentifier(acknowledgement.stream_id) ||
          !Number.isSafeInteger(acknowledgement.sequence) ||
          acknowledgement.sequence < 0
        )
          throw new Error("conversation.live_ready_scope_mismatch");
        ready = acknowledgement;
      } catch (cause) {
        if (active && expectedGeneration === generation) onReset();
        const code =
          isRecord(cause) && typeof cause.code === "string"
            ? cause.code
            : cause instanceof Error
              ? cause.message
              : "";
        const transient = [
          "beichen.live_busy",
          "beichen.not_ready",
          "beichen.not_running",
          "beichen.live_scope_changed",
          "beichen.operation_busy",
        ].includes(code);
        if (
          active &&
          expectedGeneration === generation &&
          transient &&
          retry < 3
        ) {
          const delay = [1000, 2000, 5000][retry++] ?? 5000;
          timer = ports.setTimeout(() => {
            timer = undefined;
            void attempt();
          }, delay);
        }
      } finally {
        registrationFlight = false;
      }
    };
    void attempt();
  };
  if (target.kind === "native") {
    void ports
      .listen((event) => {
        if (
          !active ||
          !isRecord(event) ||
          event.owner_id !== ownerId ||
          !validConversationLiveBody(event.body) ||
          event.body.channel !== "native" ||
          event.body.workspace_id !== target.workspaceId ||
          event.body.conversation_id !== target.conversationId ||
          retiredStreams.has(event.stream_id)
        )
          return;
        if (ready === null) return;
        if (event.stream_id !== ready.stream_id) {
          retiredStreams.add(ready.stream_id);
          void register();
          return;
        }
        if (event.body.sequence <= ready.sequence) return;
        const key = `${event.body.role}:${event.body.message_id}`;
        if (seen.has(key)) return;
        seen.add(key);
        if (seen.size > 256) seen.delete(seen.values().next().value ?? "");
        onBody({ body: event.body, principal: null });
      })
      .then((stop) => {
        if (!active) {
          stop();
          return;
        }
        stopEvents = stop;
        register();
        void ports
          .listenActivity?.((snapshot) => {
            if (
              !active ||
              !validActivitySnapshot(snapshot) ||
              snapshot.owner_id !== ownerId ||
              snapshot.workspace_id !== target.workspaceId ||
              retiredStreams.has(snapshot.stream_id)
            )
              return;
            if (ready === null) {
              if (timer === undefined) register();
            } else if (ready.stream_id !== snapshot.stream_id) {
              retiredStreams.add(ready.stream_id);
              register();
            }
          })
          .then((remove) => {
            if (!active) remove();
            else stopActivity = remove;
          })
          .catch(() => undefined);
      })
      .catch(() => {
        if (active) onReset();
      });
  } else {
    let pollFlight = false;
    let resumePending = false;
    const poll = async (expectedGeneration: number) => {
      if (
        !active ||
        expectedGeneration !== generation ||
        target.runtime.connectionState?.isPaused(target.workspaceId)
      )
        return;
      if (pollFlight) {
        resumePending = true;
        return;
      }
      pollFlight = true;
      const requestedEpoch = epoch;
      try {
        let delivery: ReturnType<typeof parseConversationLivePoll>;
        if (target.kind === "personal-thread") {
          if (target.runtime.livePoll === undefined)
            throw new Error("conversation.live_poll_unsupported");
          const result = await target.runtime.livePoll(
            target.workspaceId,
            target.conversationId,
            requestedEpoch,
          );
          delivery = { event: result.event, principal: null, activity: null };
        } else {
          delivery = parseConversationLivePoll(
            await target.runtime.invoke({
              workspace_id: target.workspaceId,
              content_id:
                target.kind === "server"
                  ? "server.conversation"
                  : "framework.beichen",
              action:
                target.kind === "server"
                  ? "conversation.live_poll"
                  : "framework.live_poll",
              effect: "read_only",
              arguments:
                target.kind === "server"
                  ? { thread_id: target.conversationId, epoch: requestedEpoch }
                  : { epoch: requestedEpoch, ...(target.conversationId === undefined ? {} : { conversation_id: target.conversationId }) },
            }),
            target,
            requestedEpoch,
          );
        }
        if (!active || expectedGeneration !== generation) return;
        const { event, principal, activity } = delivery;
        onActivity?.(activity);
        if (event !== null) {
          const key = `${event.role}:${event.message_id}`;
          if (!seen.has(key)) {
            seen.add(key);
            if (seen.size > 256) seen.delete(seen.values().next().value ?? "");
            onBody({ body: event, principal });
          }
        }
        timer = ports.setTimeout(() => {
          timer = undefined;
          void poll(expectedGeneration);
        }, 0);
      } catch {
        if (!active || expectedGeneration !== generation) return;
        reset();
        // Reconnection is explicit through the authenticated runtime; no replay or hidden retry.
      } finally {
        pollFlight = false;
        if (resumePending) {
          resumePending = false;
          void poll(generation);
        }
      }
    };
    reset();
    stopConnection = target.runtime.connectionState?.subscribe(
      target.workspaceId,
      () => {
        if (!active) return;
        if (timer !== undefined) ports.clearTimeout(timer);
        timer = undefined;
        resumePending = false;
        reset();
        if (!target.runtime.connectionState?.isPaused(target.workspaceId))
          void poll(generation);
      },
    );
    void poll(generation);
  }
  return () => {
    active = false;
    generation += 1;
    stopEvents?.();
    stopConnection?.();
    stopActivity?.();
    if (timer !== undefined) ports.clearTimeout(timer);
    onReset();
  };
}
