import {
  ArrowLeft,
  ChevronRight,
  Database,
  Eye,
  LocateFixed,
  Plus,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import {
  type FormEvent,
  useCallback,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  failureCode,
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
} from "../../../platform/resource-index-workspace-runtime.js";
import { ResourceWorkspaceDialog } from "../index-workspace/dialog.js";
import {
  useWorkList,
  useWorkPage,
  WorkListPager,
  WorkListSearch,
} from "../index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "../resource-table.js";
import {
  type DatabaseTarget,
  databaseReply,
  isNamedDatabaseTarget,
  type NamedDatabaseTarget,
  targetArgs,
  targetKey,
  targetName,
  databaseReadError,
  useDatabaseRead,
} from "./database-data.js";
import { DatabaseSlicesDialog, type SliceHitFocus } from "./database-slices.js";

type Collection = Readonly<{ id: string; name: string; member_count: number }>;
type Member = NamedDatabaseTarget & Readonly<{ available: boolean }>;
type CollectionList = Readonly<{
  collections: readonly Collection[];
  eligible: readonly NamedDatabaseTarget[];
}>;
type CollectionDetail = Readonly<{
  id: string;
  name: string;
  members: readonly Member[];
}>;
type SearchMode = "literal" | "fuzzy";
type SearchHit = NamedDatabaseTarget &
  Readonly<{
    slice_id: string;
    title: string;
    excerpt: string;
    method?: string;
    publication_ref?: string;
  }>;
type SearchReply = Readonly<{
  hits: readonly SearchHit[];
  truncated: boolean;
  unavailable_count: number;
}>;
type SearchPage = SearchReply &
  Readonly<{
    offset: number;
    total: number;
    next_offset: number | null;
    previous_offset: number | null;
  }>;
type SearchPosition = Readonly<{
  query: string;
  mode: SearchMode;
  offset: number;
}>;
type SearchRequest = SearchPosition & Readonly<{ id: string; limit: number }>;

type ResourceNavigation = Readonly<{
  onViewResource?: ((target: DatabaseTarget) => void) | undefined;
}>;
const isCount = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const invalid = () => new IndexWorkspaceError(invalidWorkspaceResponse);

async function readCollections() {
  const data = await databaseReply<CollectionList>("database_collections", {}, [
    "collections",
    "eligible",
  ]);
  if (
    !data.eligible.every(isNamedDatabaseTarget) ||
    !data.collections.every(
      (collection) =>
        isRecord(collection) &&
        typeof collection.id === "string" &&
        typeof collection.name === "string" &&
        isCount(collection.member_count),
    )
  )
    throw invalid();
  return data;
}

async function readCollection(id: string) {
  const data = await databaseReply<CollectionDetail>(
    "database_collection_detail",
    { id },
    ["members"],
  );
  if (
    data.id !== id ||
    typeof data.name !== "string" ||
    !data.members.every(
      (member) =>
        isNamedDatabaseTarget(member) && typeof member.available === "boolean",
    )
  )
    throw invalid();
  return data;
}
const modes = [
  ["literal", "关键词"],
  ["fuzzy", "模糊"],
] as const;
const noMembers: readonly Member[] = [];
const noCollections: readonly Collection[] = [];
const candidateTerms = (row: NamedDatabaseTarget) => [targetName(row)];
const memberTerms = (row: Member) => [
  targetName(row),
  row.available ? "可检索" : "切片暂不可用",
];
const collectionTerms = (row: Collection) => [row.name];

function searchOffset(offset: number, limit: number, total: number): number {
  return offset < total
    ? offset
    : Math.max(0, Math.floor((total - 1) / limit) * limit);
}

async function readCollectionSearch(
  request: SearchRequest,
): Promise<SearchPage> {
  const { offset, limit } = request;
  const page = await databaseReply<SearchPage & Readonly<{ limit: number }>>(
    "database_collection_search_page",
    request,
    ["hits"],
  );
  const end = page.offset + page.hits.length;
  if (
    page.limit !== limit ||
    !isCount(page.total) ||
    !isCount(page.unavailable_count) ||
    page.offset !== searchOffset(offset, limit, page.total) ||
    page.hits.length !== Math.min(limit, page.total - page.offset) ||
    page.truncated !== false ||
    page.next_offset !== (end < page.total ? end : null) ||
    page.previous_offset !==
      (page.offset > 0 ? Math.max(0, page.offset - limit) : null) ||
    !page.hits.every(
      (hit) =>
        isNamedDatabaseTarget(hit) &&
        typeof hit.title === "string" &&
        typeof hit.excerpt === "string" &&
        typeof hit.slice_id === "string" &&
        (hit.method === undefined || typeof hit.method === "string") &&
        (hit.publication_ref === undefined ||
          typeof hit.publication_ref === "string"),
    )
  )
    throw invalid();
  return page;
}

function CreateCollection({
  close,
  created,
}: Readonly<{ close: () => void; created: (id: string) => void }>) {
  const [name, setName] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const pending = useRef(false);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!name.trim() || pending.current) return;
    pending.current = true;
    setSaving(true);
    setError(null);
    try {
      const result = await databaseReply<{ id: string }>(
        "database_collection_create",
        { name: name.trim() },
      );
      if (typeof result.id !== "string" || !result.id) throw invalid();
      created(result.id);
    } catch (cause) {
      setError(failureCode(cause));
      setSaving(false);
    } finally {
      pending.current = false;
    }
  }

  return (
    <ResourceWorkspaceDialog
      title="新建数据库"
      testId="database-create-dialog"
      className="resource-database-dialog"
      onDismiss={close}
      locked={saving}
    >
      <form onSubmit={(event) => void submit(event)}>
        <label className="resource-database-dialog__field">
          数据库名称
          <input
            type="text"
            required
            data-dialog-initial-focus
            value={name}
            disabled={saving}
            onChange={(event) => setName(event.currentTarget.value)}
          />
        </label>
        {error ? (
          <p
            role="alert"
            className="resource-database__notice"
            data-error="true"
          >
            新建数据库未确认（<code>{error}</code>）
          </p>
        ) : null}
        <div className="resource-database-dialog__actions">
          <button type="button" onClick={close} disabled={saving}>
            取消
          </button>
          <button type="submit" disabled={saving || !name.trim()}>
            <Plus size={15} aria-hidden="true" /> 新建
          </button>
        </div>
      </form>
    </ResourceWorkspaceDialog>
  );
}

function AddMembers({
  members,
  close,
  save,
}: Readonly<{
  members: readonly Member[];
  close: () => void;
  save: (targets: readonly NamedDatabaseTarget[]) => Promise<void>;
}>) {
  const {
    data,
    error: readError,
    refresh,
    reading,
  } = useDatabaseRead(readCollections);
  const [selection, setSelection] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const candidates = useMemo(() => {
    const existing = new Set(members.map(targetKey));
    return (
      data?.eligible.filter((item) => !existing.has(targetKey(item))) ?? []
    );
  }, [data, members]);
  const {
    query,
    changeQuery,
    rows: visible,
    pager,
  } = useWorkList(candidates, candidateTerms, 10);
  const selected = candidates.filter((item) => selection.has(targetKey(item)));

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!selected.length || saving) return;
    setSaving(true);
    setError(null);
    try {
      await save(selected);
    } catch (cause) {
      setError(failureCode(cause));
      await refresh();
    } finally {
      setSaving(false);
    }
  }

  return (
    <ResourceWorkspaceDialog
      title="添加已切片资源项"
      testId="database-add-members-dialog"
      className="resource-database-dialog"
      onDismiss={close}
      locked={saving}
    >
      <form onSubmit={(event) => void submit(event)}>
        {data ? (
          <WorkListSearch
            label="筛选可添加资源项"
            value={query}
            onQuery={changeQuery}
            disabled={saving}
          />
        ) : null}
        {readError ? (
          <div
            className="resource-database__notice"
            data-error="true"
            role="status"
          >
            {databaseReadError(readError, "可添加资源项读取失败")}（<code>{readError}</code>）
            <button
              className="resource-database__icon-button"
              type="button"
              disabled={reading || saving}
              aria-label="重新读取可添加资源项"
              title="重新读取可添加资源项"
              onClick={() => void refresh("reconnect")}
            >
              <RefreshCw size={14} aria-hidden="true" />
            </button>
          </div>
        ) : null}
        {!data && !readError ? (
          <p role="status" className="resource-database__empty">
            正在读取可添加资源项…
          </p>
        ) : null}
        {data && visible.length ? (
          <ul
            className="resource-database-dialog__items"
            aria-label="可添加资源项"
          >
            {visible.map((item) => {
              const key = targetKey(item);
              return (
                <li key={key}>
                  <label>
                    <input
                      type="checkbox"
                      checked={selection.has(key)}
                      disabled={saving}
                      onChange={(event) => {
                        const checked = event.currentTarget.checked;
                        setSelection((previous) => {
                          const next = new Set(previous);
                          if (checked) next.add(key);
                          else next.delete(key);
                          return next;
                        });
                      }}
                    />{" "}
                    {targetName(item)}
                  </label>
                </li>
              );
            })}
          </ul>
        ) : data ? (
          <p className="resource-database__empty">
            {candidates.length
              ? "没有匹配的资源项。"
              : "暂无可添加的已切片资源项。"}
          </p>
        ) : null}
        {data ? (
          <WorkListPager {...pager} label="可添加资源项分页" loading={saving} />
        ) : null}
        {error ? (
          <p
            role="alert"
            className="resource-database__notice"
            data-error="true"
          >
            {error ===
            "resource.index_workspace.collection_item_not_indexed" ? (
              "有选中资源项的切片已不可用，请重新选择。"
            ) : (
              <>
                添加未确认（<code>{error}</code>）
              </>
            )}
          </p>
        ) : null}
        <div className="resource-database-dialog__actions">
          <span>已选 {selected.length}</span>
          <button type="button" onClick={close} disabled={saving}>
            取消
          </button>
          <button type="submit" disabled={saving || !selected.length}>
            <Plus size={15} aria-hidden="true" /> 添加
          </button>
        </div>
      </form>
    </ResourceWorkspaceDialog>
  );
}

function CollectionSearch({ id }: Readonly<{ id: string }>) {
  const [query, setQuery] = useState("");
  const [mode, setMode] = useState<SearchMode>("literal");
  const [limit, setLimit] = useState(20);
  const [position, setPosition] = useState<SearchPosition | null>(null);
  const [viewing, setViewing] = useState<{
    hit: SearchHit;
    focus: SliceHitFocus;
  } | null>(null);
  const request = useMemo(
    () => (position ? { id, ...position, limit } : null),
    [id, position, limit],
  );
  const settled = useWorkPage(request, readCollectionSearch);
  const result = settled?.data;
  const running = request !== null && settled === null;
  const error = settled?.error;
  const unavailableCount = result?.unavailable_count ?? 0;
  const modeId = useId();

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const phrase = query.trim();
    if (!phrase || running) return;
    setPosition({ query: phrase, mode, offset: 0 });
  }

  function turn(offset: number | null | undefined) {
    if (offset == null) return;
    setPosition((previous) => previous && { ...previous, offset });
  }

  return (
    <section
      aria-label="检索测试"
      className="resource-database__collection-panel"
    >
      <form className="resource-database__search" onSubmit={submit}>
        <fieldset
          className="resource-database__modes"
          aria-label="检索方式"
          disabled={running}
        >
          {modes.map(([key, label]) => (
            <label key={key}>
              <input
                type="radio"
                name={modeId}
                checked={key === mode}
                onChange={() => setMode(key)}
              />
              <span>{label}</span>
            </label>
          ))}
        </fieldset>
        <WorkListSearch
          label="检索词"
          value={query}
          onQuery={setQuery}
          disabled={running}
        />
        <button type="submit" disabled={!query.trim() || running}>
          <Search size={14} aria-hidden="true" /> 检索
        </button>
      </form>
      {running ? (
        <p role="status" className="resource-database__empty">
          正在检索…
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="resource-database__notice" data-error="true">
          检索失败（<code>{error}</code>）
        </p>
      ) : null}
      {result && position ? (
        <>
          <p role="status" className="resource-database__counts">
            “{position.query}” ·{" "}
            {position.mode === "literal" ? "关键词" : "模糊"} ·
            {result.total > 0
              ? ` ${result.total} 条命中`
              : unavailableCount > 0
                ? " 返回 0 条命中"
                : " 无命中"}
            {unavailableCount > 0
              ? ` · ${unavailableCount} 个库内资源项未能参与检索`
              : null}
          </p>
          {result.hits.length ? (
            <ol
              aria-label="检索结果"
              className="resource-database__hits"
              start={result.offset + 1}
            >
              {result.hits.map((hit) => (
                <li key={`${targetKey(hit)}:${hit.slice_id}`}>
                  <div className="resource-database__hit-heading">
                    <h3>{hit.title || "无标题切片"}</h3>
                    {hit.method && hit.publication_ref ? (
                      <button
                        type="button"
                        className="resource-database__icon-button"
                        aria-label={`查看命中切片 ${hit.title || targetName(hit)}`}
                        title="查看命中切片"
                        onClick={() => {
                          if (hit.method && hit.publication_ref)
                            setViewing({
                              hit,
                              focus: {
                                method: hit.method,
                                publication_ref: hit.publication_ref,
                                slice_id: hit.slice_id,
                              },
                            });
                        }}
                      >
                        <Eye size={15} aria-hidden="true" />
                      </button>
                    ) : null}
                  </div>
                  <p className="resource-database__minor">{targetName(hit)}</p>
                  <p>{hit.excerpt}</p>
                </li>
              ))}
            </ol>
          ) : null}
        </>
      ) : null}
      {position ? (
        <WorkListPager
          label="检索结果分页"
          unit="条"
          limit={limit}
          loading={running}
          {...(result
            ? {
                offset: result.offset,
                count: result.hits.length,
                total: result.total,
              }
            : {})}
          onLimit={(size) => {
            setLimit(size);
            setPosition({ ...position, offset: 0 });
          }}
          previous={
            result?.previous_offset != null
              ? () => turn(result.previous_offset)
              : undefined
          }
          next={
            result?.next_offset != null
              ? () => turn(result.next_offset)
              : undefined
          }
        />
      ) : null}
      {viewing ? (
        <DatabaseSlicesDialog
          target={viewing.hit}
          focus={viewing.focus}
          close={() => setViewing(null)}
        />
      ) : null}
    </section>
  );
}

function CollectionPage({
  id,
  back,
  onViewResource,
}: Readonly<{ id: string; back: () => void }> & ResourceNavigation) {
  const load = useCallback(() => readCollection(id), [id]);
  const { data, error, reading, refresh } = useDatabaseRead(load);
  const [tab, setTab] = useState<"members" | "search">("members");
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [notice, setNotice] = useState<{
    text: string;
    error?: boolean;
  } | null>(null);
  const titleId = useId();
  const {
    query,
    changeQuery,
    rows: visible,
    pager,
    pageKey,
  } = useWorkList(data?.members ?? noMembers, memberTerms, 20, (member) => member.entry_id);

  async function changeMembers(
    action: "add" | "remove",
    items: readonly NamedDatabaseTarget[],
  ) {
    const label = action === "add" ? "添加" : "移除";
    setNotice(null);
    try {
      const result = await databaseReply<{ changed: number }>(
        "database_collection_members",
        { id, action, items: items.map(targetArgs) },
      );
      if (!isCount(result.changed) || result.changed > items.length)
        throw invalid();
      setNotice({
        text: `已${label} ${result.changed} 项${result.changed < items.length ? `，${items.length - result.changed} 项未变更` : ""}。`,
      });
    } finally {
      await refresh();
    }
  }

  async function remove(item: Member) {
    setRemoving(true);
    try {
      await changeMembers("remove", [item]);
    } catch (cause) {
      setNotice({ text: `移除未确认（${failureCode(cause)}）`, error: true });
    } finally {
      setRemoving(false);
    }
  }

  return (
    <section aria-labelledby={titleId}>
      <header className="resource-database__toolbar">
        <button
          type="button"
          className="resource-database__icon-button"
          aria-label="返回数据库页"
          title="返回数据库页"
          onClick={back}
        >
          <ArrowLeft size={16} aria-hidden="true" />
        </button>
        <h2 id={titleId}>{data?.name ?? "数据库"}</h2>
        <button
          type="button"
          className="resource-database__icon-button"
          aria-label="刷新数据库"
          title="刷新数据库"
          disabled={reading || removing}
          onClick={() => void refresh("reconnect")}
        >
          <RefreshCw size={16} aria-hidden="true" />
        </button>
      </header>
      {error ? (
        <p
          role="status"
          className="resource-database__notice"
          data-error="true"
        >
          {databaseReadError(error, "数据库读取失败")}
          {data ? "，下方为上次结果" : null}（
          <code>{error}</code>）
        </p>
      ) : null}
      {!data && !error ? (
        <p role="status" className="resource-database__empty">
          正在读取数据库…
        </p>
      ) : null}
      {data ? (
        <>
          <nav
            className="resource-database__subtabs"
            aria-label={`${data.name}子页面`}
          >
            <button
              type="button"
              aria-current={tab === "members" ? "page" : undefined}
              onClick={() => setTab("members")}
            >
              资源项
            </button>
            <button
              type="button"
              aria-current={tab === "search" ? "page" : undefined}
              onClick={() => setTab("search")}
            >
              <Search size={14} aria-hidden="true" /> 检索测试
            </button>
          </nav>
          {tab === "members" ? (
            <section
              className="resource-database__collection-panel"
              aria-label="数据库资源项"
            >
              <div className="resource-database__actions">
                <WorkListSearch
                  label="筛选库内资源项"
                  value={query}
                  onQuery={changeQuery}
                />
                <button
                  type="button"
                  disabled={removing || Boolean(error)}
                  onClick={() => setAdding(true)}
                >
                  <Plus size={15} aria-hidden="true" /> 添加资源项
                </button>
              </div>
              {notice ? (
                <p
                  role="status"
                  className="resource-database__notice"
                  data-error={notice.error || undefined}
                >
                  {notice.text}
                </p>
              ) : null}
              {visible.length ? (
                  <ResourceTable
                    label="库内资源项表格"
                    viewportClassName="resource-database__scroll"
                    className="resource-database__table resource-database__compact-table"
                    aria-label="库内资源项"
                    scrollKey={pageKey}
                    loading={reading}
                    pager={<WorkListPager {...pager} label="库内资源项分页" />}
                    columns={[
                      ...resourceTableColumns([["资源项", 270, 104], ["切片状态", 126, 72]]),
                      { id: "actions", label: "操作", width: 118, min: 92, className: "resource-database__table-action" },
                    ]}
                  >
                    <tbody>
                      {visible.map((member) => (
                        <tr
                          key={targetKey(member)}
                          data-unsupported={member.available ? undefined : true}
                        >
                          <th scope="row">{targetName(member)}</th>
                          <td>
                            {member.available ? (
                              <span
                                className="resource-database__state"
                                data-status="completed"
                              >
                                可检索
                              </span>
                            ) : (
                              "切片暂不可用"
                            )}
                          </td>
                          <td className="resource-database__table-action">
                            {onViewResource && member.available && (
                              <button
                                className="resource-database__icon-button"
                                type="button"
                                aria-label={`定位 ${targetName(member)}`}
                                title="定位到资源索引表"
                                onClick={() =>
                                  onViewResource(targetArgs(member))
                                }
                              >
                                <LocateFixed size={15} aria-hidden="true" />
                              </button>
                            )}
                            <button
                              className="resource-database__icon-button"
                              type="button"
                              disabled={removing || Boolean(error)}
                              aria-label={`从数据库移除 ${targetName(member)}`}
                              title="从此数据库移除，不删除资源项"
                              onClick={() => void remove(member)}
                            >
                              <X size={15} aria-hidden="true" />
                            </button>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </ResourceTable>
              ) : (
                <>
                  <p className="resource-database__empty">
                    {data.members.length ? "没有匹配的资源项。" : "此数据库暂无资源项。"}
                  </p>
                  <WorkListPager {...pager} label="库内资源项分页" />
                </>
              )}
            </section>
          ) : (
            <CollectionSearch id={id} />
          )}
          {adding ? (
            <AddMembers
              members={data.members}
              close={() => setAdding(false)}
              save={async (items) => {
                await changeMembers("add", items);
                setAdding(false);
              }}
            />
          ) : null}
        </>
      ) : null}
    </section>
  );
}

function CollectionsList({ open }: Readonly<{ open: (id: string) => void }>) {
  const { data, error, reading, refresh } = useDatabaseRead(readCollections);
  const [creating, setCreating] = useState(false);
  const titleId = useId();
  const {
    query,
    changeQuery,
    rows: visible,
    pager,
    pageKey,
  } = useWorkList(data?.collections ?? noCollections, collectionTerms);

  return (
    <section aria-labelledby={titleId}>
      <header className="resource-database__toolbar">
        <h2 id={titleId}>逻辑数据库</h2>
        {data ? (
          <>
            <WorkListSearch
              label="筛选数据库"
              value={query}
              onQuery={changeQuery}
            />
            <button
              type="button"
              disabled={Boolean(error)}
              onClick={() => setCreating(true)}
            >
              <Plus size={15} aria-hidden="true" /> 新建数据库
            </button>
          </>
        ) : null}
        <button
          type="button"
          className="resource-database__icon-button"
          aria-label="刷新数据库列表"
          title="刷新数据库列表"
          disabled={reading}
          onClick={() => void refresh("reconnect")}
        >
          <RefreshCw size={16} aria-hidden="true" />
        </button>
      </header>
      {error ? (
        <p
          role="status"
          className="resource-database__notice"
          data-error="true"
        >
          {databaseReadError(error, "数据库列表读取失败")}
          {data ? "，下方为上次结果" : null}（
          <code>{error}</code>）
        </p>
      ) : null}
      {!data && !error ? (
        <p role="status" className="resource-database__empty">
          正在读取数据库…
        </p>
      ) : null}
      {visible.length ? (
          <ResourceTable
            label="逻辑数据库列表表格"
            viewportClassName="resource-database__scroll"
            className="resource-database__table resource-database__compact-table"
            aria-label="逻辑数据库列表"
            scrollKey={pageKey}
            loading={reading}
            pager={<WorkListPager {...pager} label="逻辑数据库分页" />}
            columns={[
              ...resourceTableColumns([["数据库名称", 280, 108], ["资源项", 104, 60]]),
              { id: "actions", label: "操作", width: 76, min: 58, className: "resource-database__table-action" },
            ]}
          >
            <tbody>
              {visible.map(({ id, name, member_count }) => (
                <tr key={id}>
                  <th scope="row">
                    <Database size={15} aria-hidden="true" /> {name}
                  </th>
                  <td>{member_count}</td>
                  <td className="resource-database__table-action">
                    <button
                      className="resource-database__icon-button"
                      type="button"
                      aria-label={`打开 ${name}`}
                      title={`打开 ${name}`}
                      onClick={() => open(id)}
                    >
                      <ChevronRight size={17} aria-hidden="true" />
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </ResourceTable>
      ) : data ? (
        <>
          <p className="resource-database__empty">
            {data.collections.length ? "没有匹配的数据库。" : "暂无逻辑数据库。"}
          </p>
          <WorkListPager {...pager} label="逻辑数据库分页" />
        </>
      ) : null}
      {creating ? (
        <CreateCollection close={() => setCreating(false)} created={open} />
      ) : null}
    </section>
  );
}

export function DatabaseCollections({ onViewResource }: ResourceNavigation) {
  const [openId, setOpenId] = useState<string | null>(null);
  return openId ? (
    <CollectionPage
      key={openId}
      id={openId}
      onViewResource={onViewResource}
      back={() => setOpenId(null)}
    />
  ) : (
    <CollectionsList open={setOpenId} />
  );
}
