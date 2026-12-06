export type ConversationScrollAnchor = Readonly<{
  firstMessageId: string | null;
  messageCount: number;
  scrollHeight: number;
  scrollTop: number;
}>;

export function conversationScrollTarget(
  input: Readonly<{
    scrollTop: number;
    scrollHeight: number;
    messageCount: number;
    firstMessageId: string | null;
    contextChanged: boolean;
    followingBottom: boolean;
    historyLoading: boolean;
    anchor: ConversationScrollAnchor | null;
    anchorOffsetDelta?: number;
  }>,
): Readonly<{
  scrollTop: number | null;
  followingBottom: boolean;
  clearAnchor: boolean;
}> {
  if (input.contextChanged) {
    return {
      scrollTop: input.scrollHeight,
      followingBottom: true,
      clearAnchor: true,
    };
  }
  if (input.anchor !== null) {
    const prepended =
      input.messageCount > input.anchor.messageCount &&
      input.firstMessageId !== input.anchor.firstMessageId;
    return {
      scrollTop: prepended
        ? input.anchorOffsetDelta === undefined
          ? input.anchor.scrollTop +
            input.scrollHeight -
            input.anchor.scrollHeight
          : input.scrollTop + input.anchorOffsetDelta
        : null,
      followingBottom: false,
      clearAnchor: prepended || !input.historyLoading,
    };
  }
  return {
    scrollTop: input.followingBottom ? input.scrollHeight : null,
    followingBottom: input.followingBottom,
    clearAnchor: false,
  };
}
