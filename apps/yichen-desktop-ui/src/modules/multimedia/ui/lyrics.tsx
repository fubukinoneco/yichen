import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { LyricLine, LyricPresentation } from "../adapters/lyric-presentation.js";

const ROW_HEIGHT = 60;
const OVERSCAN = 3;

export function LyricScroller({ lyrics, visible, onSeek }: {
  lyrics: LyricPresentation;
  visible: boolean;
  onSeek?: ((line: LyricLine, resource: string) => void) | undefined;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const [bounds, setBounds] = useState({ top: 0, height: 180 });
  const indices = useMemo(() => new Map(lyrics.lines.map((line, index) => [line.id, index])), [lyrics.lines]);
  const active = new Set(lyrics.activeIds);
  const index = lyrics.activeIds.map(id => indices.get(id)).find(value => value !== undefined) ?? -1;

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node) return;
    const measure = () => {
      if (node.clientHeight > 0) setBounds(previous => {
        const next = { top: node.scrollTop, height: node.clientHeight };
        return previous.top === next.top && previous.height === next.height ? previous : next;
      });
    };
    measure();
    const observer = typeof ResizeObserver === "function" ? new ResizeObserver(measure) : null;
    observer?.observe(node);
    return () => observer?.disconnect();
  }, []);

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !visible || index < 0) return;
    const height = node.clientHeight || bounds.height;
    const top = Math.max(0, Math.min(lyrics.lines.length * ROW_HEIGHT - height,
      index * ROW_HEIGHT - (height - ROW_HEIGHT) / 2));
    node.scrollTop = top;
    setBounds(previous => previous.top === top ? previous : { ...previous, top });
  }, [index, bounds.height, lyrics.lines.length, visible]);

  const start = Math.max(0, Math.floor(bounds.top / ROW_HEIGHT) - OVERSCAN);
  const end = Math.min(lyrics.lines.length, start + Math.ceil(bounds.height / ROW_HEIGHT) + OVERSCAN * 2 + 1);
  return <section className="mm-lyric-panel" aria-label="滚动歌词">
    <div ref={viewport} className="mm-lyrics-scroll" tabIndex={0} role="list" aria-label="歌词"
      onScroll={event => {
        const node = event.currentTarget;
        setBounds(previous => ({ top: node.scrollTop, height: node.clientHeight || previous.height }));
      }}>
      <div aria-hidden="true" style={{ height: start * ROW_HEIGHT }} />
      {lyrics.lines.slice(start, end).map(line => <div key={line.id} role="listitem" className="mm-lyric-row">
        <button type="button" title={line.text} data-lyric-id={line.id}
          aria-current={active.has(line.id) ? "true" : undefined} disabled={!onSeek}
          className={active.has(line.id) ? "is-current" : ""} onClick={() => onSeek?.(line, lyrics.resource)}>
          <span>{line.text}</span>
        </button>
      </div>)}
      <div aria-hidden="true" style={{ height: (lyrics.lines.length - end) * ROW_HEIGHT }} />
    </div>
  </section>;
}
