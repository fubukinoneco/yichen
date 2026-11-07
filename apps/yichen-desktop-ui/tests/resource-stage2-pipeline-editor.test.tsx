import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import {
  ResourceStage2PipelineEditor,
  resourceStage2NodeToolApiRows,
  resourceStage2PromptForNode,
  resourceStage2PromptPreview,
  resourceStage2VisibleNodes,
} from "../src/components/resources/resource-stage2-pipeline-editor.js";
import { createResourceStage2PipelineDraftFixture } from "./resource-stage2-test-fixtures.js";

test("builds the complete prompt from three identity fields and one node task", () => {
  assert.equal(
    resourceStage2PromptPreview("查找并填写标签。", "统一使用简体中文。"),
    [
      "## 资源身份",
      "原名：{original_title}",
      "作者或责任主体：{responsible_entities}",
      "版本：{edition_or_version}",
      "",
      "## 本节点任务",
      "查找并填写标签。",
      "",
      "## 追加要求",
      "统一使用简体中文。",
    ].join("\n"),
  );
  assert.doesNotMatch(
    resourceStage2PromptPreview("查找并填写标签。"),
    /## 追加要求|upstream|base_revision|current_revision|finalize/,
  );
});

test("keeps node order while removing the retired whole-row verifier", () => {
  const pipeline = createResourceStage2PipelineDraftFixture();
  assert.deepEqual(
    resourceStage2VisibleNodes(pipeline.nodes).map((node) => node.node_id),
    ["input", "tags", "encyclopedia", "complete"],
  );
  const encyclopedia = pipeline.nodes.find(
    (node) => node.node_id === "encyclopedia",
  );
  assert.ok(encyclopedia);
  assert.match(
    resourceStage2PromptForNode(pipeline, encyclopedia)?.goal ?? "",
    /百度百科候选与详情 API/,
  );
});

test("shows only real declared capabilities plus the bound result tool", () => {
  const pipeline = createResourceStage2PipelineDraftFixture();
  const encyclopedia = pipeline.nodes.find(
    (node) => node.node_id === "encyclopedia",
  );
  const input = pipeline.nodes.find((node) => node.node_id === "input");
  assert.ok(encyclopedia);
  assert.ok(input);
  assert.deepEqual(
    resourceStage2NodeToolApiRows(encyclopedia).map((row) => row.toolId),
    [
      "web_search",
      "search_baidu_baike",
      "read_baidu_baike",
      "search_wikipedia",
      "read_wikipedia_page",
      "read_web_page_full",
      "submit_stage2_node_result",
    ],
  );
  assert.deepEqual(
    resourceStage2NodeToolApiRows({
      ...encyclopedia,
      node_id: "comment-review",
    }).map((row) => row.toolId),
    ["web_search", "read_web_page_full", "submit_stage2_node_result"],
  );
  assert.deepEqual(resourceStage2NodeToolApiRows(input), []);
});

test("renders an ordered, readable node design with task and API details", () => {
  const pipeline = createResourceStage2PipelineDraftFixture();
  const classification = pipeline.output_manifest.classification_definitions[0];
  assert.ok(classification);
  const html = renderToStaticMarkup(
    <ResourceStage2PipelineEditor
      pipelineId="stage2.document"
      pipeline={pipeline}
      classification={classification}
      additionalPrompt="统一使用简体中文。"
    />,
  );

  assert.match(html, /完整任务提示词/);
  assert.match(html, /发送提示词预览/);
  assert.match(html, /## 资源身份/);
  assert.match(html, /原名：\{original_title\}/);
  assert.match(html, /作者或责任主体：\{responsible_entities\}/);
  assert.match(html, /版本：\{edition_or_version\}/);
  assert.match(html, /## 本节点任务/);
  assert.match(html, /## 追加要求/);
  assert.match(html, /统一使用简体中文/);
  assert.match(html, /submit_stage2_node_result/);
  assert.match(html, /web_search/);
  assert.match(html, /search_baidu_baike/);
  assert.match(html, /read_baidu_baike/);
  assert.match(html, /search_wikipedia/);
  assert.match(html, /read_wikipedia_page/);
  assert.match(html, /read_web_page_full/);
  assert.match(html, /get_list_by_title/);
  assert.match(html, /MediaWiki Action API/);
  assert.match(html, /LLM 工作台/);
  assert.match(html, /脚本工具/);
  assert.doesNotMatch(html, /旧最终核查|旧的整行核查任务/);
  assert.doesNotMatch(
    html,
    /节点库|画布|端口|base_revision|current_revision|finalize|草稿修订/,
  );
});

test("uses one local task draft with an explicit save command", () => {
  const pipeline = createResourceStage2PipelineDraftFixture();
  const html = renderToStaticMarkup(
    <ResourceStage2PipelineEditor
      pipelineId="stage2.document"
      pipeline={pipeline}
      onTaskTemplateChange={() => undefined}
    />,
  );
  assert.equal((html.match(/完整任务提示词<\/strong>/g) ?? []).length, 2);
  assert.equal((html.match(/<textarea/g) ?? []).length, 2);
  assert.equal((html.match(/保存本节点提示词/g) ?? []).length, 2);
  assert.equal((html.match(/恢复当前任务提示词/g) ?? []).length, 2);
  assert.doesNotMatch(html, /方法指导|额外要求/);
});
