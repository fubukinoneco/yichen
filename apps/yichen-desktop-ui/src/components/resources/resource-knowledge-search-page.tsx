import { Eye, LoaderCircle, Maximize2, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { runtimeErrorText } from "../../core/runtime-error-text.js";
import type {
  ResourceManagerRuntimePort,
  XingshiKnowledgeSearchMode,
  XingshiKnowledgeSearchResult,
  XingshiKnowledgeSearchWeights,
} from "../../platform/resource-manager-runtime.js";
import { ResourceFullTextDialog } from "./resource-full-text-dialog.js";
import type {
  ResourceKnowledgeTarget,
  ResourceKnowledgeViewTarget,
} from "./resource-knowledge-page.js";
import "./resource-knowledge-search-page.css";

export const RESOURCE_KNOWLEDGE_SEARCH_MODES: ReadonlyArray<
  Readonly<{ id: XingshiKnowledgeSearchMode; label: string }>
> = [
  { id: "direct", label: "直接" },
  { id: "semantic", label: "语义" },
  { id: "vector", label: "向量" },
  { id: "hybrid", label: "混合" },
];
const DEFAULT_WEIGHTS: XingshiKnowledgeSearchWeights = {
  direct: 400,
  semantic: 300,
  vector: 300,
};

export function ResourceKnowledgeSearchPage({
  runtime,
  workspaceId,
  initialTarget = null,
  onViewResource,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  workspaceId: string;
  initialTarget?: ResourceKnowledgeTarget | null;
  onViewResource?: (target: ResourceKnowledgeViewTarget) => void;
}>) {
  const [query, setQuery] = useState("");
  const [mode, setMode] = useState<XingshiKnowledgeSearchMode>("hybrid");
  const [weights, setWeights] =
    useState<XingshiKnowledgeSearchWeights>(DEFAULT_WEIGHTS);
  const [limit, setLimit] = useState(20);
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [response, setResponse] = useState<Readonly<{
    result: XingshiKnowledgeSearchResult;
    query: string;
    mode: XingshiKnowledgeSearchMode;
    weights: XingshiKnowledgeSearchWeights | null;
  }> | null>(null);
  const [fullText, setFullText] = useState<Readonly<{
    title: string;
    value: string;
    sourceKey: string;
  }> | null>(null);
  const [viewingId, setViewingId] = useState<number | null>(null);
  const requestRevision = useRef(0);
  const viewRevision = useRef(0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: A source scope change invalidates in-flight requests even without another search.
  useEffect(() => {
    requestRevision.current += 1;
    viewRevision.current += 1;
    setResponse(null);
    setError(null);
    setSearching(false);
    setViewingId(null);
    setFullText(null);
    return () => {
      requestRevision.current += 1;
      viewRevision.current += 1;
    };
  }, [
    runtime,
    workspaceId,
    initialTarget?.resource_id,
    initialTarget?.source_key,
  ]);
  const weightTotal = weights.direct + weights.semantic + weights.vector;

  async function runSearch() {
    if (
      query.trim() === "" ||
      searching ||
      (mode === "hybrid" && weightTotal === 0)
    )
      return;
    const revision = ++requestRevision.current;
    const submitted = {
      query: query.trim(),
      mode,
      weights: mode === "hybrid" ? { ...weights } : null,
    };
    setSearching(true);
    setError(null);
    setResponse(null);
    try {
      const result = await runtime.searchKnowledge({
        workspace_id: workspaceId,
        source_key: initialTarget?.source_key ?? null,
        resource_id: initialTarget?.resource_id ?? null,
        ...submitted,
        limit,
      });
      if (revision === requestRevision.current)
        setResponse({ ...submitted, result });
    } catch (reason) {
      if (revision === requestRevision.current)
        setError(runtimeErrorText(reason, "数据库检索失败"));
    } finally {
      if (revision === requestRevision.current) setSearching(false);
    }
  }

  async function viewResource(
    hit: XingshiKnowledgeSearchResult["hits"][number],
  ) {
    const entry = hit.entry;
    if (
      !onViewResource ||
      entry.source_kind !== "local_item" ||
      entry.resource_id === null ||
      entry.item_id === null
    )
      return;
    const revision = ++viewRevision.current;
    setViewingId(entry.knowledge_id);
    setError(null);
    try {
      const target = await runtime.resolveLogicIndexTarget({
        resource_id: entry.resource_id,
        item_id: entry.item_id,
      });
      if (revision !== viewRevision.current) return;
      if (target.item_id === null)
        throw new Error("资源项已不可用，请刷新后重试");
      onViewResource({
        resource_id: target.resource_id,
        entry_id: target.entry_id,
        item_id: target.item_id,
        display_name: entry.title,
      });
    } catch (reason) {
      if (revision === viewRevision.current)
        setError(runtimeErrorText(reason, "无法定位资源详情"));
    } finally {
      if (revision === viewRevision.current) setViewingId(null);
    }
  }
  const scoreModes: ReadonlyArray<"direct" | "semantic" | "vector"> =
    response?.mode === "hybrid"
      ? ["direct", "semantic", "vector"]
      : response === null
        ? []
        : [response.mode];

  return (
    <section className="knowledge-search" aria-label="数据库检索测试">
      <form
        className="knowledge-search__form"
        onSubmit={(event) => {
          event.preventDefault();
          void runSearch();
        }}
      >
        <div className="knowledge-search__toolbar">
          <input
            aria-label="检索内容"
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
          <fieldset className="knowledge-search__modes" aria-label="检索模式">
            {RESOURCE_KNOWLEDGE_SEARCH_MODES.map((option) => (
              <button
                key={option.id}
                type="button"
                aria-pressed={mode === option.id}
                onClick={() => setMode(option.id)}
              >
                {option.label}
              </button>
            ))}
          </fieldset>
          <label>
            结果数{" "}
            <select
              value={limit}
              onChange={(event) => setLimit(Number(event.target.value))}
            >
              {[10, 20, 50].map((value) => (
                <option key={value} value={value}>
                  {value}
                </option>
              ))}
            </select>
          </label>
          <button
            type="submit"
            disabled={
              searching ||
              query.trim() === "" ||
              (mode === "hybrid" && weightTotal === 0)
            }
          >
            {searching ? (
              <LoaderCircle size={15} aria-hidden="true" />
            ) : (
              <Search size={15} aria-hidden="true" />
            )}
            检索
          </button>
        </div>
        {mode === "hybrid" && (
          <div className="knowledge-search__weights">
            {RESOURCE_KNOWLEDGE_SEARCH_MODES.filter(
              (option) => option.id !== "hybrid",
            ).map((option) => {
              const id = option.id as keyof XingshiKnowledgeSearchWeights;
              return (
                <label key={id}>
                  {option.label}
                  <input
                    type="range"
                    min={0}
                    max={1000}
                    step={50}
                    aria-label={`${option.label}权重`}
                    value={weights[id]}
                    onChange={(event) =>
                      setWeights((current) => ({
                        ...current,
                        [id]: Number(event.target.value),
                      }))
                    }
                  />
                  <output>{weights[id]}</output>
                </label>
              );
            })}
            {weightTotal === 0 && (
              <span role="status">至少保留一项非零权重</span>
            )}
          </div>
        )}
        {initialTarget !== null && (
          <div className="knowledge-search__scope">
            资源范围：{initialTarget.display_name}
          </div>
        )}
      </form>
      {error !== null && (
        <p className="knowledge-search__error" role="alert">
          {error}
        </p>
      )}
      {response !== null && (
        <>
          <div className="knowledge-search__status">
            <strong>{response.result.hits.length} 条命中</strong>
            <span>
              {
                RESOURCE_KNOWLEDGE_SEARCH_MODES.find(
                  (option) => option.id === response.mode,
                )?.label
              }{" "}
              · {response.query}
            </span>
            {response.weights !== null && (
              <span>
                权重 {response.weights.direct} / {response.weights.semantic} /{" "}
                {response.weights.vector}
              </span>
            )}
            <span>
              语义：{response.result.semantic_backend} · 向量：
              {response.result.vector_backend}
            </span>
          </div>
          {response.result.hits.length === 0 ? (
            <p className="knowledge-search__empty">没有匹配的切片</p>
          ) : (
            <div className="knowledge-search__table-scroll">
              <table aria-label="检索结果">
                <thead>
                  <tr>
                    <th>序号</th>
                    <th>资源 / 节点</th>
                    <th>分类 / 标签</th>
                    <th>切片内容</th>
                    <th>总分</th>
                    {scoreModes.map((id) => (
                      <th key={id}>
                        {
                          RESOURCE_KNOWLEDGE_SEARCH_MODES.find(
                            (option) => option.id === id,
                          )?.label
                        }
                        分数
                      </th>
                    ))}
                    <th>查看</th>
                  </tr>
                </thead>
                <tbody>
                  {response.result.hits.map((hit, index) => (
                    <tr key={hit.entry.knowledge_id}>
                      <td>{index + 1}</td>
                      <td>
                        <strong>{hit.entry.title}</strong>
                        <small>
                          {hit.entry.resource_id ?? ""} /{" "}
                          {hit.entry.item_id ?? hit.entry.source_kind}
                        </small>
                        <small>
                          {hit.entry.node_type} · {hit.entry.node_key}
                        </small>
                      </td>
                      <td>
                        <span>{hit.entry.category}</span>
                        <small>{hit.entry.tags.join("、")}</small>
                      </td>
                      <td>
                        <button
                          type="button"
                          className="knowledge-search__excerpt"
                          aria-label={`打开 ${hit.entry.title} 全文`}
                          onClick={() =>
                            setFullText({
                              title: hit.entry.title,
                              value: hit.entry.content_text,
                              sourceKey: `knowledge:${workspaceId}:${hit.entry.knowledge_id}`,
                            })
                          }
                        >
                          {hit.entry.content_text.slice(0, 700)}
                        </button>
                        <button
                          type="button"
                          title="查看切片全文"
                          aria-label="查看切片全文"
                          onClick={() =>
                            setFullText({
                              title: hit.entry.title,
                              value: hit.entry.content_text,
                              sourceKey: `knowledge:${workspaceId}:${hit.entry.knowledge_id}`,
                            })
                          }
                        >
                          <Maximize2 size={14} aria-hidden="true" />
                        </button>
                      </td>
                      <td className="knowledge-search__score">
                        {hit.score.toFixed(4)}
                      </td>
                      {scoreModes.map((id) => (
                        <td className="knowledge-search__score" key={id}>
                          {hit[`${id}_score`].toFixed(4)}
                        </td>
                      ))}
                      <td>
                        <button
                          type="button"
                          title="查看资源详情"
                          aria-label="查看资源详情"
                          disabled={
                            !onViewResource ||
                            hit.entry.source_kind !== "local_item" ||
                            hit.entry.resource_id === null ||
                            hit.entry.item_id === null ||
                            viewingId !== null
                          }
                          onClick={() => void viewResource(hit)}
                        >
                          {viewingId === hit.entry.knowledge_id ? (
                            <LoaderCircle size={15} aria-hidden="true" />
                          ) : (
                            <Eye size={15} aria-hidden="true" />
                          )}
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
      {fullText !== null && (
        <ResourceFullTextDialog
          {...fullText}
          sourceKind="artifact"
          onClose={() => setFullText(null)}
        />
      )}
    </section>
  );
}
