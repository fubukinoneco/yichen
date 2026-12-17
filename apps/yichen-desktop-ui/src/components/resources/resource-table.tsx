import {
  type ComponentPropsWithoutRef,
  type CSSProperties,
  type ReactNode,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import "./resource-table.css";

export type ResourceTableColumn = Readonly<{
  id: string;
  label: string;
  width?: number;
  min?: number;
  className?: string;
  title?: string;
  heading?: ReactNode;
}>;

export function resourceTableColumns(
  columns: readonly (readonly [label: string, width: number, min?: number])[],
): ResourceTableColumn[] {
  return columns.map(([label, width, min]) => ({
    id: label,
    label,
    width,
    ...(min === undefined ? {} : { min }),
  }));
}

const minimum = (column: ResourceTableColumn) => column.min ?? 56;
const preferred = (column: ResourceTableColumn) => column.width ?? 104;
type Widths = Readonly<Record<string, number>>;

function readWidths(key: string | undefined): Widths {
  if (!key) return {};
  try {
    const stored: unknown = JSON.parse(window.localStorage.getItem(key) ?? "null");
    if (stored && typeof stored === "object" && !Array.isArray(stored)) {
      return Object.fromEntries(
        Object.entries(stored).filter(([, width]) =>
          typeof width === "number" && Number.isFinite(width) && width > 0,
        ),
      );
    }
  } catch {
    // Width preferences are optional, even when a view already persists them.
  }
  return {};
}

function fitWidths(
  columns: readonly ResourceTableColumn[],
  weights: Widths,
  width: number,
): Widths {
  let remaining = width;
  let flexible = [...columns];
  const result: Record<string, number> = {};
  const weight = (column: ResourceTableColumn) => weights[column.id] ?? preferred(column);
  while (flexible.length > 0) {
    const totalWeight = flexible.reduce((sum, column) => sum + weight(column), 0);
    const scale = remaining / totalWeight;
    const undersized = flexible.filter((column) => weight(column) * scale < minimum(column));
    if (undersized.length === 0) {
      for (const column of flexible) result[column.id] = weight(column) * scale;
      break;
    }
    const constrained = new Set(undersized);
    for (const column of undersized) {
      result[column.id] = minimum(column);
      remaining -= minimum(column);
    }
    flexible = flexible.filter((column) => !constrained.has(column));
  }
  return result;
}

function ColumnResize({
  column,
  neighbor,
  widths,
  last,
  onPreview,
  onCommit,
}: Readonly<{
  column: ResourceTableColumn;
  neighbor: ResourceTableColumn;
  widths: Widths;
  last: boolean;
  onPreview: (widths: Widths | null) => void;
  onCommit: (widths: Widths) => void;
}>) {
  const drag = useRef<{ pointer: number; start: number; widths: Widths } | null>(null);
  const low = minimum(column);
  const high = (current: Widths) => Math.max(low, current[column.id]! + current[neighbor.id]! - minimum(neighbor));
  const width = widths[column.id]!;
  const label = `调整${column.label}列宽`;
  function move(current: Widths, value: number) {
    const adjusted = Math.max(low, Math.min(high(current), value));
    return {
      ...current,
      [column.id]: adjusted,
      [neighbor.id]: current[column.id]! + current[neighbor.id]! - adjusted,
    };
  }
  function pointerWidths(pointer: number, x: number) {
    const start = drag.current;
    return start?.pointer === pointer
      ? move(start.widths, start.widths[column.id]! + (x - start.start) * (last ? -1 : 1))
      : undefined;
  }
  function cancel(pointer: number) {
    if (drag.current?.pointer !== pointer) return;
    drag.current = null;
    onPreview(null);
  }
  return (
    <span
      role="separator"
      className="resource-table__resize"
      data-start={last || undefined}
      data-resizing={drag.current !== null || undefined}
      tabIndex={0}
      title={label}
      aria-label={label}
      aria-orientation="vertical"
      aria-valuemin={low}
      aria-valuemax={Math.round(high(widths))}
      aria-valuenow={Math.round(width)}
      aria-valuetext={`${Math.round(width)} 像素`}
      onPointerDown={(event) => {
        if (!event.isPrimary || event.button !== 0 || drag.current) return;
        event.preventDefault();
        event.currentTarget.focus({ preventScroll: true });
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { pointer: event.pointerId, start: event.clientX, widths };
        onPreview(widths);
      }}
      onPointerMove={(event) => {
        const next = pointerWidths(event.pointerId, event.clientX);
        if (next) onPreview(next);
      }}
      onPointerUp={(event) => {
        const next = pointerWidths(event.pointerId, event.clientX);
        if (!next) return;
        const changed = next[column.id] !== drag.current?.widths[column.id];
        cancel(event.pointerId);
        if (changed) onCommit(next);
      }}
      onPointerCancel={(event) => cancel(event.pointerId)}
      onLostPointerCapture={(event) => cancel(event.pointerId)}
      onKeyDown={(event) => {
        if (drag.current) {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            const { pointer } = drag.current;
            cancel(pointer);
            if (event.currentTarget.hasPointerCapture(pointer))
              event.currentTarget.releasePointerCapture(pointer);
          }
          return;
        }
        const step = event.shiftKey ? 24 : 8;
        const next = event.key === "ArrowLeft" ? width - step
          : event.key === "ArrowRight" ? width + step
          : event.key === "Home" ? low
          : event.key === "End" ? high(widths) : undefined;
        if (next === undefined) return;
        event.preventDefault();
        const adjusted = move(widths, next);
        if (adjusted[column.id] !== width) onCommit(adjusted);
      }}
    />
  );
}

function wheelToPage(viewport: HTMLDivElement, page: HTMLElement, event: WheelEvent) {
  if (!event.cancelable || event.defaultPrevented || event.ctrlKey || event.shiftKey ||
      event.deltaY <= 0 || event.deltaY < Math.abs(event.deltaX)) return;
  // Preserve independent editors or scrollable controls nested inside a cell.
  for (let target = event.target instanceof Element ? event.target : null;
    target && target !== viewport; target = target.parentElement) {
    if (target.scrollHeight > target.clientHeight + 1 &&
        /^(auto|scroll)$/.test(getComputedStyle(target).overflowY)) return;
  }
  const distance = viewport.getBoundingClientRect().top - page.getBoundingClientRect().top - page.clientTop;
  const remaining = page.scrollHeight - page.clientHeight - page.scrollTop;
  if (distance <= 1 || remaining <= 1) return;
  const dy = event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? page.clientHeight : 1);
  const step = Math.min(dy, distance, remaining);
  event.preventDefault();
  page.scrollTop += step;
  const before = viewport.scrollTop;
  viewport.scrollTop += dy - step;
  page.scrollTop += Math.max(0, dy - step - (viewport.scrollTop - before));
}

export function ResourceTable({
  columns,
  viewportClassName,
  label,
  loading,
  pager,
  scrollKey,
  widthPreference,
  children,
  className,
  style,
  ...tableProps
}: ComponentPropsWithoutRef<"table"> & Readonly<{
  columns: readonly ResourceTableColumn[];
  viewportClassName?: string;
  label: string;
  loading?: boolean;
  pager?: ReactNode;
  scrollKey?: string | number;
  widthPreference?: string;
}>) {
  const viewport = useRef<HTMLDivElement>(null);
  const [bounds, setBounds] = useState({ width: 0, height: 0 });
  const [committed, setCommitted] = useState(() => readWidths(widthPreference));
  const [preview, setPreview] = useState<Widths | null>(null);
  const minWidth = columns.reduce((sum, column) => sum + minimum(column), 0);
  const available = Math.max(minWidth, bounds.width || columns.reduce((sum, column) => sum + preferred(column), 0));
  const widths = fitWidths(columns, preview ?? committed, available);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element) return;
    const page = element.closest<HTMLElement>(".resource-table-page");
    const measure = () => {
      const width = element.clientWidth;
      const height = page?.clientHeight ?? 0;
      setBounds((old) => old.width === width && old.height === height ? old : { width, height });
    };
    const wheel = (event: WheelEvent) => {
      if (page) wheelToPage(element, page, event);
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(element);
    if (page) observer?.observe(page);
    element.addEventListener("wheel", wheel, { passive: false });
    return () => {
      observer?.disconnect();
      element.removeEventListener("wheel", wheel);
    };
  }, []);

  useLayoutEffect(() => {
    void scrollKey;
    if (viewport.current) viewport.current.scrollTop = 0;
  }, [scrollKey]);

  function commit(next: Widths) {
    const weights = { ...committed, ...next };
    setCommitted(weights);
    if (!widthPreference) return;
    try {
      window.localStorage.setItem(widthPreference, JSON.stringify(weights));
    } catch {
      // The current view still works if persistence is unavailable.
    }
  }

  return (
    <div className="resource-table-frame" style={bounds.height ? { maxBlockSize: bounds.height } : undefined}>
      <div
        ref={viewport}
        className={`resource-table-viewport${viewportClassName ? ` ${viewportClassName}` : ""}`}
        role="region"
        aria-label={label}
        aria-busy={loading}
        tabIndex={0}
      >
        <table
          {...tableProps}
          className={`resource-table${className ? ` ${className}` : ""}`}
          style={{
            ...style,
            minWidth,
            "--resource-table-first-column": `${widths[columns[0]?.id ?? ""] ?? 0}px`,
            "--resource-table-second-column": `${widths[columns[1]?.id ?? ""] ?? 0}px`,
          } as CSSProperties}
        >
          <colgroup>
            {columns.map(({ id }) => (
              <col key={id} style={{ width: `${100 * widths[id]! / available}%` }} />
            ))}
          </colgroup>
          <thead>
            <tr>
              {columns.map((column, index) => {
                const last = index === columns.length - 1;
                const neighbor = columns[last ? index - 1 : index + 1];
                return (
                  <th
                    key={column.id}
                    scope="col"
                    aria-label={column.label}
                    className={column.className}
                    data-column={column.id}
                    data-resize-edge={neighbor ? (last ? "start" : "end") : undefined}
                    title={column.title}
                  >
                    {column.heading === undefined ? column.label : column.heading}
                    {neighbor && (
                      <ColumnResize
                        column={column}
                        neighbor={neighbor}
                        widths={widths}
                        last={last}
                        onPreview={setPreview}
                        onCommit={commit}
                      />
                    )}
                  </th>
                );
              })}
            </tr>
          </thead>
          {children}
        </table>
      </div>
      {pager}
    </div>
  );
}
