import {
  ArrowLeft,
  MessageSquareText,
  Minus,
  Plus,
  RotateCcw,
  Save,
  Trash2,
  TriangleAlert,
  Workflow,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import type {
  ResourceIndexPipelineCatalog,
  ResourceIndexPipelineDefinition,
  ResourceIndexPipelineNode,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  layoutResourceDag,
  type ResourceDagLayout,
} from "./resource-dag-layout.js";

const NODE_WIDTH = 248;
const NODE_HEIGHT = 148;
const COLUMN_GAP = 92;
const ROW_GAP = 36;
const CANVAS_PADDING = 40;

type PipelineLayout = ResourceDagLayout<ResourceIndexPipelineNode>;

export type ResourcePipelineClassificationDraft = Readonly<{
  classification_id: string;
  display_name: string;
  explanation: string;
}>;

export type ResourcePipelineViewProps = Readonly<{
  catalog: ResourceIndexPipelineCatalog;
  classifications?: readonly ResourcePipelineClassificationDraft[];
  busy?: boolean;
  readOnly?: boolean;
  onDraftChange?: (
    draft: readonly ResourcePipelineClassificationDraft[],
  ) => void;
  onSave?: (
    draft: readonly ResourcePipelineClassificationDraft[],
  ) => void | Promise<void>;
  onOpenPromptSettings?: () => void;
  onBack: () => void;
}>;

const nodeKindLabels = {
  script: "脚本",
  llm: "LLM",
  policy: "校验",
  commit: "写入",
} as const;

const registryDiagnosticLabels: Record<string, string> = {
  "resource.index_pipeline_definition_contract_invalid": "处理流程定义不符合要求",
  "resource.index_pipeline_definition_invalid": "处理流程文件格式无效",
  "resource.index_pipeline_definition_unavailable": "处理流程文件无法读取",
  "resource.index_pipeline_operation_kind_mismatch": "操作类型与节点不匹配",
  "resource.index_pipeline_operation_not_registered": "使用了未注册的操作",
  "resource.index_pipeline_registry_file_limit_exceeded": "发现的处理流程文件过多",
  "resource.index_pipeline_registry_full": "处理流程目录已达到容量上限",
  "resource.index_pipeline_registry_role_unsupported": "暂不支持该处理流程角色",
};

const classificationIdPattern = /^[a-z0-9][a-z0-9._-]{0,127}$/;

export function ResourcePipelineView({
  catalog,
  classifications,
  busy = false,
  readOnly = false,
  onDraftChange,
  onSave,
  onOpenPromptSettings,
  onBack,
}: ResourcePipelineViewProps) {
  const [localDraft, setLocalDraft] = useState<
    readonly ResourcePipelineClassificationDraft[]
  >(() => classifications ?? resourcePipelineClassificationDrafts(catalog));
  const [classificationSelection, setClassificationSelection] = useState(
    localDraft.length === 0 ? -1 : 0,
  );
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [zoom, setZoom] = useState(1);
  const selectedClassification = localDraft[classificationSelection] ?? null;
  const pipeline = latestClassificationPipeline(
    catalog,
    selectedClassification?.classification_id ?? null,
  );
  const layout = useMemo(
    () => (pipeline === undefined ? null : layoutPipeline(pipeline)),
    [pipeline],
  );
  const selectedNode =
    pipeline?.nodes.find((node) => node.node_id === selectedNodeId) ??
    pipeline?.nodes[0] ??
    null;
  const selectedNodePosition =
    selectedNode === null
      ? undefined
      : layout?.positions.get(selectedNode.node_id);
  const validationErrors =
    resourcePipelineClassificationDraftErrors(localDraft);
  const fieldRegistry = useMemo(
    () => collectPipelineFieldRegistry(catalog),
    [catalog],
  );

  useEffect(() => {
    setLocalDraft(
      classifications ?? resourcePipelineClassificationDrafts(catalog),
    );
  }, [catalog, classifications]);

  useEffect(() => {
    if (localDraft.length === 0) {
      setClassificationSelection(-1);
      return;
    }
    if (
      classificationSelection < 0 ||
      classificationSelection >= localDraft.length
    ) {
      setClassificationSelection(0);
    }
  }, [classificationSelection, localDraft.length]);

  function publishDraft(next: readonly ResourcePipelineClassificationDraft[]) {
    setLocalDraft(next);
    onDraftChange?.(next);
  }

  function updateSelected(
    update: (
      current: ResourcePipelineClassificationDraft,
    ) => ResourcePipelineClassificationDraft,
  ) {
    if (selectedClassification === null) return;
    publishDraft(
      localDraft.map((classification, index) =>
        index === classificationSelection
          ? update(classification)
          : classification,
      ),
    );
  }

  function createClassification() {
    if (busy) return;
    const next = [
      ...localDraft,
      createResourcePipelineClassificationDraft(localDraft),
    ];
    publishDraft(next);
    setClassificationSelection(next.length - 1);
    setSelectedNodeId(null);
  }

  function deleteClassification() {
    if (
      busy ||
      selectedClassification === null ||
      classificationSelection < 0
    ) {
      return;
    }
    const next = localDraft.filter(
      (_, index) => index !== classificationSelection,
    );
    publishDraft(next);
    setClassificationSelection(
      next.length === 0
        ? -1
        : Math.min(classificationSelection, next.length - 1),
    );
    setSelectedNodeId(null);
  }

  return (
    <section
      className="system-surface resource-pipeline"
      aria-labelledby="resource-pipeline-title"
    >
      <header className="resource-pipeline__toolbar">
        <button
          type="button"
          title="返回索引设置"
          aria-label="返回索引设置"
          onClick={onBack}
          {...effectAttributes("press_feedback")}
        >
          <ArrowLeft size={17} aria-hidden="true" />
        </button>
        <div className="resource-pipeline__title">
          <Workflow size={19} aria-hidden="true" />
          <h1 id="resource-pipeline-title">分类处理流程</h1>
        </div>
        {readOnly || onOpenPromptSettings === undefined ? null : (
          <button
            type="button"
            className="resource-pipeline__prompt-settings"
            title="打开事实索引提示词设置"
            onClick={onOpenPromptSettings}
            {...effectAttributes("press_feedback")}
          >
            <MessageSquareText size={16} aria-hidden="true" />
            <span>提示词设置</span>
          </button>
        )}
        <fieldset className="resource-pipeline__zoom" aria-label="画布缩放">
          <button
            type="button"
            title="缩小"
            aria-label="缩小"
            disabled={layout === null || zoom <= 0.7}
            onClick={() => setZoom((value) => Math.max(0.7, value - 0.1))}
            {...effectAttributes("press_feedback")}
          >
            <Minus size={16} aria-hidden="true" />
          </button>
          <span>{Math.round(zoom * 100)}%</span>
          <button
            type="button"
            title="放大"
            aria-label="放大"
            disabled={layout === null || zoom >= 1.3}
            onClick={() => setZoom((value) => Math.min(1.3, value + 0.1))}
            {...effectAttributes("press_feedback")}
          >
            <Plus size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            title="恢复缩放"
            aria-label="恢复缩放"
            disabled={layout === null || zoom === 1}
            onClick={() => setZoom(1)}
            {...effectAttributes("press_feedback")}
          >
            <RotateCcw size={16} aria-hidden="true" />
          </button>
        </fieldset>
      </header>

      <div
        className={`resource-pipeline__body${
          catalog.registry_diagnostics.length > 0
            ? " resource-pipeline__body--has-diagnostics"
            : ""
        }`}
      >
        <PipelineRegistryDiagnostics
          diagnostics={catalog.registry_diagnostics}
        />
        <aside className="resource-pipeline__sidebar">
          <div className="resource-pipeline__sidebar-heading">
            <div>
              <strong>分类目录</strong>
              <span>{localDraft.length} 项{readOnly ? " · 历史处理流程，只读" : ""}</span>
            </div>
            <div className="resource-pipeline__classification-actions">
              <button
                type="button"
                title={readOnly ? "历史分类处理流程只读" : "新建分类"}
                aria-label="新建分类"
                disabled={busy || readOnly}
                onClick={createClassification}
                {...effectAttributes("press_feedback")}
              >
                <Plus size={16} aria-hidden="true" />
              </button>
              <button
                type="button"
                title={readOnly ? "历史分类处理流程只读" : "删除当前分类"}
                aria-label="删除当前分类"
                disabled={busy || readOnly || selectedClassification === null}
                onClick={deleteClassification}
                {...effectAttributes("press_feedback")}
              >
                <Trash2 size={16} aria-hidden="true" />
              </button>
              <button
                type="button"
                title={readOnly ? "历史分类处理流程只读" : "保存分类目录"}
                aria-label="保存分类目录"
                disabled={
                  busy || readOnly || onSave === undefined || validationErrors.length > 0
                }
                onClick={() => void onSave?.(localDraft)}
                {...effectAttributes("press_feedback")}
              >
                <Save size={16} aria-hidden="true" />
              </button>
            </div>
          </div>
          {localDraft.length === 0 ? (
            <div className="resource-pipeline__sidebar-empty">
              <p>尚未登记分类。</p>
              {readOnly ? null : <span>新建分类后，可填写标准解释并选择分类处理流程。</span>}
            </div>
          ) : (
            <>
              <label className="resource-pipeline__classification-select">
                <span>当前分类</span>
                <select
                  value={classificationSelection}
                  disabled={busy}
                  onChange={(event) => {
                    setClassificationSelection(
                      Number(event.currentTarget.value),
                    );
                    setSelectedNodeId(null);
                  }}
                >
                  {localDraft.map((classification, index) => (
                    <option
                      key={classification.classification_id}
                      value={index}
                    >
                      {classification.display_name.trim() ||
                        classification.classification_id.trim() ||
                        `未命名分类 ${index + 1}`}
                    </option>
                  ))}
                </select>
              </label>
              {selectedClassification === null ? null : (
                <div className="resource-pipeline__classification-form">
                  <label>
                    <span>分类 ID</span>
                    <input
                      value={selectedClassification.classification_id}
                      maxLength={128}
                      readOnly={readOnly}
                      disabled={busy}
                      onChange={(event) =>
                        updateSelected((current) => ({
                          ...current,
                          classification_id: event.currentTarget.value,
                        }))
                      }
                    />
                  </label>
                  <label>
                    <span>分类名称</span>
                    <input
                      value={selectedClassification.display_name}
                      maxLength={128}
                      readOnly={readOnly}
                      disabled={busy}
                      onChange={(event) =>
                        updateSelected((current) => ({
                          ...current,
                          display_name: event.currentTarget.value,
                        }))
                      }
                    />
                  </label>
                  <label>
                    <span>分类解释</span>
                    <textarea
                      rows={4}
                      value={selectedClassification.explanation}
                      maxLength={2_048}
                      readOnly={readOnly}
                      disabled={busy}
                      onChange={(event) =>
                        updateSelected((current) => ({
                          ...current,
                          explanation: event.currentTarget.value,
                        }))
                      }
                    />
                    {readOnly ? null : <small>该解释会动态引用到各阶段的标准提示词。</small>}
                  </label>
                </div>
              )}
            </>
          )}
          {readOnly || validationErrors.length === 0 ? null : (
            <div className="resource-pipeline__validation" role="alert">
              <strong>请先修正分类目录</strong>
              <ul>
                {validationErrors.map((message) => (
                  <li key={message}>{message}</li>
                ))}
              </ul>
            </div>
          )}
          <section className="resource-pipeline__pipeline-info">
            <h2>处理流程信息</h2>
            {selectedClassification === null ? (
              <p>{readOnly ? "暂无可查看的历史分类处理流程。" : "选择或新建分类后，可在这里查看对应的分类处理流程。"}</p>
            ) : pipeline === undefined ? (
              <p className="resource-pipeline__unbound">
                当前分类还没有设置处理流程。可以保存分类，但暂时不能继续处理。
              </p>
            ) : (
              <>
                <strong>{pipelineDisplayName(pipeline)}</strong>
                <p>{pipelineDescription(pipeline)}</p>
                <dl>
                  <dt>处理流程 ID</dt>
                  <dd>{pipeline.pipeline_id}</dd>
                  <dt>版本</dt>
                  <dd>
                    处理流程 v{pipeline.pipeline_version} · 包 v
                    {pipeline.package_version}
                  </dd>
                </dl>
              </>
            )}
          </section>
          <section
            className="resource-pipeline__field-registry"
            aria-label="字段管理"
          >
            <div className="resource-pipeline__field-registry-heading">
              <h2>字段管理</h2>
              <span>{fieldRegistry.length} 个字段</span>
            </div>
            <p className="resource-pipeline__field-registry-note">
              这里汇总了各分类处理流程的动态字段。要编辑字段，请打开对应的处理流程。
            </p>
            {fieldRegistry.length === 0 ? (
              <p className="resource-pipeline__field-registry-empty">
                当前处理流程目录没有字段定义。
              </p>
            ) : (
              <ul className="resource-pipeline__field-registry-list">
                {fieldRegistry.map((row) => (
                  <li key={row.field_id}>
                    <div className="resource-pipeline__field-registry-value">
                      <strong>{row.display_name}</strong>
                      <span>：{row.explanation}</span>
                    </div>
                    <div className="resource-pipeline__field-registry-meta">
                      <code>{row.field_id}</code>
                      <span>{row.pipelines.join("、")}</span>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </section>
          <section
            className="resource-pipeline__node-detail"
            aria-live="polite"
          >
            <h2>节点详情</h2>
            {selectedNode === null || pipeline === undefined ? (
              <p>选择画布节点后查看节点信息。</p>
            ) : (
              <>
                <div className="resource-pipeline__detail-badges">
                  <span
                    className={`resource-pipeline__detail-kind resource-pipeline__detail-kind--${selectedNode.kind}`}
                  >
                    {nodeKindLabels[selectedNode.kind]}
                  </span>
                  <span
                    className={`resource-pipeline__route resource-pipeline__route--${nodeRouteKind(
                      pipeline,
                      selectedNode,
                    )}`}
                  >
                    {nodeRouteLabel(pipeline, selectedNode)}
                  </span>
                  {selectedNodePosition === undefined ? null : (
                    <span className="resource-pipeline__stage">
                      阶段 {selectedNodePosition.stage}
                    </span>
                  )}
                </div>
                <h3>{nodeTitle(selectedNode)}</h3>
                <p>{nodeDescription(selectedNode)}</p>
                <dl>
                  <dt>执行条件</dt>
                  <dd>{nodeTriggerLabel(pipeline, selectedNode)}</dd>
                  <dt>操作</dt>
                  <dd>{operationLabel(selectedNode.operation)}</dd>
                  <dt>输入</dt>
                  <dd>
                    {selectedNode.input_ports
                      .map((port) => dataKindLabel(port.data_kind))
                      .join("、")}
                  </dd>
                  <dt>输出</dt>
                  <dd>
                    {selectedNode.output_ports
                      .map((port) => dataKindLabel(port.data_kind))
                      .join("、")}
                  </dd>
                  {selectedNode.kind === "llm" ? (
                    <>
                      <dt>输出 token 上限</dt>
                      <dd>
                        {selectedNode.max_output_tokens === null ||
                        selectedNode.max_output_tokens === undefined
                          ? "继承索引方案"
                          : `${selectedNode.max_output_tokens} tokens`}
                      </dd>
                      {readOnly || onOpenPromptSettings === undefined ? null : (
                        <>
                          <dt>提示词</dt>
                          <dd>
                            <button
                              type="button"
                              className="resource-pipeline__detail-action"
                              onClick={onOpenPromptSettings}
                              {...effectAttributes("press_feedback")}
                            >
                              <MessageSquareText size={15} aria-hidden="true" />
                              打开事实索引提示词目录
                            </button>
                          </dd>
                        </>
                      )}
                    </>
                  ) : null}
                  <dt>操作 ID</dt>
                  <dd>
                    <code>{selectedNode.operation}</code>
                  </dd>
                </dl>
              </>
            )}
          </section>
        </aside>
        <div className="resource-pipeline__canvas-scroll">
          {pipeline === undefined || layout === null ? (
            <div className="resource-pipeline__empty-state">
              <p className="resource-pipeline__empty">
                {selectedClassification === null
                  ? readOnly ? "暂无历史分类处理流程" : "新建分类并绑定处理流程后显示画布"
                  : "当前分类尚未绑定处理流程"}
              </p>
            </div>
          ) : (
            <div
              className="resource-pipeline__canvas-space"
              style={{
                width: layout.width * zoom,
                height: layout.height * zoom,
              }}
            >
              <div
                className="resource-pipeline__canvas"
                style={{
                  width: layout.width,
                  height: layout.height,
                  transform: `scale(${zoom})`,
                }}
              >
                <svg
                  className="resource-pipeline__edges"
                  width={layout.width}
                  height={layout.height}
                  aria-hidden="true"
                >
                  {pipeline.edges.map((edge) => {
                    const from = layout.positions.get(edge.from_node);
                    const to = layout.positions.get(edge.to_node);
                    if (from === undefined || to === undefined) return null;
                    const x1 = from.x + NODE_WIDTH;
                    const y1 = from.y + NODE_HEIGHT / 2;
                    const x2 = to.x;
                    const y2 = to.y + NODE_HEIGHT / 2;
                    const bend = Math.max(30, (x2 - x1) / 2);
                    return (
                      <path
                        key={`${edge.from_node}:${edge.from_port}:${edge.to_node}:${edge.to_port}`}
                        d={`M ${x1} ${y1} C ${x1 + bend} ${y1}, ${x2 - bend} ${y2}, ${x2} ${y2}`}
                      />
                    );
                  })}
                </svg>
                {layout.nodes.map(({ node, stage, x, y }) => (
                  <button
                    key={node.node_id}
                    type="button"
                    className={`resource-pipeline__node resource-pipeline__node--${node.kind}`}
                    style={{ left: x, top: y }}
                    aria-pressed={selectedNode?.node_id === node.node_id}
                    onClick={() => setSelectedNodeId(node.node_id)}
                    {...effectAttributes("press_feedback")}
                  >
                    <span className="resource-pipeline__node-badges">
                      <span className="resource-pipeline__node-kind">
                        {nodeKindLabels[node.kind]}
                      </span>
                      <span
                        className={`resource-pipeline__route resource-pipeline__route--${nodeRouteKind(
                          pipeline,
                          node,
                        )}`}
                      >
                        {nodeRouteLabel(pipeline, node)}
                      </span>
                      <span className="resource-pipeline__stage">
                        阶段 {stage}
                      </span>
                    </span>
                    <strong>{nodeTitle(node)}</strong>
                    <small>{operationLabel(node.operation)}</small>
                    <span className="resource-pipeline__node-trigger">
                      {nodeTriggerLabel(pipeline, node)}
                    </span>
                  </button>
                ))}
              </div>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}

export function resourcePipelineClassificationDrafts(
  catalog: ResourceIndexPipelineCatalog,
): ResourcePipelineClassificationDraft[] {
  const current = new Map<
    string,
    {
      draft: ResourcePipelineClassificationDraft;
      packageVersion: number;
      pipelineVersion: number;
    }
  >();
  for (const pipeline of catalog.pipelines) {
    if (pipeline.role !== "resource_item") continue;
    const classificationId = pipeline.applicability.classification_id;
    const previous = current.get(classificationId);
    if (
      previous !== undefined &&
      (previous.pipelineVersion > pipeline.pipeline_version ||
        (previous.pipelineVersion === pipeline.pipeline_version &&
          previous.packageVersion >= pipeline.package_version))
    ) {
      continue;
    }
    current.set(classificationId, {
      draft: {
        classification_id: classificationId,
        display_name: pipeline.applicability.display_name,
        explanation: pipeline.applicability.description,
      },
      packageVersion: pipeline.package_version,
      pipelineVersion: pipeline.pipeline_version,
    });
  }
  return [...current.values()]
    .map((entry) => entry.draft)
    .sort((left, right) =>
      left.classification_id.localeCompare(right.classification_id),
    );
}

type ResourcePipelineFieldRegistryRow = Readonly<{
  field_id: string;
  display_name: string;
  explanation: string;
  pipelines: string[];
}>;

function collectPipelineFieldRegistry(
  catalog: ResourceIndexPipelineCatalog,
): ResourcePipelineFieldRegistryRow[] {
  const rows = new Map<string, ResourcePipelineFieldRegistryRow>();
  for (const pipeline of catalog.pipelines) {
    const pipelineLabel = pipelineDisplayName(pipeline);
    for (const node of pipeline.nodes) {
      for (const field of node.field_contracts) {
        const existing = rows.get(field.field_id);
        if (existing === undefined) {
          rows.set(field.field_id, {
            field_id: field.field_id,
            display_name: field.display_name,
            explanation: field.explanation,
            pipelines: [pipelineLabel],
          });
        } else if (!existing.pipelines.includes(pipelineLabel)) {
          existing.pipelines.push(pipelineLabel);
        }
      }
    }
  }
  return [...rows.values()].sort((left, right) =>
    left.field_id.localeCompare(right.field_id),
  );
}

export function createResourcePipelineClassificationDraft(
  existing: readonly ResourcePipelineClassificationDraft[],
): ResourcePipelineClassificationDraft {
  const used = new Set(existing.map((item) => item.classification_id));
  let suffix = existing.length + 1;
  let classificationId = `resource.custom_${suffix}`;
  while (used.has(classificationId)) {
    suffix += 1;
    classificationId = `resource.custom_${suffix}`;
  }
  return {
    classification_id: classificationId,
    display_name: `新分类 ${suffix}`,
    explanation: "说明该分类所代表的资源范围与判断边界。",
  };
}

export function resourcePipelineClassificationDraftErrors(
  draft: readonly ResourcePipelineClassificationDraft[],
): string[] {
  const errors: string[] = [];
  if (draft.length === 0) {
    errors.push("至少保留一个分类。");
  }
  const classificationIds = new Set<string>();
  draft.forEach((classification, index) => {
    const label =
      classification.display_name.trim() ||
      classification.classification_id.trim() ||
      `第 ${index + 1} 个分类`;
    const classificationId = classification.classification_id.trim();
    if (!classificationIdPattern.test(classificationId)) {
      errors.push(
        `${label}：分类 ID 只能使用小写字母、数字、点、下划线和连字符。`,
      );
    } else if (classificationIds.has(classificationId)) {
      errors.push(`${label}：分类 ID 与另一个分类重复。`);
    } else {
      classificationIds.add(classificationId);
    }
    if (classification.display_name.trim() === "") {
      errors.push(`${label}：分类名称不能为空。`);
    }
    if (classification.explanation.trim() === "") {
      errors.push(`${label}：分类解释不能为空。`);
    }
  });
  return errors;
}

function latestClassificationPipeline(
  catalog: ResourceIndexPipelineCatalog,
  classificationId: string | null,
): ResourceIndexPipelineDefinition | undefined {
  if (classificationId === null) return undefined;
  let selected: ResourceIndexPipelineDefinition | undefined;
  for (const pipeline of catalog.pipelines) {
    if (
      pipeline.role !== "resource_item" ||
      pipeline.applicability.classification_id !== classificationId
    ) {
      continue;
    }
    if (
      selected === undefined ||
      pipeline.pipeline_version > selected.pipeline_version ||
      (pipeline.pipeline_version === selected.pipeline_version &&
        pipeline.package_version > selected.package_version)
    ) {
      selected = pipeline;
    }
  }
  return selected;
}

export function resourcePipelineSelectionKey(
  pipeline: Pick<
    ResourceIndexPipelineDefinition,
    "package_id" | "package_version" | "pipeline_id" | "pipeline_version"
  >,
): string {
  return `${pipeline.package_id}:${pipeline.package_version}:${pipeline.pipeline_id}:${pipeline.pipeline_version}`;
}

function PipelineRegistryDiagnostics({
  diagnostics,
}: Readonly<{
  diagnostics: ResourceIndexPipelineCatalog["registry_diagnostics"];
}>) {
  if (diagnostics.length === 0) return null;
  return (
    <section
      className="resource-pipeline__diagnostics"
      aria-label="未载入的处理流程文件"
    >
      <div className="resource-pipeline__diagnostics-heading">
        <TriangleAlert size={16} aria-hidden="true" />
        <strong>部分处理流程文件未载入</strong>
        <span>{diagnostics.length} 项</span>
      </div>
      <ul>
        {diagnostics.map((diagnostic) => (
          <li key={`${diagnostic.file_name}:${diagnostic.code}`}>
            <code>{diagnostic.file_name}</code>
            <span className="resource-pipeline__diagnostic-reason">
              <span>
                {registryDiagnosticLabels[diagnostic.code] ?? "未知拒绝原因"}
              </span>
              <code>{diagnostic.code}</code>
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function layoutPipeline(
  pipeline: ResourceIndexPipelineDefinition,
): PipelineLayout {
  return layoutResourceDag(
    pipeline.nodes,
    pipeline.edges,
    [pipeline.entry_node_id],
    {
      nodeWidth: NODE_WIDTH,
      nodeHeight: NODE_HEIGHT,
      columnGap: COLUMN_GAP,
      rowGap: ROW_GAP,
      padding: CANVAS_PADDING,
    },
  );
}

function nodeTitle(node: ResourceIndexPipelineNode): string {
  const label = operationLabel(node.operation);
  return label === node.operation ? node.title : label;
}

function operationLabel(operation: string): string {
  const labels: Record<string, string> = {
    "resource.index.read_folder_snapshot": "读取文件夹快照",
    "resource.index.build_item_candidates": "构建资源项候选",
    "resource.index.classify_and_resolve_items": "分类并确认资源项边界",
    "resource.index.dispatch_item_pipelines": "分派资源项分类处理流程",
    "resource.index.aggregate_package_semantics": "汇总资源包语义",
    "resource.index.materialize_text_artifacts": "生成文本资料工件",
    "resource.index.validate_and_stage": "校验并暂存索引",
    "resource.index.commit_index_package": "原子写入索引包",
    "resource.index.normalize_embedded_music_metadata": "规范化音频内嵌元数据",
    "resource.index.enforce_static_software_boundary": "执行软件静态检查边界",
  };
  const exact = labels[operation];
  if (exact !== undefined) return exact;

  const action = operation.replace(/^resource\.index\./, "");
  const subjectLabels: Record<string, string> = {
    document: "文档",
    image: "图像",
    audio: "音频",
    video: "视频",
    music: "音乐",
    software: "软件与游戏",
  };
  const subject = Object.entries(subjectLabels).find(([key]) =>
    action.includes(key),
  )?.[1];
  if (action.startsWith("probe_") && subject !== undefined) {
    return `提取${subject}本地事实`;
  }
  if (action.startsWith("summarize_") && subject !== undefined) {
    return `生成${subject}基础索引`;
  }
  if (action.startsWith("search_") && action.includes("identity")) {
    return `检索并核对${subject ?? "资源"}身份`;
  }
  if (action.startsWith("search_") && action.includes("release")) {
    return `检索并核对${subject ?? "资源"}发行信息`;
  }
  if (
    action.startsWith("search_") &&
    (action.includes("reception") || action.includes("reputation"))
  ) {
    return `检索${subject ?? "资源"}评价与争议`;
  }
  if (action.startsWith("build_") && subject !== undefined) {
    return `生成${subject}学习与检索索引`;
  }
  if (action.startsWith("write_") && subject !== undefined) {
    return `生成${subject}研究说明`;
  }
  if (action.startsWith("validate_") && action.endsWith("_item")) {
    return `校验${subject ?? "资源"}索引项`;
  }
  return operation;
}

function nodeDescription(node: ResourceIndexPipelineNode): string {
  const action = node.operation.replace(/^resource\.index\./, "");
  if (action.startsWith("probe_")) {
    return "从已确认的资源边界读取本地技术事实，不执行资源，也不做语义推断。";
  }
  if (action.startsWith("summarize_")) {
    return "根据本地技术事实生成可检索的基础名称、摘要与关键词。";
  }
  if (action.startsWith("search_") && action.includes("identity")) {
    return "通过当前模型渠道检索并核对作品、版本、创作者与来源证据。";
  }
  if (action.startsWith("search_") && action.includes("release")) {
    return "通过当前模型渠道检索并核对发行版本、署名、日期与来源证据。";
  }
  if (
    action.startsWith("search_") &&
    (action.includes("reception") || action.includes("reputation"))
  ) {
    return "单独检索带来源的评价、争议与公开讨论，不把单一观点当作事实。";
  }
  if (action.startsWith("build_")) {
    return "结合本地事实与已核验证据，生成学习、使用与检索字段。";
  }
  if (action.startsWith("write_")) {
    return "在身份和外部证据稳定后，生成保留来源边界的综合说明。";
  }
  if (action.startsWith("validate_") || action.includes("validate_and_stage")) {
    return "校验字段合同、资源项边界、来源和未知值规则后暂存结果。";
  }
  const descriptions: Record<string, string> = {
    "resource.index.read_folder_snapshot":
      "读取已授权的文件夹结构和来源标记，不进行语义解释。",
    "resource.index.build_item_candidates":
      "根据路径、压缩包、清单和相邻媒体，确定性地生成资源项候选。",
    "resource.index.classify_and_resolve_items":
      "选择已登记的资源分类并确认资源项边界；无法确认的情况保持显式待审。",
    "resource.index.dispatch_item_pipelines":
      "依据分类和索引深度选择已登记的资源项处理流程，不在此节点选择模型。",
    "resource.index.aggregate_package_semantics":
      "在保留资源项边界和来源的前提下，汇总已校验的资源项结果。",
    "resource.index.materialize_text_artifacts":
      "在暂存前将长篇说明和评价资料写入独立文本工件，索引只保留摘要与引用。",
    "resource.index.commit_index_package":
      "核对冻结的来源与凭据版本后，以原子方式替换索引包。",
    "resource.index.normalize_embedded_music_metadata":
      "规范化已经提取的音频技术信息；源文件中不存在的字段保持未知。",
    "resource.index.enforce_static_software_boundary":
      "确保软件资源只接受静态检查，阻止执行或安装资源内程序。",
  };
  return descriptions[node.operation] ?? node.description;
}

function nodeRouteKind(
  pipeline: ResourceIndexPipelineDefinition,
  node: ResourceIndexPipelineNode,
): "mainline" | "branch" {
  return node.activation_profiles.length === 0 ||
    node.activation_profiles.includes(pipeline.default_profile_id)
    ? "mainline"
    : "branch";
}

function nodeRouteLabel(
  pipeline: ResourceIndexPipelineDefinition,
  node: ResourceIndexPipelineNode,
): string {
  return nodeRouteKind(pipeline, node) === "mainline" ? "主线" : "条件支线";
}

function nodeTriggerLabel(
  pipeline: ResourceIndexPipelineDefinition,
  node: ResourceIndexPipelineNode,
): string {
  if (node.activation_profiles.length === 0) {
    return "所有索引深度都会执行";
  }
  const profiles = node.activation_profiles.map((profileId) =>
    profileDisplayName(pipeline, profileId),
  );
  return `${profiles.join("、")}时执行`;
}

function profileDisplayName(
  pipeline: ResourceIndexPipelineDefinition,
  profileId: string,
): string {
  const localized: Record<string, string> = {
    quick: "快速索引",
    study: "学习索引",
    research: "研究索引",
  };
  return (
    localized[profileId] ??
    pipeline.profiles.find((profile) => profile.profile_id === profileId)
      ?.display_name ??
    profileId
  );
}

function pipelineDisplayName(
  pipeline: ResourceIndexPipelineDefinition,
): string {
  const classificationLabels: Record<string, string> = {
    "resource.game": "游戏索引处理流程",
    "resource.software": "软件索引处理流程",
  };
  const labels: Record<string, string> = {
    document_text: "文档与书籍索引处理流程",
    image_collection: "图像与图集索引处理流程",
    audio_music: "音乐与音频索引处理流程",
    video_av: "视频与视听索引处理流程",
    software_game: "软件与游戏索引处理流程",
    mixed_collection: "混合资源索引处理流程",
  };
  return (
    classificationLabels[pipeline.applicability.classification_id] ??
    labels[pipeline.category] ??
    pipeline.display_name
  );
}

function pipelineDescription(
  pipeline: ResourceIndexPipelineDefinition,
): string {
  const classificationLabels: Record<string, string> = {
    "resource.game":
      "在不执行游戏程序的前提下提取本地事实，再按索引深度补充发行、使用和评价信息。",
    "resource.software":
      "在不执行软件程序的前提下提取本地事实，再按索引深度补充发行、使用和评价信息。",
  };
  const labels: Record<string, string> = {
    document_text:
      "先提取本地文档事实，再按索引深度补充书目信息、评价证据和研究说明。",
    image_collection:
      "先提取本地图像事实，再按索引深度补充作品身份、评价证据和研究说明。",
    audio_music:
      "先提取音频与曲目事实，再按索引深度补充发行信息、评价证据和聆听说明。",
    video_av:
      "先提取本地视频事实，再按索引深度补充作品身份、评价证据和研究说明。",
    software_game:
      "在不执行资源程序的前提下提取本地事实，再按索引深度补充发行、使用和评价信息。",
    mixed_collection:
      "依据已确认的资源项边界分别执行适用处理流程，并保留各项来源。",
  };
  return (
    classificationLabels[pipeline.applicability.classification_id] ??
    labels[pipeline.category] ??
    pipeline.description
  );
}

function dataKindLabel(kind: string): string {
  const labels: Record<string, string> = {
    resource_root_reference: "资源根引用",
    folder_snapshot: "文件夹快照",
    resource_item_candidates: "资源项候选",
    resolved_resource_items: "资源项边界",
    resource_item_technical_facts: "技术事实",
    resource_item_evidence: "有限证据",
    resource_item_semantic_index: "资源项语义",
    resource_package_semantic_index: "资源包语义",
    validated_index_document: "已校验索引",
    index_commit_receipt: "写入回执",
  };
  return labels[kind] ?? kind;
}
