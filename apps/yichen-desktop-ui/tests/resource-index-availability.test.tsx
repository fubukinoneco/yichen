import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  ResourceIndexReviewPage,
  ResourceManagerView,
} from "../src/components/resources/resource-manager-view.js";
import { ResourcePipelineView } from "../src/components/resources/resource-pipeline-view.js";
import { ResourceStage2ReviewSheetView } from "../src/components/resources/resource-stage2-review-sheet-controller.js";

function renderedButton(html: string, label: string): string {
  const button = html.match(/<button\b[^>]*>.*?<\/button>/gsu)?.find(
    (candidate) => candidate.endsWith(`>${label}</button>`) ||
      candidate.includes(`aria-label="${label}"`),
  );
  assert.ok(button, label);
  return button;
}

test("production resource views distinguish the new second step from inactive legacy commands", () => {
  const local = renderToStaticMarkup(<ResourceManagerView initialPage="table" />);
  assert.match(renderedButton(local, "信息索引"), /\bdisabled=""/u);
  assert.match(renderedButton(local, "重新索引资源项信息"), /\bdisabled=""/u);
  assert.match(local, /当前宿主未接入新版信息索引/u);
  assert.doesNotMatch(local, />开始(?:事实|信息)索引</u);

  const database = renderToStaticMarkup(<ResourceManagerView initialPage="knowledge" />);
  for (const label of ["开始索引", "重建索引"]) {
    assert.match(renderedButton(database, label), /\bdisabled=""/u);
  }
  assert.match(database, /数据库索引已停用/u);
  assert.match(database, /既有切片与查询仍可查看/u);
});

test("historical classification catalog remains readable without enabling its editor", () => {
  const html = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={{ generation: 1, pipelines: [], compiled_plans: [], registry_diagnostics: [] }}
      classifications={[{
        classification_id: "resource.document",
        display_name: "历史文档分类",
        explanation: "历史分类说明",
      }]}
      readOnly
      onSave={() => assert.fail("a historical catalog cannot be saved")}
      onOpenPromptSettings={() => assert.fail("legacy prompts cannot be opened")}
      onBack={() => undefined}
    />,
  );
  for (const label of ["新建分类", "删除当前分类", "保存分类目录"]) {
    assert.match(renderedButton(html, label), /\bdisabled=""/u);
  }
  assert.match(html, /历史文档分类/u);
  assert.match(html, /历史分类说明/u);
  assert.doesNotMatch(html, />提示词设置</u);
});

test("historical review sheets do not offer save or approval, but can be read and reloaded", () => {
  const unexpected = () => assert.fail("historical review mutations are disabled");
  const facts = renderToStaticMarkup(
    <ResourceIndexReviewPage
      stage="facts"
      units={[]}
      draft={new Map()}
      busy={false}
      error={null}
      notice={null}
      readOnly
      rerunDisabledReason="历史事实审核只读"
      onStageChange={() => undefined}
      onBack={() => undefined}
      onView={() => undefined}
      onClassificationDraftChange={unexpected}
      onFieldDraftChange={unexpected}
      onSubmitDraft={unexpected}
    />,
  );
  assert.match(facts, /既有审核记录只读/u);
  assert.match(renderedButton(facts, "保存审核结果"), /\bdisabled=""/u);
  assert.match(renderedButton(facts, "AI 重新填写本阶段"), /\bdisabled=""/u);

  const information = renderToStaticMarkup(
    <ResourceStage2ReviewSheetView
      rows={[]}
      truncated={false}
      loading={false}
      busy={false}
      loadError=""
      cellErrors={{}}
      approvalErrors={{}}
      readOnly
      onReload={() => undefined}
      onSaveCell={async () => unexpected()}
      onApprove={unexpected}
    />,
  );
  assert.match(information, /data-approval-eligible="false"/u);
  assert.match(renderedButton(information, "批准第二阶段表"), /\bdisabled=""/u);
  assert.doesNotMatch(renderedButton(information, "刷新审查表"), /\bdisabled=""/u);
});
