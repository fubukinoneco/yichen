import {
  CheckCircle2,
  FileCheck2,
  Plus,
  Save,
  Tags,
  Trash2,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { ResourceStage2PipelineCasState } from "./resource-stage2-pipeline-editor.js";
import "./resource-stage2-classification-editor.css";

import { effectAttributes } from "../../design/effects.js";

export type ResourceStage2ClassificationDefinition = Readonly<{
  classification_id: string;
  display_name: string;
  explanation: string;
}>;

export type ResourceStage2LegacyClassificationMapping = Readonly<{
  legacy_classification_id: string;
  current_classification_id: string;
  note: string;
}>;

/** Exact editable payload used by ResourceStage2ClassificationCatalogDraft. */
export type ResourceStage2ClassificationCatalogDraft = Readonly<{
  revision: number;
  definitions: readonly ResourceStage2ClassificationDefinition[];
  legacy_mappings: readonly ResourceStage2LegacyClassificationMapping[];
  updated_by_run_id: string;
}>;

/** UI projection around the exact draft payload and the latest published version. */
export type ResourceStage2ClassificationCatalogEditorModel =
  ResourceStage2ClassificationCatalogDraft &
    Readonly<{
      catalog_id: string;
      published_version: number | null;
      state: "draft" | "published_read_only";
      /** Read-only projection; it is not part of the persisted draft payload. */
      published_classification_ids: readonly string[];
    }>;

export type ResourceStage2PublishedClassificationOption = Readonly<{
  classification_id: string;
  label: string;
}>;

export type ResourceStage2ClassificationEditorProps = Readonly<{
  catalog: ResourceStage2ClassificationCatalogEditorModel;
  busy?: boolean;
  casState?: ResourceStage2PipelineCasState;
  casMessage?: string | null;
  onChange: (catalog: ResourceStage2ClassificationCatalogEditorModel) => void;
  onValidate?: (
    draft: ResourceStage2ClassificationCatalogDraft,
    errors: readonly string[],
  ) => void | Promise<void>;
  onSave?: (
    draft: ResourceStage2ClassificationCatalogDraft,
    expectedRevision: number,
  ) => void | Promise<void>;
  onPublish?: (
    draft: ResourceStage2ClassificationCatalogDraft,
    expectedRevision: number,
  ) => void | Promise<void>;
}>;

const CLASSIFICATION_ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,127}$/;

export function resourceStage2ClassificationLabel(
  classification: Pick<
    ResourceStage2ClassificationDefinition,
    "display_name" | "explanation"
  >,
) {
  return `${classification.display_name.trim()}：${classification.explanation.trim()}`;
}

export function resourceStage2PublishedClassificationOptions(
  catalog: ResourceStage2ClassificationCatalogEditorModel,
): ResourceStage2PublishedClassificationOption[] {
  const publishedIds = new Set(catalog.published_classification_ids);
  return catalog.definitions
    .filter((classification) =>
      publishedIds.has(classification.classification_id),
    )
    .map((classification) => ({
      classification_id: classification.classification_id,
      label: resourceStage2ClassificationLabel(classification),
    }));
}

export function resourceStage2ClassificationDraftPayload(
  catalog: ResourceStage2ClassificationCatalogEditorModel,
): ResourceStage2ClassificationCatalogDraft {
  return {
    revision: catalog.revision,
    definitions: catalog.definitions,
    legacy_mappings: catalog.legacy_mappings,
    updated_by_run_id: catalog.updated_by_run_id,
  };
}

export function validateResourceStage2ClassificationCatalog(
  catalog: ResourceStage2ClassificationCatalogEditorModel,
): string[] {
  const errors: string[] = [];
  if (catalog.definitions.length === 0) {
    errors.push("分类目录至少需要一个分类。");
  }
  if (catalog.revision < 1 || catalog.updated_by_run_id.trim() === "") {
    errors.push("分类草稿需要有效修订号和编辑运行 ID。");
  }
  if (
    catalog.published_version === null &&
    catalog.published_classification_ids.length > 0
  ) {
    errors.push("尚无已发布版本时不能存在已发布分类投影。");
  }
  if (
    catalog.state === "published_read_only" &&
    catalog.published_version === null
  ) {
    errors.push("只读已发布目录必须引用一个已发布版本。");
  }
  const ids = new Set<string>();
  for (const classification of catalog.definitions) {
    if (!CLASSIFICATION_ID_PATTERN.test(classification.classification_id)) {
      errors.push(
        `分类 ID ${classification.classification_id || "（空）"} 格式无效。`,
      );
    } else if (ids.has(classification.classification_id)) {
      errors.push(`分类 ID 重复：${classification.classification_id}`);
    }
    ids.add(classification.classification_id);
    if (classification.display_name.trim() === "") {
      errors.push(`分类 ${classification.classification_id} 缺少名称。`);
    }
    if (classification.explanation.trim() === "") {
      errors.push(`分类 ${classification.classification_id} 缺少分类说明。`);
    }
    if (/\r|\n/u.test(classification.display_name)) {
      errors.push(`分类 ${classification.classification_id} 的名称不能换行。`);
    }
  }
  const legacyIds = new Set<string>();
  for (const mapping of catalog.legacy_mappings) {
    if (!CLASSIFICATION_ID_PATTERN.test(mapping.legacy_classification_id)) {
      errors.push(
        `旧分类 ID 格式无效：${mapping.legacy_classification_id || "（空）"}`,
      );
    }
    if (legacyIds.has(mapping.legacy_classification_id)) {
      errors.push(`旧分类 ID 重复：${mapping.legacy_classification_id}`);
    }
    legacyIds.add(mapping.legacy_classification_id);
    if (ids.has(mapping.legacy_classification_id)) {
      errors.push(
        `旧分类仍存在于当前定义：${mapping.legacy_classification_id}`,
      );
    }
    if (!ids.has(mapping.current_classification_id)) {
      errors.push(
        `旧分类 ${mapping.legacy_classification_id} 的映射目标不存在。`,
      );
    }
    if (mapping.note.trim() === "") {
      errors.push(`旧分类 ${mapping.legacy_classification_id} 缺少兼容说明。`);
    }
  }
  const publishedIds = new Set<string>();
  for (const classificationId of catalog.published_classification_ids) {
    if (publishedIds.has(classificationId)) {
      errors.push(`已发布分类投影重复：${classificationId}`);
    }
    publishedIds.add(classificationId);
    if (!ids.has(classificationId) && !legacyIds.has(classificationId)) {
      errors.push(
        `已发布分类投影无法在当前或旧版分类中找到：${classificationId}`,
      );
    }
  }
  return errors;
}

function nextClassificationId(
  classifications: readonly ResourceStage2ClassificationDefinition[],
) {
  const used = new Set(
    classifications.map((classification) => classification.classification_id),
  );
  let number = classifications.length + 1;
  while (used.has(`classification_${number}`)) number += 1;
  return `classification_${number}`;
}

export function ResourceStage2ClassificationEditor({
  catalog,
  busy = false,
  casState = "idle",
  casMessage = null,
  onChange,
  onValidate,
  onSave,
  onPublish,
}: ResourceStage2ClassificationEditorProps) {
  const [selectedId, setSelectedId] = useState(
    catalog.definitions[0]?.classification_id ?? null,
  );
  const [retirementTargetId, setRetirementTargetId] = useState("");
  const [retirementNote, setRetirementNote] = useState("由新版分类继续读取。");
  const previousIdentity = useRef(`${catalog.catalog_id}:${catalog.revision}`);
  const identity = `${catalog.catalog_id}:${catalog.revision}`;
  const errors = validateResourceStage2ClassificationCatalog(catalog);
  const selected =
    catalog.definitions.find(
      (classification) => classification.classification_id === selectedId,
    ) ?? null;
  const editable =
    !busy &&
    catalog.state === "draft" &&
    !["saving", "publishing", "published", "conflict"].includes(casState);
  const selectedEditable = editable && selected !== null;
  const publishedIds = new Set(catalog.published_classification_ids);
  const selectedPublished =
    selected !== null && publishedIds.has(selected.classification_id);
  const retirementTargets = catalog.definitions.filter(
    (definition) =>
      definition.classification_id !== selected?.classification_id,
  );

  useEffect(() => {
    if (previousIdentity.current === identity) return;
    previousIdentity.current = identity;
    setSelectedId(catalog.definitions[0]?.classification_id ?? null);
    setRetirementTargetId("");
  }, [catalog.definitions, identity]);

  function updateSelected(
    update: (
      classification: ResourceStage2ClassificationDefinition,
    ) => ResourceStage2ClassificationDefinition,
  ) {
    if (!selectedEditable || selected === null) return;
    onChange({
      ...catalog,
      definitions: catalog.definitions.map((classification) =>
        classification.classification_id === selected.classification_id
          ? update(classification)
          : classification,
      ),
    });
  }

  function addClassification() {
    if (!editable) return;
    const classificationId = nextClassificationId(catalog.definitions);
    onChange({
      ...catalog,
      definitions: [
        ...catalog.definitions,
        {
          classification_id: classificationId,
          display_name: "新分类",
          explanation: "说明该分类包含什么资源及其判断边界。",
        },
      ],
    });
    setSelectedId(classificationId);
  }

  function removeUnpublishedClassification() {
    if (!editable || selected === null || selectedPublished) return;
    const definitions = catalog.definitions.filter(
      (definition) =>
        definition.classification_id !== selected.classification_id,
    );
    onChange({ ...catalog, definitions });
    setSelectedId(definitions[0]?.classification_id ?? null);
  }

  function retirePublishedClassification() {
    if (
      !editable ||
      selected === null ||
      !selectedPublished ||
      retirementTargetId === "" ||
      retirementTargetId === selected.classification_id ||
      retirementNote.trim() === ""
    )
      return;
    const definitions = catalog.definitions.filter(
      (definition) =>
        definition.classification_id !== selected.classification_id,
    );
    onChange({
      ...catalog,
      definitions,
      legacy_mappings: [
        ...catalog.legacy_mappings.filter(
          (mapping) =>
            mapping.legacy_classification_id !== selected.classification_id,
        ),
        {
          legacy_classification_id: selected.classification_id,
          current_classification_id: retirementTargetId,
          note: retirementNote.trim(),
        },
      ],
    });
    setSelectedId(retirementTargetId);
    setRetirementTargetId("");
  }

  return (
    <section
      className="resource-stage2-classifications"
      aria-label="第二阶段分类目录编辑器"
      data-state={catalog.state}
    >
      <header className="resource-stage2-classifications__toolbar">
        <div>
          <Tags size={18} aria-hidden="true" />
          <strong>分类目录</strong>
          <span>草稿修订 {catalog.revision}</span>
        </div>
        <div>
          <button
            type="button"
            title="新增分类"
            aria-label="新增分类"
            disabled={!editable}
            onClick={addClassification}
            {...effectAttributes("press_feedback")}
          >
            <Plus size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void onValidate?.(
                resourceStage2ClassificationDraftPayload(catalog),
                errors,
              )
            }
            {...effectAttributes("press_feedback")}
          >
            <CheckCircle2 size={16} aria-hidden="true" />
            校验
          </button>
          <button
            type="button"
            disabled={!editable || onSave === undefined}
            onClick={() =>
              void onSave?.(
                resourceStage2ClassificationDraftPayload(catalog),
                catalog.revision,
              )
            }
            {...effectAttributes("press_feedback")}
          >
            <Save size={16} aria-hidden="true" />
            保存草稿
          </button>
          <button
            type="button"
            disabled={
              !editable ||
              onPublish === undefined ||
              errors.length > 0 ||
              casState === "conflict"
            }
            onClick={() =>
              void onPublish?.(
                resourceStage2ClassificationDraftPayload(catalog),
                catalog.revision,
              )
            }
            {...effectAttributes("press_feedback")}
          >
            <FileCheck2 size={16} aria-hidden="true" />
            发布
          </button>
        </div>
      </header>

      <div
        className="resource-stage2-classifications__status"
        data-cas-state={casState}
        role={
          casState === "error" || casState === "conflict" ? "alert" : "status"
        }
      >
        {casMessage ??
          (casState === "conflict"
            ? "分类目录修订已变化，请重新载入后再保存。"
            : `${errors.length} 个校验问题`)}
      </div>

      <div className="resource-stage2-classifications__body">
        <nav aria-label="分类列表">
          {catalog.definitions.map((classification) => (
            <button
              key={classification.classification_id}
              type="button"
              aria-current={
                classification.classification_id === selectedId
                  ? "true"
                  : undefined
              }
              data-compatibility="current"
              onClick={() => setSelectedId(classification.classification_id)}
              {...effectAttributes("press_feedback")}
            >
              <span>{classification.display_name}</span>
              <small>
                {publishedIds.has(classification.classification_id)
                  ? `已发布 v${catalog.published_version ?? "?"}`
                  : "新建草稿"}
              </small>
            </button>
          ))}
          {catalog.legacy_mappings.map((mapping) => (
            <div
              key={`legacy:${mapping.legacy_classification_id}`}
              data-compatibility="legacy"
              className="resource-stage2-classifications__legacy"
            >
              <span>{mapping.legacy_classification_id}</span>
              <small>旧版蓝色兼容 → {mapping.current_classification_id}</small>
            </div>
          ))}
        </nav>

        <div className="resource-stage2-classifications__properties">
          {selected === null ? (
            <p>选择或新增分类后编辑。</p>
          ) : (
            <>
              <label>
                <span>稳定 classificationId</span>
                <input
                  value={selected.classification_id}
                  readOnly={selectedPublished}
                  disabled={!selectedEditable}
                  onChange={(event) => {
                    const previousId = selected.classification_id;
                    const nextId = event.currentTarget.value;
                    onChange({
                      ...catalog,
                      definitions: catalog.definitions.map((classification) =>
                        classification.classification_id === previousId
                          ? { ...classification, classification_id: nextId }
                          : classification,
                      ),
                    });
                    setSelectedId(nextId);
                  }}
                />
              </label>
              <label>
                <span>分类名称</span>
                <input
                  value={selected.display_name}
                  disabled={!selectedEditable}
                  onChange={(event) =>
                    updateSelected((classification) => ({
                      ...classification,
                      display_name: event.currentTarget.value,
                    }))
                  }
                />
              </label>
              <label>
                <span>分类说明</span>
                <textarea
                  rows={5}
                  value={selected.explanation}
                  disabled={!selectedEditable}
                  onChange={(event) =>
                    updateSelected((classification) => ({
                      ...classification,
                      explanation: event.currentTarget.value,
                    }))
                  }
                />
              </label>
              <div className="resource-stage2-classifications__preview">
                <span>严格显示预览</span>
                <output>{resourceStage2ClassificationLabel(selected)}</output>
              </div>
              {selectedPublished ? (
                <div className="resource-stage2-classifications__retire">
                  <label>
                    <span>退役后映射到</span>
                    <select
                      value={retirementTargetId}
                      disabled={
                        !selectedEditable || retirementTargets.length === 0
                      }
                      onChange={(event) =>
                        setRetirementTargetId(event.currentTarget.value)
                      }
                    >
                      <option value="">选择当前分类</option>
                      {retirementTargets.map((target) => (
                        <option
                          key={target.classification_id}
                          value={target.classification_id}
                        >
                          {resourceStage2ClassificationLabel(target)}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label>
                    <span>兼容说明</span>
                    <input
                      value={retirementNote}
                      disabled={!selectedEditable}
                      onChange={(event) =>
                        setRetirementNote(event.currentTarget.value)
                      }
                    />
                  </label>
                  <button
                    type="button"
                    disabled={!selectedEditable || retirementTargetId === ""}
                    onClick={retirePublishedClassification}
                    {...effectAttributes("press_feedback")}
                  >
                    退役并建立映射
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  disabled={!selectedEditable}
                  onClick={removeUnpublishedClassification}
                  {...effectAttributes("press_feedback")}
                >
                  <Trash2 size={16} aria-hidden="true" />
                  删除未发布分类
                </button>
              )}
            </>
          )}
        </div>
      </div>

      {errors.length === 0 ? null : (
        <div className="resource-stage2-classifications__errors" role="alert">
          <ul>
            {errors.map((error) => (
              <li key={error}>{error}</li>
            ))}
          </ul>
        </div>
      )}
    </section>
  );
}
