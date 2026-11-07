import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  parseResourceStage2SettingsSnapshot,
  type ResourceStage2SettingsSnapshot,
  ResourceStage2SettingsView,
} from "../src/components/resources/resource-stage2-settings-view.js";
import { createResourceStage2PipelineDraftFixture } from "./resource-stage2-test-fixtures.js";

const classifications = [
  ["resource.document", "文档"],
  ["resource.game", "游戏"],
  ["resource.image", "图像"],
  ["resource.music", "音乐"],
  ["resource.software", "软件"],
  ["resource.video", "视频"],
] as const;

function snapshot(): ResourceStage2SettingsSnapshot {
  return {
    classification_source: "stage1_shared_scheme",
    stage1_scheme_revision: 12,
    stage1_classifications: classifications.map(
      ([classificationId, displayName]) => ({
        classification_id: classificationId,
        display_name: displayName,
        explanation: `${displayName}分类的第一阶段正式解释。`,
      }),
    ),
    pipelines: {
      generation: 3,
      additional_prompt: "统一使用简体中文。",
      bindings: classifications.map(([classificationId], index) => ({
        classification_id: classificationId,
        pipeline_id: `stage2.pipeline.${index + 1}`,
        pipeline_version: 3,
      })),
      pipelines: classifications.map(
        ([classificationId, displayName], index) => {
          const pipeline =
            createResourceStage2PipelineDraftFixture(classificationId);
          return {
            pipeline_id: `stage2.pipeline.${index + 1}`,
            versions: [
              {
                ...pipeline,
                display_name: `${displayName}信息索引管道`,
                output_manifest: {
                  ...pipeline.output_manifest,
                  classification_definitions: [
                    {
                      classification_id: classificationId,
                      display_name: displayName,
                      explanation: `${displayName}分类的旧管道说明。`,
                    },
                  ],
                },
              },
            ],
          };
        },
      ),
    },
    coverage_complete: true,
    pending_review_count: 2,
  };
}

test("renders six exact bindings and the selected pipeline node design", () => {
  const html = renderToStaticMarkup(
    <ResourceStage2SettingsView
      snapshot={snapshot()}
      error={null}
      onRetry={() => undefined}
      onOpenStage1Classifications={() => undefined}
      onSaveAdditionalPrompt={() => undefined}
    />,
  );

  assert.match(html, /6\/6 分类已绑定/);
  for (const [classificationId, displayName] of classifications) {
    assert.match(html, new RegExp(classificationId.replace(".", "\\.")));
    assert.match(html, new RegExp(displayName));
  }
  assert.match(html, /追加提示词/);
  assert.match(html, /统一使用简体中文/);
  assert.match(html, /完整任务提示词/);
  assert.match(html, /发送提示词预览/);
  assert.match(html, /原名：\{original_title\}/);
  assert.match(html, /submit_stage2_node_result/);
  assert.match(html, /get_content/);
  assert.match(html, /MediaWiki Action API/);
  assert.doesNotMatch(html, /旧最终核查|最终核查后|管道只读/);
  assert.doesNotMatch(
    html,
    /节点库|画布|端口|base_revision|current_revision|finalize|方案修订|管道代次/,
  );
});

test("renders honest loading and error states", () => {
  const loading = renderToStaticMarkup(
    <ResourceStage2SettingsView
      snapshot={null}
      error={null}
      onRetry={() => undefined}
      onOpenStage1Classifications={() => undefined}
    />,
  );
  assert.match(loading, /正在读取第二阶段设置与分类管道/);

  const failed = renderToStaticMarkup(
    <ResourceStage2SettingsView
      snapshot={null}
      error="目录读取失败"
      onRetry={() => undefined}
      onOpenStage1Classifications={() => undefined}
    />,
  );
  assert.match(failed, /目录读取失败/);
  assert.match(failed, /重新加载/);
});

test("validates the nested prompt, node and tool presentation payload", () => {
  const valid = snapshot() as unknown as Record<string, unknown>;
  const catalog = valid.pipelines as Record<string, unknown>;
  const validEntries = catalog.pipelines as Array<Record<string, unknown>>;
  const validVersions = validEntries[0]?.versions as Array<
    Record<string, unknown>
  >;
  const validNodes = validVersions[0]?.nodes as Array<Record<string, unknown>>;
  delete validNodes[0]?.required_features;
  assert.equal(
    parseResourceStage2SettingsSnapshot(valid)?.stage1_classifications.length,
    6,
  );
  assert.equal(
    parseResourceStage2SettingsSnapshot(valid)?.pending_review_count,
    2,
  );
  assert.equal(parseResourceStage2SettingsSnapshot({}), null);

  const malformedPendingCount = structuredClone(valid);
  malformedPendingCount.pending_review_count = -1;
  assert.equal(
    parseResourceStage2SettingsSnapshot(malformedPendingCount),
    null,
  );

  const malformed = structuredClone(valid);
  const pipelineCatalog = malformed.pipelines as Record<string, unknown>;
  const entries = pipelineCatalog.pipelines as Array<Record<string, unknown>>;
  const versions = entries[0]?.versions as Array<Record<string, unknown>>;
  const firstVersion = versions[0];
  assert.ok(firstVersion);
  firstVersion.prompts = [{ prompt_entry_id: "missing-task" }];
  assert.equal(parseResourceStage2SettingsSnapshot(malformed), null);
});
