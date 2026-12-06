import type { ConversationLiveDelivery } from "../../platform/conversation-live-runtime.js";

export type RoomSpeechContext = Readonly<{
  ownerId: string;
  workspaceId: string;
  mode: "personal" | "trusted_device" | "server";
  selfActorId: string;
  assistantActorId: string;
  actors: ReadonlyArray<Readonly<{ actorId: string; authorId: string }>>;
  publicConversationIds?: readonly string[];
}>;

export const ROOM_LIVE_SPEECH_DURATION_MS = 600_000;
type SpeechClock = Readonly<{
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(handle: unknown): void;
}>;
const defaultClock: SpeechClock = {
  setTimeout: (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  clearTimeout: (handle) =>
    globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Only fresh, source-proven public text may enter this view-local overlay. */
export function projectRoomLiveSpeech(
  delivery: ConversationLiveDelivery,
  context: RoomSpeechContext,
): Readonly<{ actorId: string; text: string }> | null {
  const { body } = delivery;
  if (body.workspace_id !== context.workspaceId || body.text.trim() === ""
    || !context.publicConversationIds?.includes(body.conversation_id)
    || (body.channel !== "server_framework" && body.channel !== "personal_framework"))
    return null;
  const matches = context.actors.filter((actor) => actor.authorId === body.author_id);
  const actorId = matches.length === 1 ? matches[0]?.actorId : undefined;
  return actorId === undefined
    ? null
    : { actorId, text: Array.from(body.text).slice(0, 160).join("") };
}

/** Ephemeral overlays have one fixed lifetime; no history timestamp can create one. */
export class RoomLiveSpeech {
  readonly #clock: SpeechClock;
  readonly #onChange: (speech: ReadonlyMap<string, string>) => void;
  readonly #timers = new Map<string, unknown>();
  readonly #speech = new Map<string, string>();
  constructor(
    onChange: (speech: ReadonlyMap<string, string>) => void,
    clock: SpeechClock = defaultClock,
  ) {
    this.#clock = clock;
    this.#onChange = onChange;
  }
  receive(
    delivery: ConversationLiveDelivery,
    context: RoomSpeechContext,
  ): void {
    const item = projectRoomLiveSpeech(delivery, context);
    if (item === null) return;
    const previous = this.#timers.get(item.actorId);
    if (previous !== undefined) this.#clock.clearTimeout(previous);
    this.#speech.set(item.actorId, item.text);
    this.#timers.set(
      item.actorId,
      this.#clock.setTimeout(() => {
        this.#timers.delete(item.actorId);
        this.#speech.delete(item.actorId);
        this.#onChange(new Map(this.#speech));
      }, ROOM_LIVE_SPEECH_DURATION_MS),
    );
    this.#onChange(new Map(this.#speech));
  }
  clear(): void {
    for (const timer of this.#timers.values()) this.#clock.clearTimeout(timer);
    this.#timers.clear();
    this.#speech.clear();
    this.#onChange(new Map());
  }
}
