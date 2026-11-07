export type ConversationHistoryWindowPage<
  Message,
  Cursor extends number | string = number,
> = Readonly<{
  messages: ReadonlyArray<Message>;
  nextCursor: Cursor | null;
}>;

export type ConversationDisplayCache<Message> = Readonly<{
  version: 1;
  binding_fence: string;
  messages: readonly Message[];
  anchor_message_id: string | null;
}>;
export type ConversationDisplayCacheEntry = Readonly<{
  conversation_id: string;
  display_title: string;
  conversation_kind: "public_room" | "direct" | "group";
  updated_at_unix_ms: number;
}>;

/** A durable latest-page anchor, never a live or send-result UI row. */
export async function readConversationHistoryWindow<
  Message,
  Page extends ConversationHistoryWindowPage<Message, Cursor>,
  Cursor extends number | string = number,
>(
  anchorKey: string | null,
  load: (cursor: Cursor | null) => Promise<Page>,
  messageKey: (message: Message) => string,
  isCurrent: () => boolean,
  needsEarlierPage: (messages: ReadonlyArray<Message>) => boolean = () => false,
): Promise<Readonly<{
  messages: ReadonlyArray<Message>;
  latestPage: Page;
  oldestPage: Page;
  anchorKey: string | null;
}> | null> {
  let cursor: Cursor | null = null;
  const cursors = new Set<Cursor>();
  let latestPage: Page | null = null;
  const messages: Message[] = [];
  let connected = anchorKey === null;
  while (isCurrent()) {
    const page = await load(cursor);
    if (!isCurrent()) return null;
    latestPage ??= page;
    messages.unshift(...page.messages);
    connected ||= page.messages.some(
      (message) => messageKey(message) === anchorKey,
    );
    if (
      (connected && !needsEarlierPage(messages)) ||
      page.nextCursor === null
    ) {
      const latest = latestPage.messages.at(-1);
      return {
        messages,
        latestPage,
        oldestPage: page,
        anchorKey: latest === undefined ? null : messageKey(latest),
      };
    }
    if (
      cursors.has(page.nextCursor) ||
      (typeof page.nextCursor === "number" &&
        (!Number.isSafeInteger(page.nextCursor) ||
          page.nextCursor <= 0 ||
          (typeof cursor === "number" && page.nextCursor >= cursor))) ||
      (typeof page.nextCursor === "string" && page.nextCursor.length === 0)
    ) {
      throw new Error("Conversation history cursor did not advance");
    }
    cursors.add(page.nextCursor);
    cursor = page.nextCursor;
  }
  return null;
}

export function continuousDisplayedThreadSequence(
  messages: ReadonlyArray<Readonly<{ thread_sequence: number }>>,
  acknowledged: number,
): number {
  let sequence = acknowledged;
  for (const message of messages) {
    if (message.thread_sequence <= sequence) continue;
    if (message.thread_sequence !== sequence + 1) break;
    sequence = message.thread_sequence;
  }
  return sequence;
}
