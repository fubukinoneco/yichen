import {
  AlertTriangle,
  CheckCircle2,
  RefreshCw,
  RotateCcw,
  Save,
  Settings2,
  Tags,
} from "lucide-react";
import { useEffect, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  type ResourceStage2Classification,
  type ResourceStage2PipelineBinding,
  ResourceStage2PipelineCatalogView,
  type ResourceStage2PipelineEntry,
  type ResourceStage2PipelineField,
  type ResourceStage2PipelineNode,
  type ResourceStage2PipelineVersion,
  type ResourceStage2PromptEntry,
  resourceStage2VisibleNodes,
} from "./resource-stage2-pipeline-editor.js";
import "./resource-stage2-settings-view.css";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";

export type ResourceStage2SettingsSnapshot = Readonly<{
  classification_source: string;
  stage1_scheme_revision: number;
  stage1_classifications: readonly ResourceStage2Classification[];
  pipelines: Readonly<{
    generation: number;
    /** Empty values are omitted by the Rust contract serializer. */
    additional_prompt?: string;
    bindings: readonly ResourceStage2PipelineBinding[];
    pipelines: readonly ResourceStage2PipelineEntry[];
  }>;
  coverage_complete: boolean;
  pending_review_count: number;
}>;

export type ResourceStage2SettingsViewProps = Readonly<{
  snapshot: ResourceStage2SettingsSnapshot | null;
  error: string | null;
  onRetry: () => void;
  onOpenStage1Classifications: () => void;
  additionalPrompt?: string;
  promptBusy?: boolean;
  onAdditionalPromptChange?: (value: string) => void;
  onSaveAdditionalPrompt?: (value: string) => void | Promise<void>;
  onRestoreAdditionalPrompt?: () => void | Promise<void>;
  onTaskTemplateChange?: (
    pipelineId: string,
    pipelineVersion: number,
    promptEntryId: string,
    taskTemplate: string,
  ) => void;
}>;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isStringArray(value: unknown): value is string[] {
  return (
    Array.isArray(value) && value.every((entry) => typeof entry === "string")
  );
}

function isClassification(
  value: unknown,
): value is ResourceStage2Classification {
  return (
    isRecord(value) &&
    typeof value.classification_id === "string" &&
    typeof value.display_name === "string" &&
    typeof value.explanation === "string"
  );
}

function isField(value: unknown): value is ResourceStage2PipelineField {
  return (
    isRecord(value) &&
    typeof value.field_id === "string" &&
    typeof value.display_name === "string" &&
    typeof value.explanation === "string"
  );
}

function isPrompt(value: unknown): value is ResourceStage2PromptEntry {
  return (
    isRecord(value) &&
    typeof value.prompt_entry_id === "string" &&
    typeof value.goal === "string"
  );
}

function isNode(value: unknown): value is ResourceStage2PipelineNode {
  return (
    isRecord(value) &&
    typeof value.node_id === "string" &&
    typeof value.kind === "string" &&
    typeof value.title === "string" &&
    typeof value.description === "string" &&
    isRecord(value.config) &&
    typeof value.config.kind === "string" &&
    isStringArray(value.output_field_ids) &&
    (value.required_features === undefined ||
      isStringArray(value.required_features)) &&
    typeof value.note === "string"
  );
}

function isPipelineVersion(
  value: unknown,
): value is ResourceStage2PipelineVersion {
  if (
    !isRecord(value) ||
    typeof value.version !== "number" ||
    typeof value.display_name !== "string" ||
    typeof value.description !== "string" ||
    !Array.isArray(value.prompts) ||
    !value.prompts.every(isPrompt) ||
    !Array.isArray(value.nodes) ||
    !value.nodes.every(isNode) ||
    !isRecord(value.output_manifest) ||
    !Array.isArray(value.output_manifest.field_definitions) ||
    !value.output_manifest.field_definitions.every(isField) ||
    !Array.isArray(value.output_manifest.classification_definitions) ||
    !value.output_manifest.classification_definitions.every(isClassification)
  ) {
    return false;
  }
  return true;
}

function isPipelineEntry(value: unknown): value is ResourceStage2PipelineEntry {
  return (
    isRecord(value) &&
    typeof value.pipeline_id === "string" &&
    Array.isArray(value.versions) &&
    value.versions.every(isPipelineVersion)
  );
}

function isBinding(value: unknown): value is ResourceStage2PipelineBinding {
  return (
    isRecord(value) &&
    typeof value.classification_id === "string" &&
    typeof value.pipeline_id === "string" &&
    typeof value.pipeline_version === "number"
  );
}

export function parseResourceStage2SettingsSnapshot(
  value: Record<string, unknown>,
): ResourceStage2SettingsSnapshot | null {
  if (
    typeof value.classification_source !== "string" ||
    typeof value.stage1_scheme_revision !== "number" ||
    !Array.isArray(value.stage1_classifications) ||
    !value.stage1_classifications.every(isClassification) ||
    typeof value.coverage_complete !== "boolean" ||
    !Number.isSafeInteger(value.pending_review_count) ||
    (value.pending_review_count as number) < 0 ||
    !isRecord(value.pipelines) ||
    typeof value.pipelines.generation !== "number" ||
    (value.pipelines.additional_prompt !== undefined &&
      typeof value.pipelines.additional_prompt !== "string") ||
    !Array.isArray(value.pipelines.bindings) ||
    !value.pipelines.bindings.every(isBinding) ||
    !Array.isArray(value.pipelines.pipelines) ||
    !value.pipelines.pipelines.every(isPipelineEntry)
  ) {
    return null;
  }
  return value as unknown as ResourceStage2SettingsSnapshot;
}

export function ResourceStage2SettingsView({
  snapshot,
  error,
  onRetry,
  onOpenStage1Classifications,
  additionalPrompt,
  promptBusy = false,
  onAdditionalPromptChange,
  onSaveAdditionalPrompt,
  onRestoreAdditionalPrompt,
  onTaskTemplateChange,
}: ResourceStage2SettingsViewProps) {
  const savedAdditionalPrompt =
    additionalPrompt ?? snapshot?.pipelines.additional_prompt ?? "";
  const [additionalPromptDraft, setAdditionalPromptDraft] = useState(
    savedAdditionalPrompt,
  );

  useEffect(() => {
    setAdditionalPromptDraft(savedAdditionalPrompt);
  }, [savedAdditionalPrompt]);

  const rows = (snapshot?.stage1_classifications ?? []).map(
    (classification) => {
      const bindings =
        snapshot?.pipelines.bindings.filter(
          (binding) =>
            binding.classification_id === classification.classification_id,
        ) ?? [];
      const binding = bindings.length === 1 ? bindings[0] : undefined;
      const pipeline = snapshot?.pipelines.pipelines
        .find((entry) => entry.pipeline_id === binding?.pipeline_id)
        ?.versions.find(
          (version) => version.version === binding?.pipeline_version,
        );
      const declaredDefinitions =
        pipeline?.output_manifest.classification_definitions ?? [];
      const exactDefinition =
        declaredDefinitions.length === 1 &&
        declaredDefinitions[0]?.classification_id ===
          classification.classification_id;
      return {
        classification,
        binding,
        pipeline,
        ready:
          bindings.length === 1 && pipeline !== undefined && exactDefinition,
      };
    },
  );
  const complete =
    snapshot?.coverage_complete === true &&
    rows.length > 0 &&
    rows.every((row) => row.ready);
  const page = useResourceTablePages(rows);
  const promptEditable =
    onAdditionalPromptChange !== undefined ||
    onSaveAdditionalPrompt !== undefined;
  const promptChanged = additionalPromptDraft !== savedAdditionalPrompt;

  return (
    <section
      className="resource-stage2-settings"
      aria-label="第二阶段索引设置"
      aria-busy={snapshot === null && error === null}
    >
      <header className="resource-stage2-settings__heading">
        <div>
          <Settings2 size={18} aria-hidden="true" />
          <div>
            <strong>第二阶段索引设置</strong>
            <span>系统会根据第一阶段的分类，选择第二阶段的处理流程。</span>
          </div>
        </div>
        <button
          type="button"
          onClick={onOpenStage1Classifications}
          {...effectAttributes("press_feedback")}
        >
          <Tags size={16} aria-hidden="true" />
          查看第一阶段分类
        </button>
      </header>

      {error !== null ? (
        <div className="resource-stage2-settings__state" role="alert">
          <AlertTriangle size={18} aria-hidden="true" />
          <span>{error}</span>
          <button
            type="button"
            onClick={onRetry}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw size={16} aria-hidden="true" />
            重新加载
          </button>
        </div>
      ) : snapshot === null ? (
        <div className="resource-stage2-settings__state" role="status">
          <RefreshCw
            className="resource-manager__spinner"
            size={18}
            aria-hidden="true"
          />
          <span>正在读取第二阶段设置与分类处理流程</span>
        </div>
      ) : (
        <>
          <section
            className="resource-stage2-settings__additional-prompt"
            aria-labelledby="resource-stage2-additional-prompt-title"
          >
            <div>
              <strong id="resource-stage2-additional-prompt-title">
                追加提示词
              </strong>
              <span>可选。会在每个节点的完整任务提示词末尾追加一次。</span>
            </div>
            <textarea
              value={additionalPromptDraft}
              readOnly={!promptEditable}
              disabled={promptBusy}
              placeholder="不需要统一追加内容时留空"
              onChange={(event) => {
                const next = event.currentTarget.value;
                setAdditionalPromptDraft(next);
                onAdditionalPromptChange?.(next);
              }}
            />
            {onSaveAdditionalPrompt === undefined &&
            onRestoreAdditionalPrompt === undefined ? null : (
              <div className="resource-stage2-settings__prompt-actions">
                {onRestoreAdditionalPrompt === undefined ? null : (
                  <button
                    type="button"
                    disabled={promptBusy || savedAdditionalPrompt === ""}
                    onClick={() => void onRestoreAdditionalPrompt()}
                    {...effectAttributes("press_feedback")}
                  >
                    <RotateCcw size={15} aria-hidden="true" />
                    清空追加内容
                  </button>
                )}
                {onSaveAdditionalPrompt === undefined ? null : (
                  <button
                    type="button"
                    disabled={promptBusy || !promptChanged}
                    onClick={() =>
                      void onSaveAdditionalPrompt(additionalPromptDraft)
                    }
                    {...effectAttributes("press_feedback")}
                  >
                    <Save size={15} aria-hidden="true" />
                    保存追加提示词
                  </button>
                )}
              </div>
            )}
          </section>

          <div
            className="resource-stage2-settings__coverage"
            data-complete={complete}
            role={complete ? "status" : "alert"}
          >
            {complete ? (
              <CheckCircle2 size={18} aria-hidden="true" />
            ) : (
              <AlertTriangle size={18} aria-hidden="true" />
            )}
            <div>
              <strong>
                {complete
                  ? `${rows.length}/${rows.length} 个分类已设置处理流程`
                  : "部分分类还没有可用的处理流程。"}
              </strong>
              <span>第一阶段的每个分类都需要一个可用的第二阶段处理流程。</span>
            </div>
          </div>

          {rows.length === 0 ? (
            <div className="resource-stage2-settings__state" role="alert">
              <AlertTriangle size={18} aria-hidden="true" />
              <span>第一阶段共享分类目录为空</span>
            </div>
          ) : (
            <ResourceTable
              label="分类与处理流程对照表格"
              viewportClassName="resource-stage2-settings__binding-table-wrap"
              className="resource-stage2-settings__binding-table"
              columns={resourceTableColumns([["第一阶段分类", 164, 86], ["第二阶段处理流程", 190, 98], ["节点", 67, 56], ["字段", 67, 56], ["状态", 84, 59]])}
              scrollKey={page.pageKey}
              pager={page.pager.total > page.pager.limit ? <WorkListPager {...page.pager} label="分类与处理流程对照分页" /> : null}
            >
                <tbody>
                  {page.rows.map(({ classification, binding, pipeline, ready }) => (
                    <tr
                      key={classification.classification_id}
                      data-ready={ready}
                    >
                      <th scope="row">
                        <strong>{classification.display_name}</strong>
                        <code>{classification.classification_id}</code>
                      </th>
                      <td>
                        {pipeline?.display_name ?? "未设置"}
                        {binding === undefined ? null : (
                          <code>{binding.pipeline_id}</code>
                        )}
                      </td>
                      <td>
                        {pipeline === undefined
                          ? "-"
                          : resourceStage2VisibleNodes(pipeline.nodes).length}
                      </td>
                      <td>
                        {pipeline?.output_manifest.field_definitions.length ??
                          "-"}
                      </td>
                      <td>
                        <span data-ready={ready}>
                          {ready ? "已设置" : "未完成"}
                        </span>
                      </td>
                    </tr>
                  ))}
                </tbody>
            </ResourceTable>
          )}

          <ResourceStage2PipelineCatalogView
            classifications={snapshot.stage1_classifications}
            bindings={snapshot.pipelines.bindings}
            pipelines={snapshot.pipelines.pipelines}
            additionalPrompt={additionalPromptDraft}
            busy={promptBusy}
            {...(onTaskTemplateChange === undefined
              ? {}
              : { onTaskTemplateChange })}
          />
        </>
      )}
    </section>
  );
}
