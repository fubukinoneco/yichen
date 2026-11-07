import {
  ArrowUpDown,
  ChevronDown,
  ChevronRight,
  Filter,
  ListChecks,
  Search,
  X,
} from "lucide-react";
import { type FormEvent, type ReactNode, useState } from "react";

import type {
  CollectionCell,
  CollectionFieldDefinition,
  CollectionFilterOperator,
  CollectionQueryRequest,
  CollectionQueryResult,
  CollectionRow,
  CollectionViewDefinition,
  SafeValue,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  changeCollectionQuery,
  queryNextPage,
  queryTreeChildren,
} from "./collection-state.js";

export type CollectionCapabilities = Readonly<{
  search: boolean;
  filter: boolean;
  sort: boolean;
  multiSelect: boolean;
}>;

export function CollectionViewTool({
  definition,
  query,
  result,
  treePages = {},
  capabilities,
  selectedItemIds,
  onQuery,
  onSelectionChange,
  onSelectAllQuery,
}: Readonly<{
  definition: CollectionViewDefinition;
  query: CollectionQueryRequest;
  result: CollectionQueryResult;
  treePages?: Readonly<Record<string, CollectionQueryResult>>;
  capabilities: CollectionCapabilities;
  selectedItemIds: ReadonlyArray<string>;
  onQuery: (query: CollectionQueryRequest) => void;
  onSelectionChange: (itemIds: ReadonlyArray<string>) => void;
  onSelectAllQuery?: (query: CollectionQueryRequest) => void;
}>) {
  const [searchDraft, setSearchDraft] = useState(query.search ?? "");

  function submitSearch(event: FormEvent) {
    event.preventDefault();
    onQuery(changeCollectionQuery(query, { search: searchDraft }));
  }

  function select(itemId: string) {
    if (!definition.selectable) return;
    const selected = new Set(selectedItemIds);
    if (definition.multi_select && capabilities.multiSelect) {
      selected.has(itemId) ? selected.delete(itemId) : selected.add(itemId);
    } else {
      selected.clear();
      selected.add(itemId);
    }
    onSelectionChange([...selected]);
  }

  const rows =
    definition.kind === "table" ? (
      <CollectionTable
        definition={definition}
        rows={result.page.items}
        selectedItemIds={selectedItemIds}
        onSelect={select}
      />
    ) : definition.kind === "tree" ? (
      <CollectionTree
        definition={definition}
        query={query}
        rows={result.page.items}
        treePages={treePages}
        selectedItemIds={selectedItemIds}
        onQuery={onQuery}
        onSelect={select}
      />
    ) : (
      <CollectionList
        definition={definition}
        rows={result.page.items}
        selectedItemIds={selectedItemIds}
        onSelect={select}
      />
    );

  const nextQuery = queryNextPage(query, result.page.next_cursor);
  return (
    <section className="standard-collection" data-view-kind={definition.kind}>
      <div className="standard-collection__controls">
        {capabilities.search ? (
          <form className="standard-collection__search" onSubmit={submitSearch}>
            <Search aria-hidden="true" size={16} />
            <input
              aria-label="搜索集合"
              value={searchDraft}
              onChange={(event) => setSearchDraft(event.currentTarget.value)}
            />
            <button type="submit" {...effectAttributes("press_feedback")}>
              <Search aria-hidden="true" size={15} />
              搜索
            </button>
          </form>
        ) : null}
        {capabilities.filter || capabilities.sort ? (
          <CollectionQueryControls
            definition={definition}
            query={query}
            filterEnabled={capabilities.filter}
            sortEnabled={capabilities.sort}
            onQuery={onQuery}
          />
        ) : null}
        {definition.multi_select && capabilities.multiSelect ? (
          <div className="standard-collection__selection-tools">
            {onSelectAllQuery === undefined ? null : (
              <button
                type="button"
                title="选择当前筛选结果中的全部项目"
                onClick={() =>
                  onSelectAllQuery({
                    ...query,
                    page: { ...query.page, cursor: null },
                  })
                }
                {...effectAttributes("press_feedback")}
              >
                <ListChecks aria-hidden="true" size={16} />
                全选筛选结果
              </button>
            )}
            <span>{selectedItemIds.length} 项已选</span>
            <button
              aria-label="清除选择"
              type="button"
              title="清除选择"
              onClick={() => onSelectionChange([])}
              {...effectAttributes("press_feedback")}
            >
              <X aria-hidden="true" size={16} />
            </button>
          </div>
        ) : null}
      </div>
      <div className="standard-collection__viewport">{rows}</div>
      {nextQuery === null ? null : (
        <button
          className="standard-collection__more"
          type="button"
          onClick={() => onQuery(nextQuery)}
          {...effectAttributes("press_feedback")}
        >
          加载更多
        </button>
      )}
    </section>
  );
}

function CollectionQueryControls({
  definition,
  query,
  filterEnabled,
  sortEnabled,
  onQuery,
}: Readonly<{
  definition: CollectionViewDefinition;
  query: CollectionQueryRequest;
  filterEnabled: boolean;
  sortEnabled: boolean;
  onQuery: (query: CollectionQueryRequest) => void;
}>) {
  const filterFields = definition.fields.filter((field) => field.filterable);
  const sortFields = definition.fields.filter((field) => field.sortable);
  const [filterFieldId, setFilterFieldId] = useState(
    filterFields[0]?.field_id ?? "",
  );
  const [filterOperator, setFilterOperator] =
    useState<CollectionFilterOperator>(
      filterFields[0]?.value_kind === "text" ? "contains" : "equals",
    );
  const [filterValue, setFilterValue] = useState("");
  const selectedFilterField = filterFields.find(
    (field) => field.field_id === filterFieldId,
  );

  function applyFilter(event: FormEvent) {
    event.preventDefault();
    if (selectedFilterField === undefined) return;
    const value = parseFilterValue(selectedFilterField, filterValue);
    if (value === null) return;
    onQuery(
      changeCollectionQuery(query, {
        filters: [
          ...query.filters.filter(
            (filter) => filter.field_id !== selectedFilterField.field_id,
          ),
          {
            field_id: selectedFilterField.field_id,
            operator: filterOperator,
            values: [value],
          },
        ],
      }),
    );
  }

  return (
    <div className="standard-collection__query-tools">
      {filterEnabled && filterFields.length > 0 ? (
        <form onSubmit={applyFilter}>
          <Filter size={15} aria-hidden="true" />
          <select
            aria-label="筛选字段"
            value={filterFieldId}
            onChange={(event) => {
              const fieldId = event.currentTarget.value;
              setFilterFieldId(fieldId);
              const field = filterFields.find(
                (candidate) => candidate.field_id === fieldId,
              );
              setFilterOperator(
                field?.value_kind === "text" ? "contains" : "equals",
              );
            }}
          >
            {filterFields.map((field) => (
              <option key={field.field_id} value={field.field_id}>
                {field.label}
              </option>
            ))}
          </select>
          <select
            aria-label="筛选条件"
            value={filterOperator}
            onChange={(event) =>
              setFilterOperator(
                event.currentTarget.value as CollectionFilterOperator,
              )
            }
          >
            {filterOperators(selectedFilterField).map((operator) => (
              <option key={operator.value} value={operator.value}>
                {operator.label}
              </option>
            ))}
          </select>
          <input
            aria-label="筛选值"
            value={filterValue}
            onChange={(event) => setFilterValue(event.currentTarget.value)}
          />
          <button type="submit" {...effectAttributes("press_feedback")}>
            应用筛选
          </button>
          <button
            type="button"
            disabled={query.filters.length === 0}
            onClick={() =>
              onQuery(changeCollectionQuery(query, { filters: [] }))
            }
            {...effectAttributes("press_feedback")}
          >
            清除筛选
          </button>
        </form>
      ) : null}
      {sortEnabled && sortFields.length > 0 ? (
        <div className="standard-collection__sort-tools">
          <ArrowUpDown size={15} aria-hidden="true" />
          <select
            aria-label="排序字段"
            value={query.sorts[0]?.field_id ?? ""}
            onChange={(event) => {
              const fieldId = event.currentTarget.value;
              onQuery(
                changeCollectionQuery(query, {
                  sorts:
                    fieldId === ""
                      ? []
                      : [
                          {
                            field_id: fieldId,
                            direction: query.sorts[0]?.direction ?? "ascending",
                          },
                        ],
                }),
              );
            }}
          >
            <option value="">默认顺序</option>
            {sortFields.map((field) => (
              <option key={field.field_id} value={field.field_id}>
                {field.label}
              </option>
            ))}
          </select>
          <select
            aria-label="排序方向"
            disabled={query.sorts.length === 0}
            value={query.sorts[0]?.direction ?? "ascending"}
            onChange={(event) => {
              const current = query.sorts[0];
              if (current === undefined) return;
              onQuery(
                changeCollectionQuery(query, {
                  sorts: [
                    {
                      ...current,
                      direction: event.currentTarget.value as
                        | "ascending"
                        | "descending",
                    },
                  ],
                }),
              );
            }}
          >
            <option value="ascending">升序</option>
            <option value="descending">降序</option>
          </select>
        </div>
      ) : null}
    </div>
  );
}

function parseFilterValue(
  field: CollectionFieldDefinition,
  input: string,
): SafeValue | null {
  const normalized = input.trim();
  if (normalized === "") return null;
  if (field.value_kind === "integer") {
    const value = Number(normalized);
    return Number.isSafeInteger(value) ? value : null;
  }
  if (field.value_kind === "boolean") {
    if (normalized === "true") return true;
    if (normalized === "false") return false;
    return null;
  }
  return normalized;
}

function filterOperators(
  field: CollectionFieldDefinition | undefined,
): ReadonlyArray<Readonly<{ value: CollectionFilterOperator; label: string }>> {
  if (field?.value_kind === "text") {
    return [
      { value: "contains", label: "包含" },
      { value: "equals", label: "等于" },
    ];
  }
  return [
    { value: "equals", label: "等于" },
    { value: "greater_or_equal", label: "大于等于" },
    { value: "less_or_equal", label: "小于等于" },
  ];
}

function CollectionTable({
  definition,
  rows,
  selectedItemIds,
  onSelect,
}: CollectionRowsProps) {
  return (
    <table className="standard-collection__table">
      <thead>
        <tr>
          {definition.fields.map((field) => (
            <th key={field.field_id}>{field.label}</th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.map((row) => (
          <tr
            aria-selected={selectedItemIds.includes(row.item_id)}
            key={row.item_id}
            onClick={() => onSelect(row.item_id)}
          >
            {definition.fields.map((field) => (
              <td key={field.field_id}>
                {displayCell(findCell(row, field.field_id))}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function CollectionList(props: CollectionRowsProps) {
  const primaryField = props.definition.fields.find((field) => field.primary);
  return (
    <ul className="standard-collection__list">
      {props.rows.map((row) => (
        <li key={row.item_id}>
          <button
            aria-pressed={props.selectedItemIds.includes(row.item_id)}
            type="button"
            onClick={() => props.onSelect(row.item_id)}
            {...effectAttributes("press_feedback")}
          >
            {displayCell(findCell(row, primaryField?.field_id ?? ""))}
          </button>
        </li>
      ))}
    </ul>
  );
}

function CollectionTree({
  definition,
  query,
  rows,
  treePages,
  selectedItemIds,
  onQuery,
  onSelect,
}: CollectionRowsProps &
  Readonly<{
    query: CollectionQueryRequest;
    treePages: Readonly<Record<string, CollectionQueryResult>>;
    onQuery: (query: CollectionQueryRequest) => void;
  }>) {
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const primaryField = definition.fields.find((field) => field.primary);

  function toggle(row: CollectionRow) {
    const next = new Set(expanded);
    if (next.has(row.item_id)) {
      next.delete(row.item_id);
    } else {
      next.add(row.item_id);
      if (treePages[row.item_id] === undefined) {
        onQuery(queryTreeChildren(query, row.item_id));
      }
    }
    setExpanded(next);
  }

  function renderRows(
    levelRows: ReadonlyArray<CollectionRow>,
    depth: number,
  ): ReactNode {
    return levelRows.map((row) => {
      const isExpanded = expanded.has(row.item_id);
      const children = treePages[row.item_id];
      return (
        <li key={row.item_id}>
          <div
            className="standard-collection__tree-row"
            style={{ paddingLeft: `${depth * 20}px` }}
          >
            {row.has_children ? (
              <button
                aria-label={isExpanded ? "折叠" : "展开"}
                aria-expanded={isExpanded}
                className="standard-collection__tree-toggle"
                type="button"
                onClick={() => toggle(row)}
                {...effectAttributes("press_feedback")}
              >
                {isExpanded ? (
                  <ChevronDown size={16} />
                ) : (
                  <ChevronRight size={16} />
                )}
              </button>
            ) : (
              <span className="standard-collection__tree-spacer" />
            )}
            <button
              aria-pressed={selectedItemIds.includes(row.item_id)}
              type="button"
              onClick={() => onSelect(row.item_id)}
              {...effectAttributes("press_feedback")}
            >
              {displayCell(findCell(row, primaryField?.field_id ?? ""))}
            </button>
          </div>
          {isExpanded && children !== undefined ? (
            <>
              <ul>{renderRows(children.page.items, depth + 1)}</ul>
              {children.page.next_cursor === null ||
              children.page.next_cursor === undefined ? null : (
                <button
                  className="standard-collection__tree-more"
                  type="button"
                  onClick={() =>
                    onQuery(
                      queryTreeChildren(
                        query,
                        row.item_id,
                        children.page.next_cursor ?? null,
                      ),
                    )
                  }
                  {...effectAttributes("press_feedback")}
                >
                  加载更多
                </button>
              )}
            </>
          ) : null}
        </li>
      );
    });
  }

  return <ul className="standard-collection__tree">{renderRows(rows, 0)}</ul>;
}

type CollectionRowsProps = Readonly<{
  definition: CollectionViewDefinition;
  rows: ReadonlyArray<CollectionRow>;
  selectedItemIds: ReadonlyArray<string>;
  onSelect: (itemId: string) => void;
}>;

function findCell(row: CollectionRow, fieldId: string): CollectionCell | null {
  return row.cells.find((cell) => cell.field_id === fieldId) ?? null;
}

function displayCell(cell: CollectionCell | null): string {
  return displayValue(cell?.value ?? null);
}

function displayValue(value: SafeValue | null): string {
  if (value === null) return "";
  if (typeof value === "boolean") return value ? "是" : "否";
  return String(value);
}
