import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { ResourceIndexPipelineCatalog } from "../../../.tmp/yichen-contracts/index.js";

import {
  createResourcePipelineClassificationDraft,
  ResourcePipelineView,
  resourcePipelineClassificationDraftErrors,
  resourcePipelineClassificationDrafts,
  resourcePipelineSelectionKey,
} from "../src/components/resources/resource-pipeline-view.js";

test("pipeline registry rejections remain visible with file name and stable code", () => {
  const catalog = {
    generation: 1,
    pipelines: [],
    compiled_plans: [],
    registry_diagnostics: [
      {
        file_name: "broken.pipeline.json",
        code: "resource.index_pipeline_definition_invalid",
      },
    ],
  } as ResourceIndexPipelineCatalog;

  const html = renderToStaticMarkup(
    <ResourcePipelineView catalog={catalog} onBack={() => undefined} />,
  );

  assert.match(html, />部分管道文件未载入</);
  assert.match(html, /broken\.pipeline\.json/);
  assert.match(html, /resource\.index_pipeline_definition_invalid/);
});

test("pipeline selection distinguishes coexisting package and pipeline versions", () => {
  const versionOne = resourcePipelineSelectionKey({
    package_id: "user.resource.dataset",
    package_version: 1,
    pipeline_id: "user.resource.pipeline.dataset",
    pipeline_version: 1,
  });
  const versionTwo = resourcePipelineSelectionKey({
    package_id: "user.resource.dataset",
    package_version: 2,
    pipeline_id: "user.resource.pipeline.dataset",
    pipeline_version: 2,
  });

  assert.notEqual(versionOne, versionTwo);
});

test("pipeline editor keeps the canvas and moves classification and node information left", () => {
  const catalog = pipelineCatalogFixture();
  const html = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={catalog}
      classifications={resourcePipelineClassificationDrafts(catalog)}
      busy={false}
      onDraftChange={() => undefined}
      onSave={() => undefined}
      onOpenPromptSettings={() => undefined}
      onBack={() => undefined}
    />,
  );

  assert.match(html, /aria-label="新建分类"/);
  assert.match(html, /aria-label="删除当前分类"/);
  assert.match(html, /aria-label="保存分类目录"/);
  assert.match(html, />分类 ID</);
  assert.match(html, />分类名称</);
  assert.match(html, />分类解释</);
  assert.match(html, /该解释会动态引用到各阶段的标准提示词/);
  assert.match(html, />管道信息</);
  assert.match(html, />节点详情</);
  assert.match(html, /class="resource-pipeline__canvas"/);
  assert.match(html, /title="返回索引设置"/);
  assert.match(html, /aria-label="返回索引设置"/);
  assert.match(html, />提示词设置</);
  assert.doesNotMatch(html, /返回资源列表/);
  assert.ok(
    html.indexOf("resource-pipeline__sidebar") <
      html.indexOf("resource-pipeline__canvas-scroll"),
  );
  assert.doesNotMatch(html, /resource-pipeline__detail"/);
});

test("pipeline stages and conditional branches come from edges and activation profiles", () => {
  const catalog = pipelineCatalogFixture();
  const html = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={catalog}
      classifications={resourcePipelineClassificationDrafts(catalog)}
      onBack={() => undefined}
    />,
  );

  assert.match(html, />主线</);
  assert.match(html, />条件支线</);
  assert.match(html, />阶段 1</);
  assert.match(html, />阶段 2</);
  assert.match(html, /研究索引时执行/);
  assert.match(html, /检索并核对文档身份/);
  assert.doesNotMatch(html, />resource\.index\.search_document_identity</);
});

test("game and software pipelines keep distinct labels despite sharing one category", () => {
  const catalog = pipelineCatalogFixture();
  const base = catalog.pipelines[0];
  assert.ok(base);
  const splitCatalog = {
    ...catalog,
    pipelines: [
      {
        ...base,
        pipeline_id: "resource.index_pipeline.game",
        category: "software_game" as const,
        applicability: {
          classification_id: "resource.game",
          display_name: "Game",
          description: "Interactive digital games.",
        },
      },
      {
        ...base,
        pipeline_id: "resource.index_pipeline.software_game",
        pipeline_version: 2,
        category: "software_game" as const,
        applicability: {
          classification_id: "resource.software",
          display_name: "Software",
          description: "Non-game software packages.",
        },
      },
    ],
    compiled_plans: [],
  } satisfies ResourceIndexPipelineCatalog;
  const classifications = resourcePipelineClassificationDrafts(splitCatalog);
  const gameClassification = classifications[0];
  const softwareClassification = classifications[1];
  assert.ok(gameClassification);
  assert.ok(softwareClassification);
  const gameHtml = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={splitCatalog}
      classifications={classifications}
      onBack={() => undefined}
    />,
  );
  const softwareHtml = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={splitCatalog}
      classifications={[softwareClassification, gameClassification]}
      onBack={() => undefined}
    />,
  );

  assert.match(gameHtml, /游戏索引管道/);
  assert.match(softwareHtml, /软件索引管道/);
  assert.doesNotMatch(`${gameHtml}${softwareHtml}`, /软件与游戏索引管道/);
});

test("classification without a pipeline is explicit and remains saveable", () => {
  const catalog = pipelineCatalogFixture();
  const draft = [
    {
      classification_id: "resource.notes",
      display_name: "笔记",
      explanation: "个人或项目笔记，不要求绑定领域管道。",
    },
  ] as const;
  const html = renderToStaticMarkup(
    <ResourcePipelineView
      catalog={catalog}
      classifications={draft}
      busy={false}
      onDraftChange={() => undefined}
      onSave={() => undefined}
      onBack={() => undefined}
    />,
  );

  assert.match(
    html,
    /当前分类尚未绑定管道。分类仍可保存，但不能运行后续分类管道/,
  );
  assert.match(html, /aria-label="保存分类目录"/);
  assert.doesNotMatch(html, /aria-label="保存分类目录"[^>]*disabled/);
});

test("classification draft helpers choose the newest pipeline and validate unsafe edits", () => {
  const catalog = pipelineCatalogFixture();
  const [older] = catalog.pipelines;
  assert.ok(older);
  const newer = {
    ...older,
    package_version: 2,
    pipeline_version: 2,
    display_name: "文档信息管道 2",
    applicability: {
      ...older.applicability,
      display_name: "文档（新版）",
    },
  };
  const drafts = resourcePipelineClassificationDrafts({
    ...catalog,
    pipelines: [older, newer],
  });

  assert.equal(drafts.length, 1);
  assert.equal(drafts[0]?.display_name, "文档（新版）");

  const created = createResourcePipelineClassificationDraft(drafts);
  assert.match(created.classification_id, /^resource\.custom_/);

  const errors = resourcePipelineClassificationDraftErrors([
    {
      classification_id: "Bad ID",
      display_name: "",
      explanation: "",
    },
    {
      classification_id: "resource.valid",
      display_name: "有效分类",
      explanation: "有效解释",
    },
    {
      classification_id: "resource.valid",
      display_name: "重复分类",
      explanation: "另一个解释",
    },
  ]);
  assert.match(errors.join("\n"), /分类 ID 只能使用/);
  assert.match(errors.join("\n"), /分类名称不能为空/);
  assert.match(errors.join("\n"), /分类解释不能为空/);
  assert.match(errors.join("\n"), /分类 ID 与另一个分类重复/);
});

function pipelineCatalogFixture(): ResourceIndexPipelineCatalog {
  return {
    generation: 4,
    pipelines: [
      {
        schema_version: 1,
        package_id: "user.resource.document",
        package_version: 1,
        pipeline_version: 1,
        pipeline_id: "user.resource.pipeline.document",
        role: "resource_item",
        category: "document_text",
        applicability: {
          classification_id: "resource.document",
          display_name: "文档",
          description: "以文本阅读和研究为主要用途的文档资源。",
        },
        default_profile_id: "quick",
        profiles: [
          {
            profile_id: "quick",
            display_name: "Quick",
            description: "Local facts.",
            audience_ids: ["general"],
          },
          {
            profile_id: "research",
            display_name: "Research",
            description: "Facts plus external evidence.",
            audience_ids: ["researcher"],
          },
        ],
        display_name: "文档信息管道",
        description: "提取文档事实并建立信息索引。",
        entry_node_id: "read_folder_snapshot",
        terminal_node_id: "commit_index_package",
        nodes: [
          {
            node_id: "read_folder_snapshot",
            kind: "script",
            title: "读取文件夹",
            description: "读取已经确认的资源项边界。",
            operation: "resource.read_folder",
            input_ports: [],
            output_ports: [
              {
                port_id: "snapshot",
                data_kind: "folder_snapshot",
                allow_multiple: false,
              },
            ],
            execution_binding: null,
            max_output_tokens: null,
            capability_hints: [],
            activation_profiles: [],
            field_contracts: [],
          },
          {
            node_id: "search_document_identity",
            kind: "llm",
            title: "Search bibliographic identity",
            description: "Search stable bibliographic sources.",
            operation: "resource.index.search_document_identity",
            input_ports: [
              {
                port_id: "snapshot",
                data_kind: "folder_snapshot",
                allow_multiple: false,
              },
            ],
            output_ports: [
              {
                port_id: "snapshot",
                data_kind: "folder_snapshot",
                allow_multiple: false,
              },
            ],
            execution_binding: { kind: "use_default" },
            max_output_tokens: null,
            capability_hints: ["network_search"],
            activation_profiles: ["research"],
            field_contracts: [],
          },
          {
            node_id: "commit_index_package",
            kind: "commit",
            title: "写入索引",
            description: "写入完成的信息索引。",
            operation: "resource.commit",
            input_ports: [
              {
                port_id: "snapshot",
                data_kind: "folder_snapshot",
                allow_multiple: false,
              },
            ],
            output_ports: [],
            execution_binding: null,
            max_output_tokens: null,
            capability_hints: [],
            activation_profiles: [],
            field_contracts: [],
          },
        ],
        edges: [
          {
            from_node: "read_folder_snapshot",
            from_port: "snapshot",
            to_node: "search_document_identity",
            to_port: "snapshot",
          },
          {
            from_node: "search_document_identity",
            from_port: "snapshot",
            to_node: "commit_index_package",
            to_port: "snapshot",
          },
          {
            from_node: "read_folder_snapshot",
            from_port: "snapshot",
            to_node: "commit_index_package",
            to_port: "snapshot",
          },
        ],
      },
    ],
    compiled_plans: [],
    registry_diagnostics: [],
  } as ResourceIndexPipelineCatalog;
}
