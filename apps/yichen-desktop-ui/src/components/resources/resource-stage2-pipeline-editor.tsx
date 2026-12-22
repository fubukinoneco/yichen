import {
  Braces,
  CheckCircle2,
  FileOutput,
  Globe2,
  ListOrdered,
  RotateCcw,
  Save,
  Search,
  TerminalSquare,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import "./resource-stage2-pipeline-editor.css";

export type ResourceStage2PipelineCasState =
  | "idle"
  | "ready"
  | "saving"
  | "saved"
  | "publishing"
  | "published"
  | "conflict"
  | "error";

export type ResourceStage2Classification = Readonly<{
  classification_id: string;
  display_name: string;
  explanation: string;
}>;

export type ResourceStage2PromptEntry = Readonly<{
  prompt_entry_id: string;
  /** One complete node task. Legacy method/extra fields are intentionally not rendered. */
  goal: string;
  method_guidance?: string;
  extra_requirements?: string;
}>;

export type ResourceStage2PipelineNodeConfig = Readonly<{
  kind: string;
  prompt_entry_id?: string;
  operation_id?: string;
  operation_version?: number;
  policy_id?: string;
}>;

export type ResourceStage2PipelineNode = Readonly<{
  node_id: string;
  kind: string;
  title: string;
  description: string;
  config: ResourceStage2PipelineNodeConfig;
  output_field_ids: readonly string[];
  /** Empty feature lists are omitted by the Rust contract serializer. */
  required_features?: readonly string[];
  note: string;
}>;

export type ResourceStage2PipelineField = Readonly<{
  field_id: string;
  display_name: string;
  explanation: string;
  filling_requirement?: string;
  minimum_values?: number;
  evidence_requirement?: string;
}>;

export type ResourceStage2PipelineVersion = Readonly<{
  version: number;
  display_name: string;
  description: string;
  prompts: readonly ResourceStage2PromptEntry[];
  nodes: readonly ResourceStage2PipelineNode[];
  output_manifest: Readonly<{
    field_definitions: readonly ResourceStage2PipelineField[];
    classification_definitions: readonly ResourceStage2Classification[];
  }>;
}>;

export type ResourceStage2PipelineEntry = Readonly<{
  pipeline_id: string;
  versions: readonly ResourceStage2PipelineVersion[];
}>;

export type ResourceStage2PipelineBinding = Readonly<{
  classification_id: string;
  pipeline_id: string;
  pipeline_version: number;
}>;

export type ResourceStage2PipelineDraft = ResourceStage2PipelineVersion;

export type ResourceStage2ToolApiRow = Readonly<{
  toolId: string;
  displayName: string;
  purpose: string;
  kind: "tool" | "capability";
}>;

const FEATURE_PRESENTATIONS: Readonly<
  Record<string, Omit<ResourceStage2ToolApiRow, "toolId">>
> = {
  web_search: {
    displayName: "受管网页搜索",
    purpose:
      "查找候选页面与来源；具体站点、API 顺序和正文要求以本节点任务为准。",
    kind: "capability",
  },
};

const NODE_RESULT_TOOL: ResourceStage2ToolApiRow = {
  toolId: "submit_stage2_node_result",
  displayName: "节点结果提交",
  purpose: "按本节点字段提交找到的内容或明确空值。",
  kind: "tool",
};

const STAGE2_RESEARCH_TOOLS: Readonly<
  Record<string, ResourceStage2ToolApiRow>
> = {
  search_baidu_baike: {
    toolId: "search_baidu_baike",
    displayName: "百度百科候选",
    purpose: "按原名调用官方候选词条 API，返回词条 ID、义项和来源链接。",
    kind: "tool",
  },
  read_baidu_baike: {
    toolId: "read_baidu_baike",
    displayName: "百度百科详情",
    purpose: "按已确认的词条 ID 调用官方详情 API，读取摘要、概述和正文。",
    kind: "tool",
  },
  search_wikipedia: {
    toolId: "search_wikipedia",
    displayName: "维基百科搜索",
    purpose: "调用 MediaWiki Action API 搜索页面并返回页面 ID 和来源链接。",
    kind: "tool",
  },
  read_wikipedia_page: {
    toolId: "read_wikipedia_page",
    displayName: "维基百科正文",
    purpose: "调用 MediaWiki extracts 与 info 读取已确认页面的纯文本正文。",
    kind: "tool",
  },
  read_web_page_full: {
    toolId: "read_web_page_full",
    displayName: "页面完整正文",
    purpose: "读取搜索找到的公开页面完整文本响应；搜索摘要不能代替正文。",
    kind: "tool",
  },
};

function resourceStage2BoundResearchTools(
  nodeId: string,
): ResourceStage2ToolApiRow[] {
  const toolIds =
    nodeId === "encyclopedia"
      ? [
          "search_baidu_baike",
          "read_baidu_baike",
          "search_wikipedia",
          "read_wikipedia_page",
          "read_web_page_full",
        ]
      : nodeId === "comment-review" ||
          nodeId === "field-text_academic_assessment"
        ? ["read_web_page_full"]
        : [];
  return toolIds.flatMap((toolId) => {
    const tool = STAGE2_RESEARCH_TOOLS[toolId];
    return tool === undefined ? [] : [tool];
  });
}

const executorLabel = (node: ResourceStage2PipelineNode) =>
  node.kind === "llm" || node.config.kind === "prompt_step"
    ? "对话工作台"
    : "脚本工具";

export function resourceStage2VisibleNodes(
  nodes: readonly ResourceStage2PipelineNode[],
): ResourceStage2PipelineNode[] {
  return nodes.filter(
    (node) =>
      node.config.kind !== "final_verification" &&
      node.node_id !== "final-verification",
  );
}

export function resourceStage2PromptForNode(
  pipeline: ResourceStage2PipelineVersion,
  node: ResourceStage2PipelineNode,
): ResourceStage2PromptEntry | null {
  if (node.config.kind !== "prompt_step") return null;
  const promptEntryId = node.config.prompt_entry_id?.trim();
  if (!promptEntryId) return null;
  return (
    pipeline.prompts.find(
      (candidate) => candidate.prompt_entry_id === promptEntryId,
    ) ?? null
  );
}

export function resourceStage2PromptPreview(
  taskTemplate: string,
  additionalPrompt = "",
): string {
  const sections = [
    [
      "## 资源身份",
      "原名：{original_title}",
      "作者或责任主体：{responsible_entities}",
      "版本：{edition_or_version}",
    ].join("\n"),
    `## 本节点任务\n${taskTemplate.trim()}`,
  ];
  if (additionalPrompt.trim() !== "") {
    sections.push(`## 追加要求\n${additionalPrompt.trim()}`);
  }
  return sections.join("\n\n");
}

export function resourceStage2NodeToolApiRows(
  node: ResourceStage2PipelineNode,
): ResourceStage2ToolApiRow[] {
  const features = [...new Set(node.required_features ?? [])]
    .filter((feature) => feature.trim() !== "")
    .map((feature) => {
      const presentation = FEATURE_PRESENTATIONS[feature];
      return presentation === undefined
        ? {
            toolId: feature,
            displayName: feature,
            purpose: "本节点声明的工作台能力。",
            kind: "capability" as const,
          }
        : { toolId: feature, ...presentation };
    });
  const researchTools = resourceStage2BoundResearchTools(node.node_id);
  return node.kind === "llm" || node.config.kind === "prompt_step"
    ? [...features, ...researchTools, NODE_RESULT_TOOL]
    : [...features, ...researchTools];
}

function fieldLabel(
  fieldId: string,
  fields: readonly ResourceStage2PipelineField[],
) {
  const field = fields.find((candidate) => candidate.field_id === fieldId);
  return field === undefined ? fieldId : `${field.display_name} (${fieldId})`;
}

function NodeToolApiList({
  node,
}: Readonly<{ node: ResourceStage2PipelineNode }>) {
  const rows = resourceStage2NodeToolApiRows(node);
  return (
    <section className="stage2-pipeline-node__tools" aria-label="工具与 API">
      <div className="stage2-pipeline-node__section-title">
        <Globe2 size={15} aria-hidden="true" />
        <strong>工具与 API</strong>
      </div>
      {rows.length === 0 ? (
        <p className="stage2-pipeline-node__tool-empty">{node.description}</p>
      ) : (
        <dl>
          {rows.map((row) => (
            <div
              className="stage2-pipeline-node__tool"
              key={row.toolId}
              data-tool-kind={row.kind}
            >
              <dt>
                {row.kind === "capability" ? (
                  <Search size={14} aria-hidden="true" />
                ) : (
                  <FileOutput size={14} aria-hidden="true" />
                )}
                <span>{row.displayName}</span>
                <code>{row.toolId}</code>
              </dt>
              <dd>{row.purpose}</dd>
            </div>
          ))}
        </dl>
      )}
      {node.note.trim() === "" ? null : (
        <p className="stage2-pipeline-node__api-note">{node.note}</p>
      )}
    </section>
  );
}

export type ResourceStage2PipelineEditorProps = Readonly<{
  pipelineId: string;
  pipeline: ResourceStage2PipelineVersion;
  classification?: ResourceStage2Classification | null;
  additionalPrompt?: string;
  busy?: boolean;
  onTaskTemplateChange?: (promptEntryId: string, taskTemplate: string) => void;
}>;

const RESOURCE_STAGE2_MAX_TASK_TEMPLATE_BYTES = 16_384;

function ResourceStage2TaskPromptEditor({
  prompt,
  nodeTitle,
  additionalPrompt,
  busy,
  onSave,
}: Readonly<{
  prompt: ResourceStage2PromptEntry;
  nodeTitle: string;
  additionalPrompt: string;
  busy: boolean;
  onSave?: (promptEntryId: string, taskTemplate: string) => void;
}>) {
  const savedTaskTemplate = prompt.goal.trim();
  const [draft, setDraft] = useState(savedTaskTemplate);

  useEffect(() => {
    setDraft(savedTaskTemplate);
  }, [savedTaskTemplate]);

  const normalizedDraft = draft.trim();
  const changed = normalizedDraft !== savedTaskTemplate;
  const valid =
    normalizedDraft !== "" &&
    !normalizedDraft.includes("\0") &&
    new TextEncoder().encode(normalizedDraft).byteLength <=
      RESOURCE_STAGE2_MAX_TASK_TEMPLATE_BYTES;

  return (
    <>
      <section className="stage2-pipeline-node__task">
        <div className="stage2-pipeline-node__section-title">
          <Braces size={15} aria-hidden="true" />
          <strong>完整任务提示词</strong>
          {onSave === undefined ? null : (
            <span className="stage2-pipeline-node__task-actions">
              <button
                type="button"
                title="恢复当前值"
                aria-label={`${nodeTitle}恢复当前任务提示词`}
                disabled={busy || !changed}
                onClick={() => setDraft(savedTaskTemplate)}
                {...effectAttributes("press_feedback")}
              >
                <RotateCcw size={14} aria-hidden="true" />
              </button>
              <button
                type="button"
                disabled={busy || !changed || !valid}
                onClick={() => onSave(prompt.prompt_entry_id, normalizedDraft)}
                {...effectAttributes("press_feedback")}
              >
                <Save size={14} aria-hidden="true" />
                保存本节点提示词
              </button>
            </span>
          )}
        </div>
        {onSave === undefined ? (
          <pre>{savedTaskTemplate || "未配置"}</pre>
        ) : (
          <textarea
            value={draft}
            disabled={busy}
            aria-label={`${nodeTitle}完整任务提示词`}
            onChange={(event) => setDraft(event.currentTarget.value)}
          />
        )}
      </section>

      <section className="stage2-pipeline-node__preview">
        <div className="stage2-pipeline-node__section-title">
          <FileOutput size={15} aria-hidden="true" />
          <strong>发送提示词预览</strong>
        </div>
        <pre>
          {resourceStage2PromptPreview(
            (onSave === undefined ? savedTaskTemplate : draft) ||
              "未配置本节点任务提示词。",
            additionalPrompt,
          )}
        </pre>
      </section>
    </>
  );
}

/**
 * The Stage 2 pipeline surface is deliberately an ordered task list. It does
 * not expose the retired graph, verification, or model-facing run protocol.
 */
export function ResourceStage2PipelineEditor({
  pipelineId,
  pipeline,
  classification = null,
  additionalPrompt = "",
  busy = false,
  onTaskTemplateChange,
}: ResourceStage2PipelineEditorProps) {
  const nodes = resourceStage2VisibleNodes(pipeline.nodes);
  const fields = pipeline.output_manifest.field_definitions;

  return (
    <section
      className="stage2-pipeline-editor"
      aria-label={`${pipeline.display_name}节点设计`}
      data-pipeline-id={pipelineId}
    >
      <header className="stage2-pipeline-editor__heading">
        <div className="stage2-pipeline-editor__title">
          <ListOrdered size={18} aria-hidden="true" />
          <div className="stage2-pipeline-editor__title-copy">
            <strong>{pipeline.display_name}</strong>
            <span>{pipeline.description}</span>
          </div>
        </div>
        {classification === null ? null : (
          <div className="stage2-pipeline-editor__classification">
            <strong>{classification.display_name}</strong>
            <code>{classification.classification_id}</code>
            <span>{classification.explanation}</span>
          </div>
        )}
      </header>

      <ol className="stage2-pipeline-node-list">
        {nodes.map((node, index) => {
          const prompt = resourceStage2PromptForNode(pipeline, node);
          const outputFields = node.output_field_ids.map((fieldId) =>
            fieldLabel(fieldId, fields),
          );
          return (
            <li
              key={node.node_id}
              className="stage2-pipeline-node"
              data-node-id={node.node_id}
              data-node-executor={executorLabel(node)}
            >
              <header>
                <span className="stage2-pipeline-node__ordinal">
                  {index + 1}
                </span>
                <div className="stage2-pipeline-node__heading-copy">
                  <strong>{node.title}</strong>
                  <p className="stage2-pipeline-node__description">
                    {node.description}
                  </p>
                </div>
                <span className="stage2-pipeline-node__executor">
                  {executorLabel(node) === "对话工作台" ? (
                    <Braces size={14} aria-hidden="true" />
                  ) : (
                    <TerminalSquare size={14} aria-hidden="true" />
                  )}
                  {executorLabel(node)}
                </span>
              </header>

              <div className="stage2-pipeline-node__body">
                <section className="stage2-pipeline-node__outputs">
                  <div className="stage2-pipeline-node__section-title">
                    <CheckCircle2 size={15} aria-hidden="true" />
                    <strong>本节点输出</strong>
                  </div>
                  {outputFields.length === 0 ? (
                    <span>无业务字段</span>
                  ) : (
                    <ul>
                      {outputFields.map((field) => (
                        <li key={field}>{field}</li>
                      ))}
                    </ul>
                  )}
                </section>

                <NodeToolApiList node={node} />

                {prompt === null ? null : (
                  <ResourceStage2TaskPromptEditor
                    prompt={prompt}
                    nodeTitle={node.title}
                    additionalPrompt={additionalPrompt}
                    busy={busy}
                    {...(onTaskTemplateChange === undefined
                      ? {}
                      : { onSave: onTaskTemplateChange })}
                  />
                )}
              </div>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

export type ResourceStage2PipelineCatalogViewProps = Readonly<{
  classifications: readonly ResourceStage2Classification[];
  bindings: readonly ResourceStage2PipelineBinding[];
  pipelines: readonly ResourceStage2PipelineEntry[];
  additionalPrompt?: string;
  busy?: boolean;
  initialClassificationId?: string | null;
  onTaskTemplateChange?: (
    pipelineId: string,
    pipelineVersion: number,
    promptEntryId: string,
    taskTemplate: string,
  ) => void;
}>;

export function ResourceStage2PipelineCatalogView({
  classifications,
  bindings,
  pipelines,
  additionalPrompt = "",
  busy = false,
  initialClassificationId = null,
  onTaskTemplateChange,
}: ResourceStage2PipelineCatalogViewProps) {
  const available = useMemo(
    () =>
      classifications.flatMap((classification) => {
        const matches = bindings.filter(
          (binding) =>
            binding.classification_id === classification.classification_id,
        );
        if (matches.length !== 1) return [];
        const binding = matches[0];
        if (binding === undefined) return [];
        const pipeline = pipelines
          .find((entry) => entry.pipeline_id === binding.pipeline_id)
          ?.versions.find(
            (version) => version.version === binding.pipeline_version,
          );
        return pipeline === undefined
          ? []
          : [{ classification, binding, pipeline }];
      }),
    [bindings, classifications, pipelines],
  );
  const [selectedId, setSelectedId] = useState(
    initialClassificationId ??
      available[0]?.classification.classification_id ??
      "",
  );

  useEffect(() => {
    if (
      !available.some(
        (entry) => entry.classification.classification_id === selectedId,
      )
    ) {
      setSelectedId(available[0]?.classification.classification_id ?? "");
    }
  }, [available, selectedId]);

  const selected =
    available.find(
      (entry) => entry.classification.classification_id === selectedId,
    ) ?? available[0];

  if (selected === undefined) {
    return (
      <div className="stage2-pipeline-catalog__empty" role="alert">
        没有可展示的第二阶段分类处理流程。
      </div>
    );
  }

  return (
    <section className="stage2-pipeline-catalog" aria-label="第二阶段分类处理流程">
      <label className="stage2-pipeline-catalog__selector">
        <span>分类处理流程</span>
        <select
          value={selected.classification.classification_id}
          disabled={busy}
          onChange={(event) => setSelectedId(event.currentTarget.value)}
        >
          {available.map((entry) => (
            <option
              key={entry.classification.classification_id}
              value={entry.classification.classification_id}
            >
              {entry.classification.display_name}
            </option>
          ))}
        </select>
      </label>
      <ResourceStage2PipelineEditor
        pipelineId={selected.binding.pipeline_id}
        pipeline={selected.pipeline}
        classification={selected.classification}
        additionalPrompt={additionalPrompt}
        busy={busy}
        {...(onTaskTemplateChange === undefined
          ? {}
          : {
              onTaskTemplateChange: (
                promptEntryId: string,
                taskTemplate: string,
              ) =>
                onTaskTemplateChange(
                  selected.binding.pipeline_id,
                  selected.binding.pipeline_version,
                  promptEntryId,
                  taskTemplate,
                ),
            })}
      />
    </section>
  );
}
