import {
  Check,
  Eye,
  FileCheck2,
  RefreshCw,
  Search,
  Unplug,
} from "lucide-react";
import { type FormEvent, useId, useMemo, useState } from "react";
import { ResourceWorkspaceDialog } from "../index-workspace/dialog.js";
import {
  useWorkList,
  useWorkPage,
  WorkListPager,
  WorkListSearch,
} from "../index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "../resource-table.js";
import {
  type KnowledgeEntry,
  type KnowledgeEntryScope,
  type KnowledgeEntryTable,
  type KnowledgeSource,
  type KnowledgeSourceKind,
  type KnowledgeSourceTable,
  knowledgeDiagnostic,
  knowledgeSourceKey,
  readKnowledgeEntries,
} from "./port.js";

const sourceNames: Record<KnowledgeSourceKind, string> = {
  local: "本地索引表",
  external: "外部索引表",
};
const sourceFormats = new Map([
  ["webpage", "网页"],
  ["video", "视频"],
  ["audio", "音频"],
  ["music", "音乐"],
  ["image", "图片"],
]);

function formatText(row: KnowledgeSource) {
  return (
    row.label ||
    (row.kind
      ? (sourceFormats.get(row.kind) ?? row.kind.toUpperCase())
      : "未标注")
  );
}

function sourceTerms(row: KnowledgeSource) {
  return [
    row.title,
    row.package_name,
    row.id,
    formatText(row),
    row.learned ? "已学习" : "未学习",
    row.has_standard_material ? "已有标准材料" : null,
    row.supported ? null : "不支持学习",
  ];
}

const sourceDisplayGroup = (row: KnowledgeSource) => row.package_name
  ? JSON.stringify(["package", row.package_name])
  : JSON.stringify(["source", row.id]);

export function KnowledgeSourceList({
  kind,
  table,
  selected,
  onToggle,
}: Readonly<{
  kind: KnowledgeSourceKind;
  table: KnowledgeSourceTable;
  selected: ReadonlySet<string>;
  onToggle: (kind: KnowledgeSourceKind, id: string) => void;
}>) {
  const titleId = useId();
  const { query, changeQuery, rows, pageKey, pager } = useWorkList(
    table.rows,
    sourceTerms,
    20,
    kind === "local" ? sourceDisplayGroup : undefined,
  );
  return (
    <section aria-labelledby={titleId} className="resource-knowledge__section">
      <header className="resource-knowledge__section-header">
        <h2 id={titleId}>{sourceNames[kind]}</h2>
        {table.state === "ready" && (
          <WorkListSearch
            label={`筛选${sourceNames[kind]}`}
            value={query}
            onQuery={changeQuery}
          />
        )}
      </header>
      {table.state === "unavailable" ? (
        <p className="resource-knowledge__empty">
          <Unplug size={15} aria-hidden="true" />
          {knowledgeDiagnostic(
            `${sourceNames[kind]}未接入或暂不可读。`,
            table.reason,
          )}
        </p>
      ) : rows.length === 0 ? (
        <>
          <p className="resource-knowledge__empty">
            {table.rows.length ? "没有匹配的资源项。" : "表中暂无资源项。"}
          </p>
          <WorkListPager {...pager} label={`${sourceNames[kind]}分页`} />
        </>
      ) : (
        <ResourceTable
          label={sourceNames[kind]}
          aria-labelledby={titleId}
          viewportClassName="resource-knowledge__table-scroll"
          className="resource-knowledge__table resource-knowledge__source-table"
          scrollKey={pageKey}
          columns={[
            { id: "select", label: "选择", width: 36, min: 32, heading: null },
            ...resourceTableColumns([["资源项", 300, 104], ["格式", 88, 56], ["学习状态", 102, 82]]),
          ]}
          pager={<WorkListPager {...pager} label={`${sourceNames[kind]}分页`} />}
        >
            <tbody>
              {rows.map((row) => {
                const key = knowledgeSourceKey(kind, row.id);
                const checked = row.supported && selected.has(key);
                return (
                  <tr
                    key={key}
                    data-selected={checked ? "true" : undefined}
                    data-unsupported={row.supported ? undefined : "true"}
                  >
                    <td className="resource-knowledge__check-cell">
                      {row.supported && (
                        <label><input
                          type="checkbox"
                          checked={checked}
                          aria-label={`选择${kind === "local" ? "本地" : "外部"}资源项 ${row.title}`}
                          onChange={() => onToggle(kind, row.id)}
                        /></label>
                      )}
                    </td>
                    <th scope="row">
                      {row.package_name && (
                        <small className="resource-knowledge__package">
                          {row.package_name}
                        </small>
                      )}
                      {row.title}
                      {row.has_standard_material === true ? (
                        <small className="resource-knowledge__material">
                          <FileCheck2 size={13} aria-hidden="true" />{" "}
                          已有标准材料
                        </small>
                      ) : kind === "local" &&
                        row.supported &&
                        row.has_standard_material == null ? (
                        <small className="resource-knowledge__package">
                          标准材料状态未确认
                        </small>
                      ) : null}
                    </th>
                    <td>
                      {formatText(row)}
                      {!row.supported && (
                        <small
                          className="resource-knowledge__unsupported"
                          title={knowledgeDiagnostic(
                            "不支持学习",
                            row.unsupported_reason,
                          )}
                        >
                          不支持学习
                        </small>
                      )}
                    </td>
                    <td>
                      {row.learned ? (
                        <span className="resource-knowledge__learned">
                          <Check size={14} aria-hidden="true" /> 已学习
                        </span>
                      ) : (
                        "未学习"
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
        </ResourceTable>
      )}
    </section>
  );
}

function KnowledgeTags({
  tags,
  label = "标签",
}: Readonly<{ tags: KnowledgeEntry["tags"]; label?: string }>) {
  if (!tags.length)
    return <span className="resource-knowledge__muted">无标签</span>;
  return (
    <ul className="resource-knowledge__tags" aria-label={label}>
      {tags.map((tag, index) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: These are read-only values stored in the entry, including duplicates.
        <li key={`${index}:${tag}`}>{tag}</li>
      ))}
    </ul>
  );
}

const summaryTagFields = [
  ["subject_tags", "学科标签"],
  ["content_tags", "内容标签"],
] as const;
const primaryFieldLabels = new Map<string, string>([
  ...summaryTagFields,
  ["source", "出处"],
  ["change_log", "修改记录"],
]);

function knowledgeFieldValues(
  entry: KnowledgeEntry,
  key: string,
): readonly string[] {
  const fields = entry.custom_fields;
  const value = fields && Object.hasOwn(fields, key) ? fields[key] : undefined;
  return typeof value === "string" ? (value ? [value] : []) : (value ?? []);
}

function EntryTagSummary({ entry }: Readonly<{ entry: KnowledgeEntry }>) {
  const groups = summaryTagFields.flatMap(([key, label]) => {
    const tags = knowledgeFieldValues(entry, key).filter(
      (tag) => tag.trim().length > 0,
    );
    const savedLabel = entry.field_schema_snapshot?.find(
      (field) => field.key === key,
    )?.label;
    return tags.length ? [{ key, label: savedLabel || label, tags }] : [];
  });
  if (!groups.length) return <KnowledgeTags tags={entry.tags} />;
  return (
    <div className="resource-knowledge__tag-groups">
      {groups.map(({ key, label, tags }) => (
        <div key={key}>
          <small>{label}</small>
          <KnowledgeTags tags={tags} label={label} />
        </div>
      ))}
    </div>
  );
}

const entryTitles = { temporary: "临时知识库", formal: "正式知识库" } as const;
type EntryPosition = Readonly<{
  query: string;
  limit: number;
  offset: number;
  history: readonly number[];
}>;

function entryTitle(entry: KnowledgeEntry): string {
  return entry.title || "无标题条目";
}

export function KnowledgeEntries({
  scope,
  table,
  revision,
  onOpen,
}: Readonly<{
  scope: KnowledgeEntryScope;
  table: KnowledgeEntryTable;
  revision: string;
  onOpen: (entry: KnowledgeEntry) => void;
}>) {
  const titleId = useId();
  const title = entryTitles[scope];
  const [search, setSearch] = useState("");
  const [position, setPosition] = useState<EntryPosition>({
    query: "",
    limit: 20,
    offset: 0,
    history: [],
  });
  const [retry, setRetry] = useState(0);
  const { state, total, pending_count } = table;
  // biome-ignore lint/correctness/useExhaustiveDependencies: Reissue the same wire query on source revision or an explicit refresh.
  const request = useMemo(
    () =>
      state === "ready"
        ? {
            scope,
            query: position.query,
            offset: position.offset,
            limit: position.limit,
          }
        : null,
    [scope, position, state, total, pending_count, revision, retry],
  );
  const result = useWorkPage(request, readKnowledgeEntries);
  const data = result?.data;
  const page = data?.state === "ready" ? data : undefined;
  const unavailable = state === "unavailable" || data?.state === "unavailable";
  const reading = request !== null && result === null;
  const previousHistory = page
    ? position.history.filter((offset) => offset === 0 || offset < page.total)
    : [];
  const previous = previousHistory.at(-1);
  const next = page?.next_offset;
  const pager = state === "ready" && (
    <WorkListPager
      label={`${title}分页`}
      unit="条"
      limit={position.limit}
      loading={reading}
      {...(page ? { offset: page.offset, count: page.entries.length, total: page.total } : {})}
      onLimit={(limit) => setPosition({ ...position, limit, offset: 0, history: [] })}
      previous={previous != null ? () => setPosition({
        ...position, offset: previous, history: previousHistory.slice(0, -1),
      }) : undefined}
      next={next != null ? () => setPosition({
        ...position, offset: next, history: [...position.history, position.offset],
      }) : undefined}
    />
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setPosition({ ...position, query: search.trim(), offset: 0, history: [] });
  }

  return (
    <section className="resource-knowledge__section" aria-labelledby={titleId}>
      <header className="resource-knowledge__section-header">
        <h2 id={titleId}>{title}</h2>
        {state === "ready" && (
          <form className="resource-knowledge__search" onSubmit={submit}>
            <WorkListSearch
              label={`搜索${title}`}
              value={search}
              onQuery={setSearch}
              maxLength={2048}
            />
            <button className="resource-knowledge__button" type="submit">
              <Search size={14} aria-hidden="true" /> 搜索
            </button>
          </form>
        )}
      </header>
      {reading && (
        <p className="resource-knowledge__empty" role="status">
          正在读取条目…
        </p>
      )}
      {unavailable ? (
        <p className="resource-knowledge__empty">
          <Unplug size={15} aria-hidden="true" />
          {knowledgeDiagnostic(
            `${title}未接入或暂不可读。`,
            data?.state === "unavailable" ? data.reason : table.reason,
          )}
        </p>
      ) : result?.error ? (
        <p className="resource-knowledge__notice" role="alert" data-error>
          {knowledgeDiagnostic("条目读取失败。", result.error)}
          <button
            className="resource-knowledge__button resource-knowledge__icon-button"
            type="button"
            title="重新读取条目"
            aria-label="重新读取条目"
            onClick={() => setRetry((current) => current + 1)}
          >
            <RefreshCw size={15} aria-hidden="true" />
          </button>
        </p>
      ) : page?.entries.length === 0 ? (
        <p className="resource-knowledge__empty">
          {page.offset > 0
            ? "这一页已无条目。"
            : position.query
              ? `没有匹配“${position.query}”的条目。`
              : "暂无知识条目。"}
        </p>
      ) : page ? (
        <ResourceTable
          label={`${title}条目`}
          viewportClassName="resource-knowledge__table-scroll resource-knowledge__entry-scroll"
          className="resource-knowledge__table resource-knowledge__entry-table"
          columns={resourceTableColumns([["条目", 300, 104], ["标签", 145, 64]])}
          scrollKey={JSON.stringify([position.query, position.offset, position.limit])}
          pager={pager}
        >
            <tbody>
              {page.entries.map((entry) => (
                <tr key={entry.id}>
                  <th scope="row">
                    <button
                      type="button"
                      className="resource-knowledge__preview"
                      onClick={() => onOpen(entry)}
                      aria-label={`查看 ${entryTitle(entry)} 的完整内容`}
                      title="查看完整内容"
                    >
                      <span className="resource-knowledge__preview-summary">
                        <strong>{entryTitle(entry)}</strong>
                        {scope === "temporary" && entry.pending === true && (
                          <small className="resource-knowledge__pending">
                            待内化
                          </small>
                        )}
                        <span className="resource-knowledge__preview-text">
                          {entry.content}
                        </span>
                      </span>
                      <Eye size={15} aria-hidden="true" />
                    </button>
                  </th>
                  <td>
                    <EntryTagSummary entry={entry} />
                  </td>
                </tr>
              ))}
            </tbody>
        </ResourceTable>
      ) : null}
      {!page?.entries.length ? pager : null}
    </section>
  );
}

export function KnowledgeEntryDetails({
  entry,
  onDismiss,
}: Readonly<{ entry: KnowledgeEntry; onDismiss: () => void }>) {
  const definitions = new Map(
    entry.field_schema_snapshot?.map((field) => [field.key, field] as const),
  );
  const savedKeys = new Set([
    ...definitions.keys(),
    ...Object.keys(entry.custom_fields ?? {}),
  ]);
  const fieldKeys = [
    ...[...primaryFieldLabels.keys()].filter((key) => savedKeys.has(key)),
    ...[...savedKeys].filter((key) => !primaryFieldLabels.has(key)),
  ];
  const structuredTags = new Set(
    summaryTagFields.flatMap(([key]) => [...knowledgeFieldValues(entry, key)]),
  );
  const nativeTags = entry.tags.filter((tag) => !structuredTags.has(tag));
  return (
    <ResourceWorkspaceDialog
      title={entryTitle(entry)}
      onDismiss={onDismiss}
      testId="resource-knowledge-entry"
      className="resource-knowledge-entry"
    >
      <div className="resource-knowledge-entry__content">{entry.content}</div>
      {fieldKeys.length > 0 && (
        <section
          className="resource-knowledge-entry__fields"
          aria-label="已记录的自定义字段"
        >
          <h3>自定义字段</h3>
          <dl className="resource-knowledge-entry__meta">
            {fieldKeys.map((key) => {
              const field = definitions.get(key);
              const values = knowledgeFieldValues(entry, key);
              const label = field?.label || primaryFieldLabels.get(key) || key;
              const areTags =
                field?.kind === "tags" ||
                (field === undefined &&
                  summaryTagFields.some(([tagKey]) => tagKey === key));
              return (
                <div key={key}>
                  <dt title={field?.description || undefined}>{label}</dt>
                  <dd>
                    {!values.length ? (
                      "—"
                    ) : areTags ? (
                      <KnowledgeTags tags={values} label={label} />
                    ) : values.length === 1 ? (
                      values[0]
                    ) : (
                      <ul>
                        {values.map((part, index) => (
                          // biome-ignore lint/suspicious/noArrayIndexKey: The read-only field keeps its stored position and duplicates.
                          <li key={index}>{part}</li>
                        ))}
                      </ul>
                    )}
                    {field?.count != null && (
                      <small
                        className="resource-knowledge-entry__field-count"
                        data-shortfall={
                          values.length < field.count || undefined
                        }
                      >
                        实际 {values.length}/{field.count} 项
                      </small>
                    )}
                  </dd>
                </div>
              );
            })}
          </dl>
        </section>
      )}
      <dl className="resource-knowledge-entry__meta">
        {(nativeTags.length > 0 || structuredTags.size === 0) && (
          <div>
            <dt>标签</dt>
            <dd>
              <KnowledgeTags tags={nativeTags} />
            </dd>
          </div>
        )}
        <div>
          <dt>条目 ID</dt>
          <dd>
            <code>{entry.id}</code>
          </dd>
        </div>
        {entry.revision !== undefined && (
          <div>
            <dt>版本</dt>
            <dd>{entry.revision}</dd>
          </div>
        )}
        {entry.pending !== undefined && (
          <div>
            <dt>待内化</dt>
            <dd>{entry.pending ? "是" : "否"}</dd>
          </div>
        )}
      </dl>
    </ResourceWorkspaceDialog>
  );
}
