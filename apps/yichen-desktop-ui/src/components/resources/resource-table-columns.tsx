import { ChevronDown, RotateCcw, SlidersHorizontal } from "lucide-react";
import { useState } from "react";
import "./resource-table-columns.css";

export type ResourceColumnDefinition<Id extends string = string> = Readonly<{
  id: Id;
  label: string;
  defaultVisible: boolean;
  legacyIds?: readonly string[];
}>;

export function parseResourceColumns<Id extends string>(
  stored: string | null,
  columns: readonly ResourceColumnDefinition<Id>[],
): readonly Id[] {
  if (stored !== null) {
    try {
      const parsed: unknown = JSON.parse(stored);
      if (
        Array.isArray(parsed) &&
        parsed.every((id) => typeof id === "string")
      ) {
        return columns
          .filter(
            (column) =>
              parsed.includes(column.id) ||
              column.legacyIds?.some((id) => parsed.includes(id)),
          )
          .map((column) => column.id);
      }
    } catch {
      // Invalid preferences do not prevent the resource table from loading.
    }
  }
  return columns
    .filter((column) => column.defaultVisible)
    .map((column) => column.id);
}

function readColumns<Id extends string>(
  key: string,
  columns: readonly ResourceColumnDefinition<Id>[],
) {
  try {
    return parseResourceColumns(
      typeof window === "undefined" ? null : window.localStorage.getItem(key),
      columns,
    );
  } catch {
    return parseResourceColumns(null, columns);
  }
}

export function useResourceColumns<Id extends string>(
  key: string,
  columns: readonly ResourceColumnDefinition<Id>[],
) {
  const [state, setState] = useState(() => ({
    key,
    selected: readColumns(key, columns),
  }));
  const selected =
    state.key === key ? state.selected : readColumns(key, columns);
  function setSelected(ids: readonly Id[]) {
    const next = columns
      .filter((column) => ids.includes(column.id))
      .map((column) => column.id);
    setState({ key, selected: next });
    try {
      window.localStorage.setItem(key, JSON.stringify(next));
    } catch {
      // Session-local choices remain usable when browser storage is unavailable.
    }
  }
  return {
    selected,
    visible: columns.filter((column) => selected.includes(column.id)),
    setSelected,
    reset: () =>
      setSelected(
        columns
          .filter((column) => column.defaultVisible)
          .map((column) => column.id),
      ),
  };
}

export function ResourceColumnPicker<Id extends string>({
  columns,
  selected,
  onChange,
  onReset,
}: Readonly<{
  columns: readonly ResourceColumnDefinition<Id>[];
  selected: readonly Id[];
  onChange: (ids: readonly Id[]) => void;
  onReset: () => void;
}>) {
  return (
    <details
      className="resource-column-picker"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.currentTarget.open = false;
          event.currentTarget.querySelector("summary")?.focus();
        }
      }}
    >
      <summary>
        <SlidersHorizontal size={14} aria-hidden="true" />
        显示字段
        <ChevronDown size={13} aria-hidden="true" />
      </summary>
      <div className="resource-column-picker__options">
        {columns.map((column) => (
          <label key={column.id}>
            <input
              type="checkbox"
              checked={selected.includes(column.id)}
              onChange={(event) => {
                onChange(
                  event.currentTarget.checked
                    ? [...selected, column.id]
                    : selected.filter((id) => id !== column.id),
                );
              }}
            />
            {column.label}
          </label>
        ))}
        <button type="button" onClick={onReset}>
          <RotateCcw size={13} aria-hidden="true" />
          恢复默认
        </button>
      </div>
    </details>
  );
}
