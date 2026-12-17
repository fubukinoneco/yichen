import { ArrowLeft, BookOpen, Copy, FileText } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  contentFields,
  contentTemplateLabel,
  contentTitle,
  contentUncertainty,
  isContentRecord,
  type ContentIndexDefinition,
  type ContentIndexValue,
  type ContentIndexValues,
  type ContentIndexView,
  type ContentSourceDocument,
  type ContentSourceReference,
} from "./resource-content-index-model.js";
import { ResourceContentModal } from "./resource-content-modal.js";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";
import {
  INFORMATION_SOURCES_FIELD,
  LEGACY_WIKI_PAGES_FIELD,
  SourceDocumentText,
} from "./resource-content-source-text.js";
import {
  indexSnapshotLabel,
  isIndexSnapshotReference,
  IndexSnapshotText,
  IndexSourcesFieldValue,
} from "./resource-content-snapshots.js";

const noValues: ContentIndexValues = {};
const noDefinition: ContentIndexDefinition = {
  revision: "",
  templates: [],
  fields: [],
};
const keyLabels = new Map([
  ["name", "名称"],
  ["role", "角色"],
  ["relation", "关系"],
  ["type", "类型"],
  ["value", "内容"],
]);
const attribution = [
  ["kind", "类型"],
  ["author", "作者"],
  ["date", "日期"],
  ["version", "版本"],
  ["url", "出处"],
] as const;

type Reader = Readonly<{
  title: string;
  reference?: string;
  document?: ContentSourceDocument;
  snapshot?: ContentSourceReference | undefined;
  text?: string;
  error?: string;
}>;

function Empty({ children }: { children: ReactNode }) {
  return <span className="resource-content-item__empty">{children}</span>;
}

function DetailValue({
  value,
  readText,
}: {
  value: ContentIndexValue;
  readText?: ((text: string) => void) | undefined;
}) {
  if (value === null) return <Empty>空值 (null)</Empty>;
  if (typeof value === "string") {
    if (value === "") return <Empty>空文本</Empty>;
    if (value === "暂无")
      return <span className="resource-content-item__optional">暂无</span>;
    if (value.length > 260 && readText)
      return (
        <>
          <span>{value.slice(0, 160)}…</span>{" "}
          <button
            type="button"
            className="resource-content-item__inline"
            onClick={() => readText(value)}
          >
            <BookOpen size={14} aria-hidden="true" />
            查看全文
          </button>
        </>
      );
    return <span className="resource-content-item__text">{value}</span>;
  }
  if (Array.isArray(value))
    return value.length === 0 ? (
      <Empty>空列表</Empty>
    ) : (
      <ul className="resource-content-item__values">
        {value.map((element: ContentIndexValue, index) => (
          <li key={index}>
            <DetailValue value={element} readText={readText} />
          </li>
        ))}
      </ul>
    );
  if (isContentRecord(value)) {
    const uncertainty = contentUncertainty(value);
    if (uncertainty)
      return (
        <>
          <span className="resource-content-item__uncertain">待核实</span>
          {uncertainty.note ? (
            <DetailValue value={uncertainty.note} readText={readText} />
          ) : null}
        </>
      );
    const pairs = Object.entries(value);
    return pairs.length === 0 ? (
      <Empty>空记录</Empty>
    ) : (
      <dl className="resource-content-item__pairs">
        {pairs.map(([key, cell]) => (
          <div key={key}>
            <dt>{keyLabels.get(key) ?? key}</dt>
            <dd>
              <DetailValue value={cell} readText={readText} />
            </dd>
          </div>
        ))}
      </dl>
    );
  }
  return String(value);
}

export type ItemLocalFacts = readonly (readonly [
  string,
  string | readonly string[],
])[];

export function ResourceItemLocalFacts({
  facts,
  readText,
}: Readonly<{
  facts: ItemLocalFacts;
  readText?: (label: string, text: string) => void;
}>) {
  const page = useResourceTablePages(facts);
  return (
    <ResourceTable
      className="resource-content-item__table"
      label="本地属性表"
      aria-label="本地属性表"
      columns={resourceTableColumns([["属性", 130, 72], ["值", 320, 104]])}
      scrollKey={page.pageKey}
      pager={page.pager.total > page.pager.limit ? <WorkListPager {...page.pager} label="本地属性表分页" /> : null}
    >
      <tbody>
        {page.rows.map(([label, value]) => (
          <tr key={label}>
            <th scope="row">{label}</th>
            <td>
              {value.length === 0 ? (
                <Empty>未记录</Empty>
              ) : (
                <DetailValue
                  value={value}
                  readText={readText && ((text) => readText(label, text))}
                />
              )}
            </td>
          </tr>
        ))}
      </tbody>
    </ResourceTable>
  );
}

export function PackageSourcePath({
  packageName,
  path,
  label = "本地资料目录",
}: {
  packageName: string;
  path: string;
  label?: string;
}) {
  const [feedback, setFeedback] = useState<{
    path: string;
    copied: boolean;
  } | null>(null);
  async function copyPath() {
    try {
      await window.navigator.clipboard.writeText(path);
      setFeedback({ path, copied: true });
    } catch {
      setFeedback({ path, copied: false });
    }
  }
  return (
    <div className="resource-content-source-path">
      <span>
        {label}（相对于【{packageName}】的凭证所在目录）
      </span>
      <div className="resource-content-source-path__value">
        <code>{path}</code>
        <button
          type="button"
          title="复制相对路径"
          aria-label={`复制${label}相对路径`}
          onClick={() => void copyPath()}
        >
          <Copy size={14} aria-hidden="true" />
        </button>
        {feedback?.path === path && (
          <small role="status">
            {feedback.copied ? "已复制" : "无法自动复制"}
          </small>
        )}
      </div>
    </div>
  );
}

function fieldRows(
  definition: ContentIndexDefinition,
  approved: ContentIndexValues,
  pending?: ContentIndexValues,
) {
  const approvedFields = new Map(
    contentFields(definition, approved).map((field) => [field.id, field]),
  );
  // An omitted classification still determines the applicable schema, but never supplies a pending value.
  const pendingFields = new Map(
    (pending === undefined
      ? []
      : contentFields(definition, { ...approved, ...pending })
    ).map((field) => [field.id, field]),
  );
  const ids = new Set([
    ...approvedFields.keys(),
    ...pendingFields.keys(),
    ...Object.keys(approved),
    ...Object.keys(pending ?? {}),
  ]);
  if (ids.delete(LEGACY_WIKI_PAGES_FIELD)) ids.add(INFORMATION_SOURCES_FIELD);
  return [...ids].map((id) => ({
    id,
    approved: approvedFields.get(id),
    pending: pendingFields.get(id),
    label:
      approvedFields.get(id)?.label ??
      pendingFields.get(id)?.label ??
      (id === INFORMATION_SOURCES_FIELD ? "百科及索引" : id),
  }));
}

export function ResourceContentItemDetails({
  name,
  packageName,
  facts,
  definition: currentDefinition,
  definitionError,
  view,
  packageError,
  openSource,
  onOriginal,
  onClose,
}: Readonly<{
  facts: ItemLocalFacts;
  name: string;
  packageName: string;
  definition: ContentIndexDefinition | null;
  definitionError: string | null;
  view: ContentIndexView | undefined;
  packageError: string | undefined;
  openSource: (reference: string) => Promise<ContentSourceDocument>;
  onOriginal: () => void;
  onClose: () => void;
}>) {
  const definition = currentDefinition ?? noDefinition;
  const approved = view?.published ? view.values : noValues;
  const pending = view?.candidate;
  const approvedRefs = view?.references ?? [];
  const pendingRefs = pending?.references ?? [];
  const fieldsPage = useResourceTablePages(fieldRows(definition, approved, pending?.values));
  const refs = [
    ...approvedRefs
      .filter((ref) => !isIndexSnapshotReference(ref))
      .map((reference) => ({ lane: "已批准", reference })),
    ...pendingRefs
      .filter((ref) => !isIndexSnapshotReference(ref))
      .map((reference) => ({ lane: "待审", reference })),
  ];
  const referencesPage = useResourceTablePages(refs);
  const [reader, setReader] = useState<Reader | null>(null);
  const sequence = useRef(0);
  useEffect(
    () => () => {
      ++sequence.current;
    },
    [],
  );
  function closeReader() {
    ++sequence.current;
    setReader(null);
  }
  async function readSource(reference: ContentSourceReference) {
    const request = ++sequence.current;
    const snapshot = isIndexSnapshotReference(reference)
      ? reference
      : undefined;
    const title = snapshot
      ? indexSnapshotLabel(snapshot) + "快照"
      : reference.kind || "本地资料";
    const relativeRef = reference.relative_ref;
    setReader({ title, reference: relativeRef, snapshot });
    try {
      const document = await openSource(relativeRef);
      if (document.relative_ref !== relativeRef)
        throw new Error("返回的资料引用不匹配");
      if (sequence.current === request) {
        const sourceTitle = document.metadata.title;
        setReader({
          title:
            typeof sourceTitle === "string" && sourceTitle
              ? sourceTitle
              : title,
          reference: relativeRef,
          document,
          snapshot,
        });
      }
    } catch (cause) {
      if (sequence.current === request)
        setReader({
          title,
          reference: relativeRef,
          snapshot,
          error: cause instanceof Error ? cause.message : String(cause),
        });
    }
  }
  function cell(
    values: ContentIndexValues | undefined,
    id: string,
    label: string,
    applies: boolean,
    classification: boolean,
    references: readonly ContentSourceReference[],
  ) {
    if (values === undefined)
      return <Empty>{view === undefined ? "未读取" : "—"}</Empty>;
    if (id === INFORMATION_SOURCES_FIELD) {
      const value = values[id];
      return (
        <IndexSourcesFieldValue
          value={value}
          legacy={values[LEGACY_WIKI_PAGES_FIELD]}
          references={references}
          onRead={(ref) => void readSource(ref)}
          fallback={
            value === undefined ? (
              <Empty>未填写</Empty>
            ) : (
              <DetailValue value={value} />
            )
          }
        />
      );
    }
    if (!Object.hasOwn(values, id))
      return <Empty>{applies ? "未填写" : "不适用"}</Empty>;
    const value = values[id];
    if (value === undefined) return <Empty>未填写</Empty>;
    const labelValue =
      classification && typeof value === "string" && value !== "暂无"
        ? contentTemplateLabel(definition, values) || value
        : value;
    return (
      <DetailValue
        value={labelValue}
        readText={(text) => setReader({ title: label, text })}
      />
    );
  }

  const display = contentTitle(definition, approved, name);
  const close = reader === null ? onClose : closeReader;
  const snapshotLabel = reader?.snapshot
    ? indexSnapshotLabel(reader.snapshot)
    : undefined;
  return (
    <ResourceContentModal
      title={reader?.title ?? display}
      testId="resource-content-item-detail"
      className="resource-content-item"
      onDismiss={close}
    >
      {reader ? (
        <article
          className="resource-content-item__reader"
          aria-label={snapshotLabel ? snapshotLabel + "快照" : "资料正文"}
        >
          <button type="button" onClick={closeReader}>
            <ArrowLeft size={15} aria-hidden="true" />
            返回详情
          </button>
          {reader.reference ? (
            <PackageSourcePath
              packageName={packageName}
              path={reader.reference}
              label={
                snapshotLabel ? `本地${snapshotLabel}引用` : "本地资料引用"
              }
            />
          ) : null}
          {reader.error ? (
            <p role="alert">未能读取这份资料：{reader.error}</p>
          ) : reader.document || reader.text !== undefined ? (
            <>
              {reader.document ? (
                <dl className="resource-content-item__pairs resource-content-item__attribution">
                  {attribution.map(([key, label]) => {
                    const value = reader.document?.metadata[key];
                    return typeof value === "string" && value ? (
                      <div key={key}>
                        <dt>{label}</dt>
                        <dd>{value}</dd>
                      </div>
                    ) : null;
                  })}
                </dl>
              ) : null}
              {reader.document ? (
                reader.snapshot ? (
                  <IndexSnapshotText
                    document={reader.document}
                    reference={reader.snapshot}
                  />
                ) : (
                  <SourceDocumentText
                    text={reader.document.text}
                    url={reader.document.metadata.url}
                    coverage={reader.document.metadata.coverage}
                    scope={reader.document.metadata.scope}
                  />
                )
              ) : (
                <pre>{reader.text}</pre>
              )}
            </>
          ) : (
            <p role="status">正在读取资料…</p>
          )}
        </article>
      ) : (
        <>
          <div className="resource-content-item__overview">
            <div className="resource-content-item__status">
              <span>
                {view
                  ? view.published
                    ? "索引已批准"
                    : "尚无已批准索引"
                  : packageError
                    ? "索引读取失败"
                    : "索引尚未读取"}
              </span>
              {pending ? (
                <span>{pending.stale ? "待审结果已失配" : "有待审结果"}</span>
              ) : null}
            </div>
            <button type="button" onClick={onOriginal}>
              <FileText size={15} aria-hidden="true" />
              原资源详情
            </button>
          </div>
          {definitionError ? <p role="alert">{definitionError}</p> : null}
          {packageError ? (
            <p role="alert">无法读取索引：{packageError}</p>
          ) : null}
          <section aria-label="本地属性">
            <h3>本地属性</h3>
            <ResourceItemLocalFacts
              facts={facts}
              readText={(title, text) => setReader({ title, text })}
            />
          </section>
          <section aria-label="索引字段">
            <h3>索引字段</h3>
            <ResourceTable
              className="resource-content-item__table"
              label="资源索引字段表格"
              aria-label="资源索引字段"
              columns={resourceTableColumns([["字段", 128, 70], ["已批准值", 240, 92], ["待审值", 240, 92]])}
              scrollKey={fieldsPage.pageKey}
              pager={fieldsPage.pager.total > fieldsPage.pager.limit ? <WorkListPager {...fieldsPage.pager} label="索引字段分页" /> : null}
            >
              <tbody>
                {fieldsPage.rows.map(
                  ({ id, label, approved: before, pending: after }) => (
                    <tr key={id}>
                      <th scope="row" title={before?.meaning ?? after?.meaning}>
                        {label}
                        {before && after && before.label !== after.label ? (
                          <small>{after.label}</small>
                        ) : null}
                      </th>
                      <td>
                        {cell(
                          view?.published ? approved : undefined,
                          id,
                          label,
                          Boolean(before),
                          (before ?? after)?.summary === "template",
                          approvedRefs,
                        )}
                      </td>
                      <td>
                        {cell(
                          pending?.values,
                          id,
                          after?.label ?? label,
                          Boolean(after),
                          (after ?? before)?.summary === "template",
                          pendingRefs,
                        )}
                      </td>
                    </tr>
                  ),
                )}
              </tbody>
            </ResourceTable>
          </section>
          <section aria-label="索引资料">
            <h3>
              索引资料 <small>{refs.length} 份引用</small>
            </h3>
            {view?.source_directory ? (
              <PackageSourcePath
                packageName={packageName}
                path={view.source_directory}
              />
            ) : null}
            {refs.length ? (
              <ResourceTable
                className="resource-content-item__table resource-content__references"
                label="索引资料引用表格"
                aria-label="索引资料引用"
                columns={resourceTableColumns([["类型", 98, 60], ["来源", 86, 54], ["本地引用", 252, 96], ["操作", 65, 56]])}
                scrollKey={referencesPage.pageKey}
                pager={referencesPage.pager.total > referencesPage.pager.limit ? <WorkListPager {...referencesPage.pager} label="索引资料引用分页" /> : null}
              >
                <tbody>
                  {referencesPage.rows.map(({ lane, reference }) => (
                    <tr key={JSON.stringify([lane, reference.relative_ref])}>
                      <td>{reference.kind || "资料"}</td>
                      <td>{lane}</td>
                      <td>
                        <code>{reference.relative_ref}</code>
                      </td>
                      <td>
                        <button
                          type="button"
                          title="阅读资料"
                          aria-label={`阅读 ${lane} ${reference.relative_ref}`}
                          onClick={() => void readSource(reference)}
                        >
                          <BookOpen size={15} aria-hidden="true" />
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </ResourceTable>
            ) : (
              <Empty>{view ? "没有本地资料引用" : "资料清单未读取"}</Empty>
            )}
          </section>
        </>
      )}
    </ResourceContentModal>
  );
}
