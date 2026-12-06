import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import {
  type ResourceStage2ClassificationCatalogEditorModel,
  ResourceStage2ClassificationEditor,
  resourceStage2ClassificationDraftPayload,
  resourceStage2ClassificationLabel,
  resourceStage2PublishedClassificationOptions,
  validateResourceStage2ClassificationCatalog,
} from "../src/components/resources/resource-stage2-classification-editor.js";

const catalog: ResourceStage2ClassificationCatalogEditorModel = {
  catalog_id: "resource_classifications",
  revision: 6,
  published_version: 5,
  state: "draft",
  updated_by_run_id: "run-authoring-1",
  published_classification_ids: ["resource.article"],
  definitions: [
    {
      classification_id: "resource.article",
      display_name: "文章",
      explanation: "以长篇文字为主要内容",
    },
    {
      classification_id: "resource.video",
      display_name: "视频",
      explanation: "以连续影像为主要内容",
    },
  ],
  legacy_mappings: [
    {
      legacy_classification_id: "resource.old_note",
      current_classification_id: "resource.article",
      note: "旧笔记按文章继续读取。",
    },
    {
      legacy_classification_id: "legacy.unknown",
      current_classification_id: "resource.article",
      note: "旧分类按文章继续读取。",
    },
  ],
};

test("classification editor keeps stable IDs and strict label previews", () => {
  const html = renderToStaticMarkup(
    <ResourceStage2ClassificationEditor
      catalog={catalog}
      onChange={() => undefined}
      onValidate={() => undefined}
      onSave={() => undefined}
      onPublish={() => undefined}
    />,
  );

  assert.match(html, /aria-label="第二阶段分类目录编辑器"/);
  assert.match(html, />稳定 classificationId</);
  assert.match(html, /readOnly=""[^>]*value="resource.article"/);
  assert.match(html, />严格显示预览</);
  assert.match(html, />文章：以长篇文字为主要内容</);
  assert.match(html, /data-compatibility="legacy"/);
  assert.match(html, />退役并建立映射</);
  assert.equal(
    resourceStage2ClassificationLabel(
      catalog.definitions[0] ?? {
        display_name: "",
        explanation: "",
      },
    ),
    "文章：以长篇文字为主要内容",
  );
});

test("only active published classifications are exported for other stages", () => {
  assert.deepEqual(resourceStage2PublishedClassificationOptions(catalog), [
    {
      classification_id: "resource.article",
      label: "文章：以长篇文字为主要内容",
    },
  ]);
  assert.deepEqual(
    Object.keys(resourceStage2ClassificationDraftPayload(catalog)),
    ["revision", "definitions", "legacy_mappings", "updated_by_run_id"],
  );
});

test("classification validation rejects duplicate or malformed stable IDs", () => {
  assert.deepEqual(validateResourceStage2ClassificationCatalog(catalog), []);
  const invalid: ResourceStage2ClassificationCatalogEditorModel = {
    ...catalog,
    definitions: [
      ...catalog.definitions,
      {
        classification_id: "resource.article",
        display_name: "重复",
        explanation: "重复 ID",
      },
      {
        classification_id: "Bad ID",
        display_name: "错误\n名称",
        explanation: "格式错误",
      },
    ],
  };
  const errors = validateResourceStage2ClassificationCatalog(invalid);
  assert.ok(errors.some((error) => error.includes("分类 ID 重复")));
  assert.ok(errors.some((error) => error.includes("格式无效")));
  assert.ok(errors.some((error) => error.includes("名称不能换行")));
});

test("legacy mappings stay readable without weakening current definitions", () => {
  const compatible: ResourceStage2ClassificationCatalogEditorModel = {
    ...catalog,
    definitions: [catalog.definitions[0]!],
    legacy_mappings: [
      {
        legacy_classification_id: "resource.old_video",
        current_classification_id: "resource.article",
        note: "旧视频按文章继续读取。",
      },
    ],
  };
  assert.deepEqual(validateResourceStage2ClassificationCatalog(compatible), []);
});

test("retired published classifications remain valid only as blue legacy mappings", () => {
  const retired: ResourceStage2ClassificationCatalogEditorModel = {
    ...catalog,
    definitions: [catalog.definitions[1]!],
    legacy_mappings: [
      ...catalog.legacy_mappings.map((mapping) => ({
        ...mapping,
        current_classification_id: "resource.video",
      })),
      {
        legacy_classification_id: "resource.article",
        current_classification_id: "resource.video",
        note: "文章分类退役后按视频分类继续读取。",
      },
    ],
  };
  assert.deepEqual(validateResourceStage2ClassificationCatalog(retired), []);
  assert.deepEqual(resourceStage2PublishedClassificationOptions(retired), []);
  const html = renderToStaticMarkup(
    <ResourceStage2ClassificationEditor
      catalog={retired}
      onChange={() => undefined}
    />,
  );
  assert.match(html, /data-compatibility="legacy"/);
  assert.match(html, /resource\.article/);
});

test("published classification projection cannot contain duplicates or orphan IDs", () => {
  const invalid: ResourceStage2ClassificationCatalogEditorModel = {
    ...catalog,
    published_classification_ids: ["missing", "missing"],
  };
  const errors =
    validateResourceStage2ClassificationCatalog(invalid).join("\n");
  assert.match(errors, /已发布分类投影重复/);
  assert.match(errors, /已发布分类投影无法在当前或旧版分类中找到/);
});

test("classification CAS conflict disables publish", () => {
  const html = renderToStaticMarkup(
    <ResourceStage2ClassificationEditor
      catalog={catalog}
      casState="conflict"
      onChange={() => undefined}
      onSave={() => undefined}
      onPublish={() => undefined}
    />,
  );
  assert.match(html, /data-cas-state="conflict"/);
  assert.match(html, /分类目录修订已变化/);
  assert.match(html, /<button[^>]*disabled=""[^>]*><svg[^>]*>.*?发布/s);
});

test("published read-only classification view freezes editing", () => {
  const html = renderToStaticMarkup(
    <ResourceStage2ClassificationEditor
      catalog={{ ...catalog, state: "published_read_only" }}
      onChange={() => undefined}
      onSave={() => undefined}
      onPublish={() => undefined}
    />,
  );
  assert.match(html, /data-state="published_read_only"/);
  assert.match(html, /<input[^>]*disabled=""[^>]*value="文章"/);
  assert.match(html, /<button[^>]*disabled=""[^>]*><svg[^>]*>.*?发布/s);
});
