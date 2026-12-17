import { ChevronDown, ChevronLeft, ChevronRight } from "lucide-react";
import { type ReactNode, useId } from "react";

export function EntryDisclosure({
  ordinal,
  title,
  summary,
  expanded,
  onToggle,
  children,
}: {
  ordinal: number;
  title: string;
  summary?: ReactNode;
  expanded: boolean;
  onToggle: () => void;
  children: ReactNode;
}) {
  const bodyId = useId();
  return (
    <article className="ig-entry">
      <button
        aria-controls={bodyId}
        aria-expanded={expanded}
        className="ig-entry-toggle"
        type="button"
        onClick={onToggle}
      >
        <span aria-hidden="true" className="ig-entry-number">
          {String(ordinal).padStart(2, "0")}
        </span>
        <span className="ig-entry-summary">
          <strong>{title}</strong>
          {summary !== undefined ? <span>{summary}</span> : null}
        </span>
        <ChevronDown
          aria-hidden="true"
          className="ig-entry-chevron"
          size={16}
        />
      </button>
      <div className="ig-entry-detail" hidden={!expanded} id={bodyId}>
        {expanded ? children : null}
      </div>
    </article>
  );
}

export function InspirationPagination({
  label,
  page,
  pageCount,
  onPage,
}: {
  label: string;
  page: number;
  pageCount: number;
  onPage: (page: number) => void;
}) {
  if (pageCount <= 1) return null;
  return (
    <nav className="ig-pagination" aria-label={label}>
      <button
        aria-label="上一页"
        className="ig-icon-button"
        disabled={page === 0}
        type="button"
        onClick={() => onPage(page - 1)}
      >
        <ChevronLeft aria-hidden="true" size={15} />
      </button>
      <span>
        第 {page + 1}/{pageCount} 页
      </span>
      <button
        aria-label="下一页"
        className="ig-icon-button"
        disabled={page >= pageCount - 1}
        type="button"
        onClick={() => onPage(page + 1)}
      >
        <ChevronRight aria-hidden="true" size={15} />
      </button>
    </nav>
  );
}
