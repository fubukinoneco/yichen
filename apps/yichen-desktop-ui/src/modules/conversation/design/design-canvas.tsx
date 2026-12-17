import { ChevronLeft, ChevronRight, Maximize2, Minimize2, Minus, Plus, X } from "lucide-react";
import {
  type CSSProperties,
  type KeyboardEvent,
  type MouseEvent,
  memo,
  type ReactNode,
  type RefObject,
  type UIEvent,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { ConversationMarkdown } from "../../../ai/conversation-markdown.js";
import type { DesignWritingPreview } from "../../../platform/interactive-items.js";
import { designZoomPercentages as zoomLevels, type DesignZoomPercent } from "../../../platform/interactive-design-settings.js";
import type {
  DesignFile,
  DesignPage,
} from "../../../platform/interactive-design-runtime.js";

type DesignCanvasProps = Readonly<{
  file: DesignFile;
  page: number;
  onPageChange: (page: number) => void;
  presenting: boolean;
  presentationControls?: ReactNode;
  contentRef: RefObject<HTMLDivElement | null>;
  defaultZoom?: DesignZoomPercent;
  media?: ReadonlyMap<string, ReactNode> | undefined;
}>;

type ReadingPosition = Readonly<{
  fileId: string;
  page: number;
  fraction: number;
}>;
const baseZoomIndex = zoomLevels.indexOf(100);
const interactiveTarget =
  'button, a, input, textarea, select, summary, label, iframe, [tabindex], [contenteditable], [role="menu"]';
const fractionOf = (offset: number, span: number) =>
  Math.max(0, Math.min(1, offset / Math.max(1, span)));

const PageContent = memo(function PageContent({
  title,
  body,
  identity,
  streaming = false,
  media,
}: DesignPage & Readonly<{ identity: string; streaming?: boolean; media?: DesignCanvasProps["media"] }>) {
  return (
    <>
      {title.trim() && <h2 className="design-canvas__title">{title}</h2>}
      {body && (
        <div className="design-canvas__body">
          {/* Local pages use the normal opt-in sandbox, never file paths or a browser from the text. */}
          <ConversationMarkdown
            text={body}
            linkTargets={false}
            designTextColors
            expression={{ identity, streaming, ...(media ? { media } : {}) }}
          />
        </div>
      )}
    </>
  );
});

// A live page is never a DesignFile. Only the committed file can be selected or exported.
export function DesignWritingCanvas({ preview, format, presenting, controls, onDismiss }: Readonly<{
  preview: DesignWritingPreview;
  format: DesignFile["format"];
  presenting: boolean;
  controls: ReactNode;
  onDismiss?: (() => void) | undefined;
}>) {
  const [expanded, setExpanded] = useState(false);
  const scroller = useRef<HTMLDivElement>(null);
  const end = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  useLayoutEffect(() => {
    follow.current = true;
    if (scroller.current) scroller.current.scrollTop = 0;
  }, [preview.page_number, format]);
  useLayoutEffect(() => {
    const viewport = scroller.current;
    if (!viewport || !end.current || !follow.current || !preview.body) return;
    const extra = end.current.getBoundingClientRect().bottom - viewport.getBoundingClientRect().bottom;
    if (extra > 0) viewport.scrollTop += extra + 12;
  }, [preview.body, preview.page_number, format, expanded]);
  const slide = format === "pptx";
  const page = (
    <div inert>
      <PageContent title={preview.page_title || (!preview.body ? preview.title : "")} body={preview.body}
        identity={"draft/" + preview.page_number} streaming />
      <div ref={end} />
    </div>
  );
  const reader = {
    ref: scroller,
    onScroll: (event: UIEvent<HTMLDivElement>) => {
      const viewport = event.currentTarget;
      if (end.current) {
        follow.current = end.current.getBoundingClientRect().bottom <= viewport.getBoundingClientRect().bottom + 28;
      }
    },
  };
  return (
    <section className="design-canvas design-canvas--writing" aria-label="在编稿页" data-format={format}
      data-docked={!!onDismiss && !expanded && !presenting} data-presenting={presenting}>
      {slide ? (
        <div className="design-canvas__stage">
          <div className="design-canvas__viewport design-canvas__slide" {...reader}>{page}</div>
        </div>
      ) : (
        <div className="design-canvas__viewport" {...reader}>
          <div className="design-canvas__flow"><article className="design-canvas__page">{page}</article></div>
        </div>
      )}
      <div className="design-canvas__bar">
        <span role="status">正在编写第 {preview.page_number} {format === "chat" ? "节" : "页"} · 尚未保存</span>
        {onDismiss && !presenting && <div className="design-canvas__control-group">
          <button type="button" title={expanded ? "还原预览" : "展开预览"} aria-label={expanded ? "还原预览" : "展开预览"}
            onClick={() => setExpanded(!expanded)}>
            {expanded ? <Minimize2 size={15} aria-hidden="true" /> : <Maximize2 size={15} aria-hidden="true" />}
          </button>
          <button type="button" title="收起本次预览" aria-label="收起本次预览" onClick={onDismiss}>
            <X size={15} aria-hidden="true" />
          </button>
        </div>}
        {presenting && controls}
      </div>
    </section>
  );
}

function sections(viewport: HTMLDivElement) {
  return viewport.querySelectorAll<HTMLElement>(
    ".design-canvas__flow > .design-canvas__page",
  );
}

function hasReaderSelection(viewport: HTMLDivElement) {
  const selection = viewport.ownerDocument.getSelection();
  return (
    selection &&
    !selection.isCollapsed &&
    viewport.contains(selection.anchorNode)
  );
}

export function DesignCanvas({
  file,
  page,
  onPageChange,
  presenting,
  presentationControls,
  contentRef,
  defaultZoom = 100,
  media,
}: DesignCanvasProps) {
  const total = file.pages.length;
  const selected = Math.max(0, Math.min(total - 1, page));
  const slide = file.format === "pptx";
  const unit = file.format === "chat" ? "节" : "页";
  const label = slide
    ? "幻灯片"
    : file.format === "docx"
      ? "文档正文"
      : "长文正文";
  const [zoomIndex, setZoomIndex] = useState(() => zoomLevels.indexOf(defaultZoom));
  useLayoutEffect(() => setZoomIndex(zoomLevels.indexOf(defaultZoom)), [defaultZoom]);
  const zoom = zoomLevels[zoomIndex] ?? 100;
  const viewport = useRef<HTMLDivElement>(null);
  const bookmarks = useRef(new Map<string, ReadingPosition>());
  const geometry = useRef<Readonly<{
    node: HTMLDivElement;
    width: number;
    height: number;
  }> | null>(null);
  const restoredScroll = useRef<Readonly<{
    node: HTMLDivElement;
    top: number;
  }> | null>(null);
  const followedScroll = useRef<ReadingPosition | null>(null);
  const previous = useRef<Readonly<{
    zoom: number;
    presenting: boolean;
  }> | null>(null);
  const current = file.pages[selected];

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node) return;
    const old = previous.current;
    previous.current = { zoom, presenting };
    const follow = followedScroll.current;
    followedScroll.current = null;
    const saved = bookmarks.current.get(file.file_id);
    const position =
      saved?.page === selected
        ? saved
        : { fileId: file.file_id, page: selected, fraction: 0 };
    bookmarks.current.set(file.file_id, position);

    const restore = () => {
      if (!node.clientWidth || !node.clientHeight) return;
      geometry.current = {
        node,
        width: node.clientWidth,
        height: node.clientHeight,
      };
      // Reading position is relative to the selected page so resizing does not move to a different page.
      const bookmark = bookmarks.current.get(file.file_id) ?? position;
      if (slide)
        node.scrollTop =
          bookmark.fraction * (node.scrollHeight - node.clientHeight);
      else {
        const section = sections(node)[bookmark.page];
        if (section)
          node.scrollTop =
            bookmark.fraction * section.offsetHeight +
            (bookmark.page === 0 ? 0 : section.offsetTop);
      }
      restoredScroll.current = { node, top: node.scrollTop };
    };

    // A parent page update from a real scroll only updates the counter. Button/keyboard jumps restore position.
    if (
      follow?.fileId !== file.file_id ||
      follow.page !== selected ||
      old?.zoom !== zoom ||
      old?.presenting !== presenting
    ) {
      restore();
    }
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      const size = geometry.current;
      if (
        size?.node !== node ||
        size.width !== node.clientWidth ||
        size.height !== node.clientHeight
      )
        restore();
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [file.file_id, presenting, selected, slide, zoom]);

  function recordScroll(event: UIEvent<HTMLDivElement>) {
    const node = event.currentTarget;
    const size = geometry.current;
    if (
      event.target !== node ||
      size?.node !== node ||
      size.width !== node.clientWidth ||
      size.height !== node.clientHeight
    )
      return;
    const top = node.scrollTop;
    const restored = restoredScroll.current;
    if (restored?.node === node && restored.top === top) return;
    restoredScroll.current = null;
    if (slide) {
      if (node.scrollHeight > node.clientHeight) {
        bookmarks.current.set(file.file_id, {
          fileId: file.file_id,
          page: selected,
          fraction: fractionOf(top, node.scrollHeight - node.clientHeight),
        });
      }
      return;
    }
    const flow = sections(node);
    let index = 0;
    // The top reading line owns the page indicator, not what happens to be at the bottom of the viewport.
    for (let next = 1; next < flow.length; next++) {
      const section = flow[next];
      if (!section || section.offsetTop > top + 2) break;
      index = next;
    }
    if (
      node.scrollHeight > node.clientHeight &&
      top >= node.scrollHeight - node.clientHeight - 1 &&
      flow.length > 1
    ) {
      index = flow.length - 1;
    }
    const section = flow[index];
    if (!section) return;
    const position = {
      fileId: file.file_id,
      page: index,
      fraction: fractionOf(
        top - (index === 0 ? 0 : section.offsetTop),
        section.offsetHeight,
      ),
    };
    bookmarks.current.set(file.file_id, position);
    const follow = followedScroll.current;
    if (index !== (follow?.fileId === file.file_id ? follow.page : selected)) {
      followedScroll.current = position;
      onPageChange(index);
    }
  }

  function goTo(next: number) {
    if (next < 0 || next >= total || next === selected) return;
    followedScroll.current = null;
    onPageChange(next);
  }
  function pageKey(event: KeyboardEvent<HTMLDivElement>) {
    if (
      event.target !== event.currentTarget ||
      event.defaultPrevented ||
      event.nativeEvent.isComposing ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey ||
      hasReaderSelection(event.currentTarget)
    )
      return;
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    goTo(selected + (event.key === "ArrowLeft" ? -1 : 1));
  }
  function focusReader(event: MouseEvent<HTMLDivElement>) {
    const node = event.currentTarget;
    const target = event.target;
    if (!(target instanceof Element)) return;
    const control = target.closest(interactiveTarget);
    if (control && control !== node && node.contains(control)) return;
    if (hasReaderSelection(node)) return;
    node.focus({ preventScroll: true });
  }

  const readerProps = {
    ref: viewport,
    tabIndex: 0,
    role: "region",
    "aria-label": label,
    "aria-keyshortcuts": "ArrowLeft ArrowRight",
    onScroll: recordScroll,
    onClick: focusReader,
    onKeyDown: pageKey,
  };

  return (
    // biome-ignore lint/a11y/useSemanticElements: The presentation host's content ref is a div; name its focus region explicitly.
    <div
      className="design-canvas"
      data-format={file.format}
      data-presenting={presenting}
      ref={contentRef}
      role="region"
      aria-label="课件阅览"
      tabIndex={-1}
      onFocus={(event) => {
        if (event.target === event.currentTarget)
          viewport.current?.focus({ preventScroll: true });
      }}
      style={{ "--design-canvas-scale": zoom / 100 } as CSSProperties}
    >
      {slide ? (
        <div className="design-canvas__stage">
          <div
            className="design-canvas__viewport design-canvas__slide"
            {...readerProps}
          >
            {current && (
              <PageContent
                key={`${file.file_id}/${selected}`}
                {...current}
                media={media}
                identity={`design/${file.file_id}/${selected}`}
              />
            )}
          </div>
        </div>
      ) : (
        <div className="design-canvas__viewport" {...readerProps}>
          <div className="design-canvas__flow">
            {file.pages.map((content, index) => {
              return (
                <article
                  // biome-ignore lint/suspicious/noArrayIndexKey: Pages are addressed by position; titles and bodies are mutable and not unique.
                  key={`${file.file_id}/${index}`}
                  className="design-canvas__page"
                  aria-label={content.title.trim() || `第 ${index + 1} ${unit}`}
                >
                  <PageContent
                    {...content}
                    media={media}
                    identity={`design/${file.file_id}/${index}`}
                  />
                  {file.format === "docx" && (
                    <footer
                      className="design-canvas__sheet-number"
                      aria-hidden="true"
                    >
                      {index + 1}
                    </footer>
                  )}
                </article>
              );
            })}
          </div>
        </div>
      )}
      <div className="design-canvas__bar">
        <nav className="design-canvas__control-group" aria-label="翻页">
          <button
            type="button"
            title={`上一${unit}`}
            aria-label={`上一${unit}`}
            disabled={selected === 0}
            onClick={() => {
              goTo(selected - 1);
              viewport.current?.focus({ preventScroll: true });
            }}
          >
            <ChevronLeft size={16} aria-hidden="true" />
          </button>
          <output
            className="design-canvas__counter"
            aria-label={`第 ${selected + 1} ${unit}，共 ${total} ${unit}`}
          >
            {selected + 1} / {total}
          </output>
          <button
            type="button"
            title={`下一${unit}`}
            aria-label={`下一${unit}`}
            disabled={selected + 1 >= total}
            onClick={() => {
              goTo(selected + 1);
              viewport.current?.focus({ preventScroll: true });
            }}
          >
            <ChevronRight size={16} aria-hidden="true" />
          </button>
        </nav>
        <fieldset
          className="design-canvas__control-group"
          aria-label="正文缩放"
        >
          <button
            type="button"
            title="缩小正文"
            aria-label="缩小正文"
            disabled={zoomIndex === 0}
            onClick={() => setZoomIndex(zoomIndex - 1)}
          >
            <Minus size={15} aria-hidden="true" />
          </button>
          <button
            className="design-canvas__zoom"
            type="button"
            title="恢复 100%"
            aria-label={`当前 ${zoom}%，恢复 100%`}
            onClick={() => setZoomIndex(baseZoomIndex)}
          >
            {zoom}%
          </button>
          <button
            type="button"
            title="放大正文"
            aria-label="放大正文"
            disabled={zoomIndex === zoomLevels.length - 1}
            onClick={() => setZoomIndex(zoomIndex + 1)}
          >
            <Plus size={15} aria-hidden="true" />
          </button>
        </fieldset>
        {presenting && presentationControls}
      </div>
    </div>
  );
}
