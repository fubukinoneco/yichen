import {
  ArrowLeft,
  LoaderCircle,
  Plus,
  RefreshCw,
  Sparkles,
  Trash2,
  Workflow,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { effectAttributes } from "../../design/effects.js";
import type {
  ResourceManagerRuntimePort,
  ResourceStage3ClassificationDesignStatus,
  ResourceStage3SliceClassificationCatalog,
  ResourceStage3SliceClassificationDefinition,
  ResourceStage3SlicePipelineNode,
  ResourceStage3SliceToolKind,
} from "../../platform/resource-manager-runtime.js";
import { layoutResourceDag } from "./resource-dag-layout.js";
import "./resource-knowledge-pipeline-page.css";

const NODE_WIDTH = 224;
const NODE_HEIGHT = 132;

const NODE_KIND_LABELS: Readonly<
  Record<ResourceStage3SlicePipelineNode["kind"], string>
> = {
  source_text: "文本来源",
  llm_pattern_recognition: "LLM 识别规律",
  deterministic_slice_tool: "切片工具",
  llm_semantic_metadata: "LLM 语义整理",
  slice_output: "切片结果",
};

const TOOL_KIND_LABELS: Readonly<Record<ResourceStage3SliceToolKind, string>> =
  {
    narrative_hierarchy: "叙事层级切片",
    argument_outline: "论述结构切片",
    instructional_units: "说明单元切片",
  };

function projectEdges(definition: ResourceStage3SliceClassificationDefinition) {
  return definition.edges.map((edge) => ({
    from_node: edge.from_node_id,
    to_node: edge.to_node_id,
  }));
}

function entryNodeIds(definition: ResourceStage3SliceClassificationDefinition) {
  const incoming = new Set(definition.edges.map((edge) => edge.to_node_id));
  return definition.nodes
    .filter((node) => !incoming.has(node.node_id))
    .map((node) => node.node_id);
}

export function ResourceKnowledgePipelinePage({
  runtime,
  onBack,
  embedded = false,
}: Readonly<{
  runtime: ResourceManagerRuntimePort;
  onBack?: () => void;
  embedded?: boolean;
}>) {
  const markerId = `knowledge-pipeline-arrow-${useId().replaceAll(":", "")}`;
  const [catalog, setCatalog] =
    useState<ResourceStage3SliceClassificationCatalog | null>(null);
  const [canvasDefinition, setCanvasDefinition] =
    useState<ResourceStage3SliceClassificationDefinition | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [classificationDescription, setClassificationDescription] =
    useState("");
  const [designStatus, setDesignStatus] =
    useState<ResourceStage3ClassificationDesignStatus | null>(null);
  const [reconciledDesignRequestId, setReconciledDesignRequestId] = useState<
    string | null
  >(null);
  const [creating, setCreating] = useState(false);
  const [deleteConfirmation, setDeleteConfirmation] = useState(false);
  const [busy, setBusy] = useState<"load" | "design_start" | "delete" | null>(
    "load",
  );
  const [canvasBusy, setCanvasBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const [offset, setOffset] = useState({ x: 16, y: 16 });
  const drag = useRef<Readonly<{
    pointerId: number;
    startX: number;
    startY: number;
    originX: number;
    originY: number;
  }> | null>(null);

  const catalogDefinition =
    catalog?.definitions.find(
      (definition) => definition.classification_id === selectedId,
    ) ??
    catalog?.definitions[0] ??
    null;
  const selectedDefinition =
    canvasDefinition?.classification_id === catalogDefinition?.classification_id
      ? canvasDefinition
      : catalogDefinition;
  const selectedNode =
    selectedDefinition?.nodes.find((node) => node.node_id === selectedNodeId) ??
    selectedDefinition?.nodes[0] ??
    null;
  const dagEdges = useMemo(
    () => (selectedDefinition === null ? [] : projectEdges(selectedDefinition)),
    [selectedDefinition],
  );
  const layout = useMemo(
    () =>
      selectedDefinition === null
        ? null
        : layoutResourceDag(
            selectedDefinition.nodes,
            dagEdges,
            entryNodeIds(selectedDefinition),
            {
              nodeWidth: NODE_WIDTH,
              nodeHeight: NODE_HEIGHT,
              columnGap: 72,
              rowGap: 28,
              padding: 32,
            },
          ),
    [dagEdges, selectedDefinition],
  );
  const designRunning = designStatus?.state === "running";

  const loadCatalog = useCallback(
    async (preferredId: string | null): Promise<void> => {
      setBusy("load");
      setError(null);
      try {
        const loaded = await runtime.loadStage3SliceClassificationCatalog();
        setCatalog(loaded);
        setSelectedId((current) => {
          const candidate = preferredId ?? current;
          return loaded.definitions.some(
            (definition) => definition.classification_id === candidate,
          )
            ? candidate
            : (loaded.definitions[0]?.classification_id ?? null);
        });
      } catch {
        setError("数据库切片分类读取失败");
      } finally {
        setBusy(null);
      }
    },
    [runtime],
  );

  useEffect(() => {
    void loadCatalog(null);
  }, [loadCatalog]);

  useEffect(() => {
    if (selectedId === null) {
      setCanvasDefinition(null);
      return;
    }
    let cancelled = false;
    setCanvasBusy(true);
    runtime
      .loadStage3SliceClassificationCanvas(selectedId)
      .then((loaded) => {
        if (!cancelled) setCanvasDefinition(loaded.definition);
      })
      .catch(() => {
        if (!cancelled) setError("当前分类画布读取失败");
      })
      .finally(() => {
        if (!cancelled) setCanvasBusy(false);
      });
    return () => {
      cancelled = true;
    };
  }, [runtime, selectedId]);

  useEffect(() => {
    if (designStatus?.state !== "running") return;
    let cancelled = false;
    let timer: number | null = null;
    const poll = async () => {
      try {
        const next = await runtime.loadStage3SliceClassificationDesignStatus(
          designStatus.request_id,
        );
        if (cancelled) return;
        setDesignStatus(next);
        if (next.state === "running") {
          timer = window.setTimeout(() => void poll(), 1_200);
        }
      } catch {
        if (cancelled) return;
        setError("LLM 设计状态读取失败，正在继续等待");
        timer = window.setTimeout(() => void poll(), 2_400);
      }
    };
    timer = window.setTimeout(() => void poll(), 1_200);
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [designStatus?.request_id, designStatus?.state, runtime]);

  useEffect(() => {
    if (
      designStatus?.state !== "succeeded" ||
      designStatus.classification_id === null ||
      reconciledDesignRequestId === designStatus.request_id
    ) {
      return;
    }
    setReconciledDesignRequestId(designStatus.request_id);
    setClassificationDescription("");
    setCreating(false);
    setSelectedNodeId(null);
    setNotice("数据库切片分类已由 LLM 按官方指南生成");
    void loadCatalog(designStatus.classification_id);
  }, [
    designStatus?.classification_id,
    designStatus?.request_id,
    designStatus?.state,
    loadCatalog,
    reconciledDesignRequestId,
  ]);

  useEffect(() => {
    if (designStatus?.state !== "failed") return;
    setError(designStatus.failure?.message ?? "数据库切片分类生成失败");
  }, [designStatus?.failure?.message, designStatus?.state]);

  async function startDesign(): Promise<void> {
    const description = classificationDescription.trim();
    if (description === "" || busy !== null || designRunning) return;
    setBusy("design_start");
    setError(null);
    setNotice(null);
    setDesignStatus(null);
    try {
      const status = await runtime.startStage3SliceClassificationDesign({
        request_id: `stage3-slice-${Date.now()}`,
        classification_name: description,
        purpose: description,
        requested_at_unix_ms: Date.now(),
      });
      setDesignStatus(status);
    } catch {
      setError("数据库切片分类设计任务启动失败；未创建空白分类");
    } finally {
      setBusy(null);
    }
  }

  async function deleteDefinition(): Promise<void> {
    if (selectedDefinition === null || busy !== null || designRunning) return;
    setBusy("delete");
    setError(null);
    setNotice(null);
    try {
      const result = await runtime.deleteStage3SliceClassification({
        classification_id: selectedDefinition.classification_id,
      });
      if (!result.deleted) {
        setError("数据库切片分类未删除；原分类仍保留");
        return;
      }
      setCanvasDefinition(null);
      setSelectedNodeId(null);
      setDeleteConfirmation(false);
      setNotice("数据库切片分类已删除");
      await loadCatalog(null);
    } catch {
      setError("数据库切片分类删除失败；原分类仍保留");
    } finally {
      setBusy(null);
    }
  }

  return (
    <section
      className="resource-knowledge-pipeline"
      aria-labelledby="resource-knowledge-pipeline-title"
      data-has-canvas={
        layout !== null && selectedDefinition !== null ? "true" : "false"
      }
    >
      <header className="resource-knowledge-pipeline__header">
        <div>
          {embedded || onBack === undefined ? null : (
            <button
              type="button"
              title="返回本地资源"
              aria-label="返回本地资源"
              onClick={onBack}
              {...effectAttributes("press_feedback")}
            >
              <ArrowLeft size={16} aria-hidden="true" />
            </button>
          )}
          <Workflow size={20} aria-hidden="true" />
          <h1 id="resource-knowledge-pipeline-title">数据库切片分类</h1>
        </div>
        <button
          type="button"
          title="刷新数据库切片分类"
          aria-label="刷新数据库切片分类"
          disabled={busy !== null || designRunning}
          onClick={() => void loadCatalog(selectedId)}
          {...effectAttributes("press_feedback")}
        >
          {busy === "load" ? (
            <LoaderCircle
              className="resource-knowledge-pipeline__spin"
              size={16}
            />
          ) : (
            <RefreshCw size={16} aria-hidden="true" />
          )}
        </button>
      </header>

      {error === null ? null : (
        <p
          className="resource-knowledge-pipeline__message is-error"
          role="alert"
        >
          {error}
        </p>
      )}
      {notice === null ? null : (
        <p className="resource-knowledge-pipeline__message" role="status">
          {notice}
        </p>
      )}
      {designStatus === null ? null : (
        <p
          className="resource-knowledge-pipeline__message"
          role={designStatus.state === "failed" ? "alert" : "status"}
        >
          {designStatus.state === "running"
            ? `LLM 正在设计“${designStatus.classification_name}”`
            : designStatus.state === "succeeded"
              ? `“${designStatus.classification_name}”设计完成`
              : `“${designStatus.classification_name}”设计失败`}
        </p>
      )}

      <div className="resource-knowledge-pipeline__body">
        <aside className="resource-knowledge-pipeline__sidebar">
          <div className="resource-knowledge-pipeline__sidebar-heading">
            <div>
              <strong>切片分类</strong>
              <span>{catalog?.definitions.length ?? 0} 项</span>
            </div>
            <div>
              <button
                type="button"
                title="新增分类"
                aria-label="新增分类"
                disabled={busy !== null || designRunning}
                onClick={() => {
                  setCreating(true);
                  setDeleteConfirmation(false);
                }}
                {...effectAttributes("press_feedback")}
              >
                <Plus size={16} aria-hidden="true" />
              </button>
              <button
                type="button"
                title={
                  selectedDefinition?.essential
                    ? "基础分类不可删除"
                    : "删除当前分类"
                }
                aria-label="删除当前分类"
                disabled={
                  busy !== null ||
                  designRunning ||
                  selectedDefinition === null ||
                  selectedDefinition.essential
                }
                onClick={() => {
                  setDeleteConfirmation(true);
                  setCreating(false);
                }}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={16} aria-hidden="true" />
              </button>
            </div>
          </div>

          {catalog === null || catalog.definitions.length === 0 ? (
            <p className="resource-knowledge-pipeline__empty">
              {busy === "load"
                ? "正在读取数据库切片分类"
                : "尚未建立数据库切片分类"}
            </p>
          ) : (
            <label className="resource-knowledge-pipeline__selector">
              <span>当前分类</span>
              <select
                value={selectedDefinition?.classification_id ?? ""}
                disabled={busy !== null || designRunning}
                onChange={(event) => {
                  setSelectedId(event.currentTarget.value);
                  setSelectedNodeId(null);
                  setDeleteConfirmation(false);
                }}
              >
                {catalog.definitions.map((definition) => (
                  <option
                    key={definition.classification_id}
                    value={definition.classification_id}
                  >
                    {definition.display_name}
                  </option>
                ))}
              </select>
            </label>
          )}

          {creating ? (
            <form
              className="resource-knowledge-pipeline__create"
              onSubmit={(event) => {
                event.preventDefault();
                void startDesign();
              }}
            >
              <label>
                <span>分类名称 / 用途</span>
                <input
                  maxLength={128}
                  value={classificationDescription}
                  disabled={busy !== null || designRunning}
                  onChange={(event) =>
                    setClassificationDescription(event.currentTarget.value)
                  }
                />
              </label>
              <div>
                <button
                  type="button"
                  disabled={busy !== null || designRunning}
                  onClick={() => setCreating(false)}
                  {...effectAttributes("press_feedback")}
                >
                  取消
                </button>
                <button
                  type="submit"
                  disabled={
                    busy !== null ||
                    designRunning ||
                    classificationDescription.trim() === ""
                  }
                  {...effectAttributes("press_feedback")}
                >
                  {busy === "design_start" || designRunning ? (
                    <LoaderCircle
                      className="resource-knowledge-pipeline__spin"
                      size={15}
                    />
                  ) : (
                    <Sparkles size={15} aria-hidden="true" />
                  )}
                  {busy === "design_start" || designRunning
                    ? "LLM 正在设计"
                    : "交给 LLM 设计"}
                </button>
              </div>
            </form>
          ) : null}

          {deleteConfirmation && selectedDefinition !== null ? (
            <div
              className="resource-knowledge-pipeline__delete-confirmation"
              role="alert"
            >
              <p>确认删除“{selectedDefinition.display_name}”？</p>
              <div>
                <button
                  type="button"
                  disabled={busy !== null || designRunning}
                  onClick={() => setDeleteConfirmation(false)}
                  {...effectAttributes("press_feedback")}
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={busy !== null || designRunning}
                  onClick={() => void deleteDefinition()}
                  {...effectAttributes("press_feedback")}
                >
                  {busy === "delete" ? (
                    <LoaderCircle
                      className="resource-knowledge-pipeline__spin"
                      size={15}
                    />
                  ) : (
                    <Trash2 size={15} aria-hidden="true" />
                  )}
                  确认删除
                </button>
              </div>
            </div>
          ) : null}

          {selectedDefinition === null ? null : (
            <section className="resource-knowledge-pipeline__summary">
              <h2>{selectedDefinition.display_name}</h2>
              <p>{selectedDefinition.purpose}</p>
              <span>{TOOL_KIND_LABELS[selectedDefinition.tool_kind]}</span>
              <code>{selectedDefinition.classification_id}</code>
            </section>
          )}

          {selectedNode === null ? null : (
            <section className="resource-knowledge-pipeline__node-detail">
              <h2>节点详情</h2>
              <dl>
                <dt>节点</dt>
                <dd>{selectedNode.label}</dd>
                <dt>职责</dt>
                <dd>{NODE_KIND_LABELS[selectedNode.kind]}</dd>
                {selectedNode.instruction === null ? null : (
                  <>
                    <dt>说明</dt>
                    <dd>{selectedNode.instruction}</dd>
                  </>
                )}
                {selectedNode.tool_kind === null ? null : (
                  <>
                    <dt>工具</dt>
                    <dd>{TOOL_KIND_LABELS[selectedNode.tool_kind]}</dd>
                  </>
                )}
              </dl>
            </section>
          )}
        </aside>

        <section
          className="resource-knowledge-pipeline__canvas-shell"
          aria-label="数据库切片分类只读画布"
          data-readonly="true"
        >
          {canvasBusy ? (
            <p className="resource-knowledge-pipeline__canvas-empty">
              正在读取画布
            </p>
          ) : layout === null || selectedDefinition === null ? (
            <p className="resource-knowledge-pipeline__canvas-empty">
              选择或生成分类后显示只读节点
            </p>
          ) : (
            <div
              className="resource-knowledge-pipeline__viewport"
              onWheel={(event) => {
                event.preventDefault();
                setZoom((current) =>
                  Math.min(1.7, Math.max(0.55, current - event.deltaY * 0.001)),
                );
              }}
              onPointerDown={(event) => {
                if (event.button !== 0) return;
                drag.current = {
                  pointerId: event.pointerId,
                  startX: event.clientX,
                  startY: event.clientY,
                  originX: offset.x,
                  originY: offset.y,
                };
                event.currentTarget.setPointerCapture(event.pointerId);
              }}
              onPointerMove={(event) => {
                const current = drag.current;
                if (current === null || current.pointerId !== event.pointerId)
                  return;
                setOffset({
                  x: current.originX + event.clientX - current.startX,
                  y: current.originY + event.clientY - current.startY,
                });
              }}
              onPointerUp={(event) => {
                if (drag.current?.pointerId !== event.pointerId) return;
                drag.current = null;
                if (event.currentTarget.hasPointerCapture(event.pointerId)) {
                  event.currentTarget.releasePointerCapture(event.pointerId);
                }
              }}
              onPointerCancel={() => {
                drag.current = null;
              }}
            >
              <div
                className="resource-knowledge-pipeline__world"
                style={{
                  width: layout.width,
                  height: layout.height,
                  transform: `translate(${offset.x}px, ${offset.y}px) scale(${zoom})`,
                }}
              >
                <svg
                  width={layout.width}
                  height={layout.height}
                  aria-hidden="true"
                >
                  <defs>
                    <marker
                      id={markerId}
                      markerWidth="7"
                      markerHeight="7"
                      refX="6"
                      refY="3.5"
                      orient="auto"
                    >
                      <path d="M 0 0 L 7 3.5 L 0 7 z" />
                    </marker>
                  </defs>
                  {dagEdges.map((edge) => {
                    const from = layout.positions.get(edge.from_node);
                    const to = layout.positions.get(edge.to_node);
                    if (from === undefined || to === undefined) return null;
                    const x1 = from.x + NODE_WIDTH;
                    const y1 = from.y + NODE_HEIGHT / 2;
                    const x2 = to.x;
                    const y2 = to.y + NODE_HEIGHT / 2;
                    const bend = Math.max(18, (x2 - x1) / 2);
                    return (
                      <path
                        key={`${edge.from_node}:${edge.to_node}`}
                        d={`M ${x1} ${y1} C ${x1 + bend} ${y1}, ${x2 - bend} ${y2}, ${x2} ${y2}`}
                        markerEnd={`url(#${markerId})`}
                      />
                    );
                  })}
                </svg>
                {layout.nodes.map(({ node, x, y }) => (
                  <button
                    key={node.node_id}
                    type="button"
                    className="resource-knowledge-pipeline__node"
                    data-node-kind={node.kind}
                    aria-pressed={selectedNode?.node_id === node.node_id}
                    style={{ left: x, top: y }}
                    onPointerDown={(event) => event.stopPropagation()}
                    onClick={() => setSelectedNodeId(node.node_id)}
                    {...effectAttributes("press_feedback")}
                  >
                    <span>{NODE_KIND_LABELS[node.kind]}</span>
                    <strong>{node.label}</strong>
                    <small>
                      {node.tool_kind === null
                        ? NODE_KIND_LABELS[node.kind]
                        : TOOL_KIND_LABELS[node.tool_kind]}
                    </small>
                  </button>
                ))}
              </div>
            </div>
          )}
        </section>
      </div>
    </section>
  );
}
