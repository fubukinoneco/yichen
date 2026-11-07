import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import {
  LOCAL_RESOURCE_OVERVIEW_COLUMNS,
  LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS,
  type LocalResourceOverviewPackage,
  type LocalResourceOverviewRow,
  LocalResourceOverviewTable,
  parseLocalResourceOverviewColumns,
} from "../src/components/resources/local-resource-overview-table.js";

function row(
  entryId: string,
  resourceId: number,
  itemId: string | null,
  name: string,
): LocalResourceOverviewRow {
  return {
    entryId,
    resourceId,
    itemId,
    packageName: `包 ${resourceId}`,
    containment: itemId === null ? "" : "正文",
    iconDescriptor: null,
    name,
    responsible: "责任主体",
    summary: "简介",
    tags: "标签",
    version: "1.0",
    series: "系列",
    encyclopedia: "百科正文",
    comment: "标题：评论；评论作者：作者；正文预览：评论正文",
    academicAssessment:
      "标题：学术评价；学术评价作者：研究者；正文预览：评价正文",
    originalTitle: "Original",
    translatedTitles: "译名",
    aliases: "旧称",
    category: "text",
    releaseTime: "2026",
    publicIdentifiers: "ISBN 1",
    size: "1 KB",
    modified: "",
    formats: "text/plain",
    source: "source.txt",
    boundary: "single_file",
    imageSpec: "",
    audioSpec: "",
    videoSpec: "",
    documentSpec: "1 页",
    archiveSpec: "",
    softwareSpec: "",
    diskLocation: "C:\\resources",
    indexingNote: "",
    statusLabel: "事实索引完成",
    tone: "normal",
  };
}

test("local overview defaults to the approved ten columns and preserves an explicit empty choice", () => {
  assert.deepEqual(LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS, [
    "package",
    "containment",
    "icon",
    "name",
    "responsible",
    "summary",
    "tags",
    "version",
    "series",
    "view",
  ]);
  assert.deepEqual(parseLocalResourceOverviewColumns(null), [
    ...LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS,
  ]);
  assert.deepEqual(parseLocalResourceOverviewColumns("[]"), []);
  for (const id of [
    "encyclopedia",
    "comment",
    "academicAssessment",
    "imageSpec",
    "audioSpec",
    "videoSpec",
    "documentSpec",
    "archiveSpec",
    "softwareSpec",
  ]) {
    assert.equal(
      LOCAL_RESOURCE_OVERVIEW_COLUMNS.find((column) => column.id === id)
        ?.defaultVisible,
      false,
    );
  }
});

test("local overview renders one package row group without flattening its items", () => {
  const packages: readonly LocalResourceOverviewPackage[] = [
    {
      entryId: "entry-a",
      packageName: "包 1",
      rows: [
        row("entry-a", 1, "item-a", "甲"),
        row("entry-a", 1, "item-b", "乙"),
      ],
    },
    {
      entryId: "entry-empty",
      packageName: "空包",
      rows: [row("entry-empty", 2, null, "")],
    },
  ];
  const html = renderToStaticMarkup(
    <LocalResourceOverviewTable
      packages={packages}
      preferenceScope="test"
      loading={false}
      error={null}
      onView={() => undefined}
    />,
  );

  assert.match(html, /scope="rowgroup" row(?:S|s)pan="2">包 1/);
  assert.match(
    html,
    /class="resource-manager__item-row--normal" title="事实索引完成" data-resource-level="item" data-parent-entry-id="entry-a"/,
  );
  assert.match(
    html,
    /data-resource-level="package" data-parent-entry-id="entry-empty"/,
  );
  const headers = [
    "资源包",
    "逻辑属",
    "资源项图标",
    "资源项名称",
    "责任主体",
    "简介",
    "标签",
    "版本",
    "所属系列",
    "查看按钮",
  ].map((label) => html.indexOf(`>${label}</th>`));
  assert.ok(headers.every((position) => position >= 0));
  assert.deepEqual(
    headers,
    [...headers].sort((left, right) => left - right),
  );
  assert.doesNotMatch(html, />刷新</);
});
