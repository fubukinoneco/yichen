import { ArrowDown } from "lucide-react";
import { type ReactNode, type UIEvent, useCallback, useLayoutEffect, useRef, useState } from "react";
import { observeConversationLayout } from "../../ai/ai-conversation-scroll.js";

type PrependAnchor = Readonly<{ row: Element; offset: number }>;

function scrollToEnd(viewport: HTMLElement) {
  if (viewport.clientHeight !== 0 && viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight > 1)
    viewport.scrollTop = viewport.scrollHeight;
}

export function useConversationMessageScroll(
  context: string | null,
  rows: readonly unknown[],
  browsingEarlier: boolean,
) {
  const viewport = useRef<HTMLDivElement>(null);
  const stack = useRef<HTMLDivElement>(null);
  const reading = useRef({ context: null as string | null, following: true, prepend: null as PrependAnchor | null });
  const [awayContext, setAwayContext] = useState<string | null>(null);

  const setFollowing = useCallback((following: boolean) => {
    const current = reading.current;
    if (current.following === following) return;
    current.following = following;
    setAwayContext(following ? null : current.context);
  }, []);

  const followLatest = useCallback(() => {
    if (reading.current.context === null) return;
    reading.current.prepend = null;
    setFollowing(true);
    if (viewport.current !== null) scrollToEnd(viewport.current);
  }, [setFollowing]);

  const anchorPrepend = useCallback(() => {
    const element = viewport.current;
    if (reading.current.context === null || element === null || stack.current === null) return;
    const bounds = element.getBoundingClientRect();
    const row = Array.from(stack.current.children).find((child) => {
      if (!child.classList.contains("conversation-module__message")) return false;
      const boundsOfRow = child.getBoundingClientRect();
      return boundsOfRow.bottom > bounds.top && boundsOfRow.top < bounds.bottom;
    });
    reading.current.prepend = row === undefined ? null : { row, offset: row.getBoundingClientRect().top - bounds.top };
    setFollowing(false);
  }, [setFollowing]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: Committed rows also drive the viewport when the message count holds steady.
  useLayoutEffect(() => {
    const current = reading.current;
    if (current.context !== context) {
      current.context = context;
      current.prepend = null;
      setFollowing(true);
    }
    const element = viewport.current;
    if (context === null || element === null) return;
    const anchor = current.prepend;
    current.prepend = null;
    if (anchor !== null && element.contains(anchor.row)) {
      // Use the retained row rather than total height, which may include incoming or reflowed content.
      const offset = anchor.row.getBoundingClientRect().top - element.getBoundingClientRect().top;
      element.scrollTop += offset - anchor.offset;
    } else if (current.following && !browsingEarlier) {
      scrollToEnd(element);
    }
  }, [context, rows, browsingEarlier, setFollowing]);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (context === null || browsingEarlier || element === null) return;
    return observeConversationLayout(element, stack.current, () => {
      if (viewport.current === element && reading.current.context === context && reading.current.following)
        scrollToEnd(element);
    });
  }, [context, browsingEarlier]);

  const onScroll = (event: UIEvent<HTMLDivElement>) => {
    if (context === null || browsingEarlier || reading.current.prepend !== null) return;
    const element = event.currentTarget;
    setFollowing(element.scrollHeight - element.scrollTop - element.clientHeight < 40);
  };

  return { viewport, stack, anchorPrepend, followLatest, onScroll, awayFromLatest: context !== null && awayContext === context };
}

export function ConversationMessageViewport({
  scroll,
  label,
  onLoadLatest,
  loadingEarlier,
  children,
}: {
  scroll: ReturnType<typeof useConversationMessageScroll>;
  label: string;
  onLoadLatest?: (() => void) | undefined;
  loadingEarlier?: boolean | undefined;
  children: ReactNode;
}) {
  return (
    <div className="conversation-module__message-window">
      <div className="conversation-module__messages" ref={scroll.viewport} tabIndex={0} aria-label={label} aria-live="polite" onScroll={scroll.onScroll}>
        <div className="conversation-module__message-stack" ref={scroll.stack}>{children}</div>
      </div>
      {onLoadLatest !== undefined || scroll.awayFromLatest ? (
        <button className="conversation-module__latest" type="button" title="回到最新消息" aria-label="回到最新消息" disabled={loadingEarlier}
          onClick={() => {
            scroll.viewport.current?.focus({ preventScroll: true });
            (onLoadLatest ?? scroll.followLatest)();
          }}>
          <ArrowDown size={16} aria-hidden="true" />
        </button>
      ) : null}
    </div>
  );
}
