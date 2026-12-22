import {
  ChevronLeft,
  ChevronRight,
  List,
  RefreshCw,
  Search,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import {
  type FormEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { failureCode } from "../../../platform/resource-index-workspace-runtime.js";
import { ResourceWorkspaceDialog } from "../index-workspace/dialog.js";
import {
  useWorkPage,
  WorkListSearch,
} from "../index-workspace/work-list-controls.js";
import {
  type DatabaseTarget,
  type NamedDatabaseTarget,
  targetArgs,
  targetName,
} from "./database-data.js";
import {
  type PublishedSlice,
  readSliceContent,
  readSliceImage,
  readSlicePage,
  type SliceContentKind,
  type SliceContentPage,
  type SliceContentQuery,
  type SliceImage,
  type SliceImageResult,
  type SliceMethod,
  type SlicePageQuery,
  type SlicePageSize,
  type SlicePublication,
  type SliceUnavailable,
  slicePageSizes,
} from "./database-slices-data.js";

const unavailableCopy = {
  unpublished: "此资源项没有可查看的已发布切片。",
  source_changed: "源文件或资源项已变化，原切片不再可用。",
  unavailable: "当前无法读取已发布切片。",
  publication_changed: "切片发布版本已变化，请重新读取。",
} as const;

type ContentRequest = Readonly<{
  offset: number;
  previous: readonly SliceContentPage[];
}>;

function ImagePosition({ position }: Readonly<{ position: SliceImage }>) {
  const source = position.source_label || position.unit_id;
  const role =
    position.role === "figure"
      ? "材料插图"
      : position.role === "page_facsimile"
        ? "原始页面"
        : position.role;
  return (
    <span className="resource-database-slices__image-position">
      {source ? `${source} · ` : ""}材料块 {position.block}
      {position.block_in_unit !== undefined
        ? `（源内块 ${position.block_in_unit}）`
        : ""}
      {position.text_char_offset !== undefined
        ? ` · 字符偏移 ${position.text_char_offset}`
        : ` · 正文片段偏移 ${position.after_text_parts}`}
      {role ? ` · ${role}` : ""}
      {position.alt ? ` · ${position.alt}` : ""}
    </span>
  );
}

function PublishedImage({
  query,
  index,
  position,
  invalidate,
}: Readonly<{
  query: Omit<SliceContentQuery, "offset">;
  index: number;
  position: SliceImage;
  invalidate: (status: SliceUnavailable) => void;
}>) {
  const { entry_id, resource_id, item_id, method, publication_ref, slice_id } =
    query;
  const request = useMemo(
    () => ({
      entry_id,
      resource_id,
      item_id,
      method,
      publication_ref,
      slice_id,
      image_index: index,
    }),
    [entry_id, resource_id, item_id, method, publication_ref, slice_id, index],
  );
  const [result, setResult] = useState<Readonly<{
    request: typeof request;
    data?: SliceImageResult;
    error?: string;
  }> | null>(null);
  const current = result?.request === request ? result : null;
  useEffect(() => {
    const controller = new AbortController();
    void readSliceImage(request, position, controller.signal).then(
      (data) => {
        if (!controller.signal.aborted) setResult({ request, data });
      },
      (error) => {
        if (!controller.signal.aborted)
          setResult({ request, error: failureCode(error) });
      },
    );
    return () => controller.abort();
  }, [request, position]);
  const data = current?.data;
  const blob = data?.status === "ready" ? data.blob : null;
  const stale =
    data?.status === "source_changed" || data?.status === "publication_changed"
      ? data.status
      : null;
  const [object, setObject] = useState<Readonly<{
    url: string;
    blob: Blob;
  }> | null>(null);
  const [failedUrl, setFailedUrl] = useState<string | null>(null);
  const [enlarged, setEnlarged] = useState(false);
  const url = object?.blob === blob ? object.url : null;

  useEffect(() => {
    if (stale) invalidate(stale);
  }, [stale, invalidate]);
  useEffect(() => {
    if (!blob) return;
    const url = URL.createObjectURL(blob);
    setObject({ url, blob });
    return () => URL.revokeObjectURL(url);
  }, [blob]);

  if (
    current?.error ||
    (url && failedUrl === url) ||
    (data && data.status !== "ready")
  ) {
    return (
      <>
        <ImagePosition position={position} />
        <p className="resource-database__notice" role="alert" data-error>
          {current?.error ? (
            <>
              此图读取失败（<code>{current.error}</code>）。
            </>
          ) : data && data.status !== "ready" ? (
            unavailableCopy[data.status]
          ) : (
            "此图无法解码。"
          )}
        </p>
      </>
    );
  }
  if (!url)
    return (
      <>
        <ImagePosition position={position} />
        <p role="status">正在读取图片…</p>
      </>
    );

  return (
    <figure className="resource-database-slices__figure">
      <div
        className="resource-database-slices__image-viewport"
        data-enlarged={enlarged || undefined}
        tabIndex={enlarged ? 0 : undefined}
      >
        <img
          src={url}
          alt={position.alt || `切片图片 ${index + 1}`}
          decoding="async"
          onError={() => setFailedUrl(url)}
        />
      </div>
      <figcaption>
        <ImagePosition position={position} />
        <button
          type="button"
          className="resource-database__icon-button"
          title={enlarged ? "还原图片" : "放大图片"}
          aria-label={enlarged ? "还原图片" : "放大图片"}
          aria-pressed={enlarged}
          onClick={() => setEnlarged((value) => !value)}
        >
          {enlarged ? (
            <ZoomOut size={15} aria-hidden="true" />
          ) : (
            <ZoomIn size={15} aria-hidden="true" />
          )}
        </button>
      </figcaption>
    </figure>
  );
}

function SliceContent({
  query,
  total,
  invalidate,
}: Readonly<{
  query: Omit<SliceContentQuery, "offset">;
  total?: number;
  invalidate: (status: SliceUnavailable) => void;
}>) {
  const [request, setRequest] = useState<ContentRequest>({
    offset: 0,
    previous: [],
  });
  const [openedImage, setOpenedImage] = useState<number | null>(0);
  const load = useCallback(
    ({ offset, previous }: ContentRequest) =>
      readSliceContent({ ...query, offset }, total ?? previous[0]?.total),
    [query, total],
  );
  const result = useWorkPage(request, load);
  const data = result?.data;
  const stale = data && data.status !== "ready" ? data.status : null;
  useEffect(() => {
    if (stale) invalidate(stale);
  }, [stale, invalidate]);

  const nextPage = data?.status === "ready" ? data : null;
  const pages = stale
    ? []
    : nextPage
      ? [...request.previous, nextPage]
      : request.previous;
  const size = total ?? nextPage?.total ?? request.previous[0]?.total;
  const shown = nextPage
    ? (nextPage.next_offset ?? nextPage.total)
    : stale
      ? 0
      : request.offset;
  const complete = nextPage !== null && nextPage.next_offset === null;
  const isText = query.kind === "text";
  const label = isText ? "正文" : "图像位置";
  const unit = isText ? "字符" : "处";

  return (
    <div className="resource-database-slices__payload">
      <p className="resource-database__minor" role="status">
        {shown && size !== undefined
          ? `已显示 ${shown.toLocaleString()} / ${size.toLocaleString()} ${unit}`
          : null}
        {!result ? `${shown ? " · " : ""}正在读取${label}…` : null}
      </p>
      {stale || result?.error ? (
        <p role="alert" className="resource-database__notice" data-error="true">
          {stale ? (
            unavailableCopy[stale]
          ) : (
            <>
              {label}读取失败（<code>{result?.error}</code>）
            </>
          )}
        </p>
      ) : null}
      {isText ? (
        <div className="resource-database-slices__text">
          {pages
            .map((part) => (part.kind === "text" ? part.text : ""))
            .join("")}
        </div>
      ) : pages.length ? (
        <ol className="resource-database-slices__images">
          {pages
            .flatMap((part) =>
              part.kind === "images"
                ? part.images.map((position, index) => ({
                    position,
                    index: part.offset + index,
                  }))
                : [],
            )
            .map(({ position, index }) => (
              <li key={index}>
                <button
                  type="button"
                  aria-expanded={openedImage === index}
                  onClick={() =>
                    setOpenedImage(openedImage === index ? null : index)
                  }
                >
                  图片 {index + 1}
                </button>
                {openedImage === index ? (
                  <PublishedImage
                    key={index}
                    query={query}
                    index={index}
                    position={position}
                    invalidate={invalidate}
                  />
                ) : (
                  <ImagePosition position={position} />
                )}
              </li>
            ))}
        </ol>
      ) : null}
      {complete && size === 0 ? (
        <p className="resource-database__minor">
          {isText ? "无文字正文" : "无图像位置"}
        </p>
      ) : null}
      {!stale && (!complete || request.previous.length > 0) ? (
        <button
          type="button"
          aria-disabled={!result || complete}
          onClick={() => {
            if (result?.error) setRequest({ ...request });
            else if (nextPage?.next_offset != null)
              setRequest({ offset: nextPage.next_offset, previous: pages });
          }}
        >
          {result?.error ? (
            <RefreshCw size={14} aria-hidden="true" />
          ) : (
            <ChevronRight size={14} aria-hidden="true" />
          )}
          {result?.error
            ? `重试读取${label}`
            : complete
              ? `已到${label}末尾`
              : `继续读取${label}`}
        </button>
      ) : null}
    </div>
  );
}

function SliceDisclosure({
  kind,
  total,
  target,
  sliceId,
  method,
  publicationRef,
  invalidate,
}: Readonly<{
  kind: SliceContentKind;
  total: number;
  target: DatabaseTarget;
  sliceId: string;
  method: string;
  publicationRef: string;
  invalidate: (status: SliceUnavailable) => void;
}>) {
  const [open, setOpen] = useState(false);
  const query = useMemo(
    () => ({
      ...target,
      kind,
      slice_id: sliceId,
      method,
      publication_ref: publicationRef,
    }),
    [target, kind, sliceId, method, publicationRef],
  );
  const unitLabel = kind === "text" ? "字符" : "处";
  const field = kind === "text" ? "正文" : "图像";
  return (
    <details
      className="resource-database-slices__disclosure"
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        {field} · {total.toLocaleString()} {unitLabel}
      </summary>
      {open ? (
        <SliceContent query={query} total={total} invalidate={invalidate} />
      ) : null}
    </details>
  );
}

function SliceField({
  label,
  value,
  kind,
  description,
  count,
  shortfall,
}: Readonly<{
  label: string;
  value: string | readonly string[] | undefined;
  kind?: string | undefined;
  description?: string | undefined;
  count?: number | null | undefined;
  shortfall?:
    | NonNullable<PublishedSlice["attribute_shortfalls"]>[string]
    | undefined;
}>) {
  const values =
    typeof value === "string" ? (value ? [value] : []) : (value ?? []);
  const goal = shortfall?.expected ?? count;
  return (
    <div>
      <dt title={description || undefined}>{label}</dt>
      <dd>
        {!values.length ? (
          "—"
        ) : kind !== "tags" && values.length === 1 ? (
          values[0]
        ) : (
          <ul
            className={
              kind === "tags" ? "resource-database-slices__tags" : undefined
            }
          >
            {values.map((part, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: The pinned field values are read-only and may repeat.
              <li key={index}>{part}</li>
            ))}
          </ul>
        )}
        {goal != null ? (
          <small
            className="resource-database__minor"
            data-shortfall={values.length < goal || undefined}
          >
            实际 {shortfall?.actual ?? values.length}/{goal} 项
            {shortfall ? `：${shortfall.reason}` : ""}
          </small>
        ) : null}
      </dd>
    </div>
  );
}

function SliceFields({
  slice,
  method,
}: Readonly<{ slice: PublishedSlice; method: SliceMethod | undefined }>) {
  const fields = method?.fields ?? [];
  const known = new Set(fields.map(({ key }) => key));
  const range = slice.unit_range;
  const format = (loc: NonNullable<PublishedSlice["unit_range"]>["start"]) =>
    `${loc.source_label || loc.unit_id} · 块 ${loc.block_in_unit}`;
  const position = range
    ? `${format(range.start)} 至 ${format(range.end)}`
    : slice.start_block != null && slice.end_block_exclusive != null
      ? `块 ${slice.start_block} 至 ${slice.end_block_exclusive - 1}`
      : undefined;
  const offsets =
    slice.start_char_offset !== undefined ||
    slice.end_char_offset_exclusive !== undefined
      ? `起始块 ${slice.start_char_offset ?? 0} · 末块 ${slice.end_char_offset_exclusive ?? "末尾"}（不含终点）`
      : undefined;
  return (
    <dl className="resource-database-slices__fields">
      <SliceField label="切片编号" value={slice.slice_id} />
      {slice.hierarchy.length ? (
        <SliceField label="层级" value={slice.hierarchy.join(" › ")} />
      ) : null}
      {position ? <SliceField label="材料位置" value={position} /> : null}
      {offsets ? <SliceField label="字符偏移" value={offsets} /> : null}
      {slice.parts && slice.part ? (
        <SliceField label="分段" value={`${slice.part}/${slice.parts}`} />
      ) : null}
      <SliceField label="摘要" value={slice.summary} />
      <SliceField label="标签" value={slice.tags} kind="tags" />
      {fields.map(({ key, label, kind, description, count }) => (
        <SliceField
          key={key}
          label={label}
          kind={kind}
          description={description}
          count={count}
          value={
            Object.hasOwn(slice.attributes, key)
              ? slice.attributes[key]
              : undefined
          }
          shortfall={slice.attribute_shortfalls?.[key]}
        />
      ))}
      {Object.entries(slice.attributes)
        .filter(([key]) => !known.has(key))
        .map(([key, value]) => (
          <SliceField key={key} label={key} value={value} />
        ))}
    </dl>
  );
}

export type SliceHitFocus = Readonly<{
  method: string;
  slice_id: string;
  publication_ref: string;
}>;
type PagePosition = Readonly<{
  method: string;
  limit: SlicePageSize;
  offset: number;
  search: string;
  publication_ref?: string;
  slice_id?: string;
}>;

export function DatabaseSlicesDialog({
  target,
  binding = null,
  publications = [],
  focus,
  close,
}: Readonly<{
  target: NamedDatabaseTarget;
  binding?: string | null;
  publications?: readonly SlicePublication[];
  focus?: SliceHitFocus;
  close: () => void;
}>) {
  const preferred =
    focus?.method ??
    publications.find(({ method }) => method === binding)?.method ??
    publications[0]?.method ??
    "";
  const [position, setPosition] = useState<PagePosition>(() => ({
    method: preferred,
    limit: 10,
    offset: 0,
    search: "",
    ...(focus
      ? { slice_id: focus.slice_id, publication_ref: focus.publication_ref }
      : {}),
  }));
  const [searchDraft, setSearchDraft] = useState("");
  const [invalidated, setInvalidated] = useState<{
    query: SlicePageQuery;
    status: SliceUnavailable;
  } | null>(null);
  const viewport = useRef<HTMLElement>(null);
  const { entry_id, resource_id, item_id } = target;
  const ids = useMemo(
    () => targetArgs({ entry_id, resource_id, item_id }),
    [entry_id, resource_id, item_id],
  );
  const publication = publications.find(
    ({ method }) => method === position.method,
  );
  const publishedAt = publication?.published_at;
  const focused = focus?.method === position.method;
  const query = useMemo((): SlicePageQuery | null => {
    const { search, ...window } = position;
    return publishedAt === undefined && !focused
      ? null
      : { ...ids, ...window, ...(search ? { query: search } : {}) };
  }, [ids, position, publishedAt, focused]);
  useLayoutEffect(() => {
    if (query && viewport.current) viewport.current.scrollTop = 0;
  }, [query]);

  const result = useWorkPage(query, readSlicePage);
  const invalidate = useCallback(
    (status: SliceUnavailable) => {
      if (query) setInvalidated({ query, status });
    },
    [query],
  );
  const unavailable =
    invalidated && invalidated.query === query
      ? invalidated.status
      : result?.data && result.data.status !== "ready"
        ? result.data.status
        : null;
  const page =
    !unavailable && result?.data?.status === "ready" ? result.data : null;
  const reading = query !== null && result === null;
  const profile = page?.method_profile;
  const methodLabel = (id: string) =>
    (page?.method_profile?.id === id ? page.method_profile.label : undefined) ??
    publications.find(({ method }) => method === id)?.method_label ??
    id;

  function turn(offset: number | null | undefined) {
    if (page && offset != null)
      setPosition({
        ...position,
        offset,
        publication_ref: page.publication_ref,
      });
  }

  function search(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!query) return;
    const publicationRef = page?.publication_ref ?? position.publication_ref;
    setPosition({
      method: position.method,
      limit: position.limit,
      offset: 0,
      search: searchDraft.trim(),
      ...(publicationRef ? { publication_ref: publicationRef } : {}),
    });
  }

  return (
    <ResourceWorkspaceDialog
      title="已发布切片"
      testId="database-slices-dialog"
      className="resource-database-dialog resource-database-slices"
      onDismiss={close}
    >
      <div className="resource-database-slices__toolbar">
        <label>
          内容片段分类
          <select
            aria-label="内容片段分类"
            value={position.method}
            onChange={(event) =>
              setPosition({
                method: event.currentTarget.value,
                limit: position.limit,
                offset: 0,
                search: position.search,
              })
            }
            disabled={!publications.length}
          >
            {!publication ? (
              <option value={position.method} disabled>
                {focused
                  ? methodLabel(position.method)
                  : position.method
                    ? `${methodLabel(position.method)}（不可用）`
                    : "不可用"}
              </option>
            ) : null}
            {publications.map(({ method }) => (
              <option key={method} value={method}>
                {methodLabel(method)}
              </option>
            ))}
          </select>
        </label>
        <form className="resource-database-slices__search" onSubmit={search}>
          <WorkListSearch
            label="搜索切片"
            value={searchDraft}
            onQuery={setSearchDraft}
            maxLength={320}
            disabled={!query}
          />
          <button type="submit" disabled={!query}>
            <Search size={14} aria-hidden="true" /> 搜索
          </button>
        </form>
        {position.slice_id ? (
          <button
            type="button"
            title="查看同一版本的全部切片"
            className="resource-database__icon-button"
            aria-label="查看同一版本的全部切片"
            onClick={() => {
              setSearchDraft("");
              setPosition({
                method: position.method,
                limit: position.limit,
                offset: 0,
                search: "",
                ...(position.publication_ref
                  ? { publication_ref: position.publication_ref }
                  : {}),
              });
            }}
          >
            <List size={15} aria-hidden="true" />
          </button>
        ) : null}
        <label>
          每页
          <select
            aria-label="每页"
            value={position.limit}
            onChange={(event) => {
              const limit = slicePageSizes.find(
                (size) => String(size) === event.currentTarget.value,
              );
              const publicationRef =
                page?.publication_ref ?? position.publication_ref;
              if (limit)
                setPosition({
                  ...position,
                  limit,
                  offset: 0,
                  ...(publicationRef
                    ? { publication_ref: publicationRef }
                    : {}),
                });
            }}
            disabled={!query}
          >
            {slicePageSizes.map((size) => (
              <option key={size} value={size}>
                {size} 条
              </option>
            ))}
          </select>
        </label>
        <nav aria-label="切片分页">
          <button
            className="resource-database__icon-button"
            type="button"
            aria-label="上一页"
            title="上一页"
            aria-disabled={page?.previous_offset == null}
            onClick={() => turn(page?.previous_offset)}
          >
            <ChevronLeft size={16} aria-hidden="true" />
          </button>
          <button
            className="resource-database__icon-button"
            type="button"
            aria-label="下一页"
            title="下一页"
            aria-disabled={page?.next_offset == null}
            onClick={() => turn(page?.next_offset)}
          >
            <ChevronRight size={16} aria-hidden="true" />
          </button>
          <button
            className="resource-database__icon-button"
            type="button"
            aria-label="重新读取切片"
            title="重新读取切片"
            aria-disabled={!preferred || reading}
            onClick={() => {
              if (preferred && !reading)
                setPosition(
                  focused
                    ? { ...position }
                    : {
                        method: publication ? position.method : preferred,
                        limit: position.limit,
                        offset: 0,
                        search: position.search,
                      },
                );
            }}
          >
            <RefreshCw size={15} aria-hidden="true" />
          </button>
        </nav>
        <span
          className="resource-database__counts resource-database-slices__status"
          role="status"
        >
          {reading
            ? "正在读取切片…"
            : page?.slices.length
              ? `第 ${(page.offset + 1).toLocaleString()}–${(page.offset + page.slices.length).toLocaleString()} 条，共 ${page.total.toLocaleString()} 条`
              : ""}
        </span>
      </div>
      <section
        className="resource-database-slices__viewport"
        ref={viewport}
        // biome-ignore lint/a11y/noNoninteractiveTabindex: The viewer must support keyboard scrolling independently of its dialogs.
        tabIndex={0}
        aria-label="切片详情"
        aria-busy={reading}
      >
        <h3 className="resource-database-slices__target">
          {targetName(target)}
        </h3>
        {unavailable || result?.error ? (
          <p
            role="alert"
            className="resource-database__notice"
            data-error="true"
          >
            {unavailable ? (
              unavailable === "publication_changed" && focused ? (
                "检索结果的发布版本已变化，请关闭后重新检索。"
              ) : (
                unavailableCopy[unavailable]
              )
            ) : (
              <>
                切片读取失败（<code>{result?.error}</code>）
              </>
            )}
          </p>
        ) : null}
        {query === null || page?.slices.length === 0 ? (
          <p className="resource-database__empty" role="status">
            {query?.slice_id && page
              ? "检索结果中的切片已不可用。"
              : query?.query && page
                ? `没有匹配“${query.query}”的切片。`
                : publications.length && query === null
                  ? "所选分类的切片已不可用。"
                  : unavailableCopy.unpublished}
          </p>
        ) : null}
        {page?.slices.length ? (
          <ol
            className="resource-database-slices__list"
            aria-label="已发布切片列表"
            start={page.offset + 1}
          >
            {page.slices.map((slice) => (
              <li key={`${page.publication_ref}:${slice.slice_id}`}>
                <h4>{slice.title || "无标题切片"}</h4>
                <SliceFields slice={slice} method={profile} />
                {slice.text_chars ? (
                  <SliceDisclosure
                    target={ids}
                    method={page.method}
                    publicationRef={page.publication_ref}
                    sliceId={slice.slice_id}
                    kind="text"
                    total={slice.text_chars}
                    invalidate={invalidate}
                  />
                ) : (
                  <p className="resource-database__minor">无文字正文</p>
                )}
                {slice.image_count ? (
                  <SliceDisclosure
                    target={ids}
                    method={page.method}
                    publicationRef={page.publication_ref}
                    sliceId={slice.slice_id}
                    kind="images"
                    total={slice.image_count}
                    invalidate={invalidate}
                  />
                ) : (
                  <p className="resource-database__minor">无图像</p>
                )}
              </li>
            ))}
          </ol>
        ) : null}
      </section>
    </ResourceWorkspaceDialog>
  );
}
