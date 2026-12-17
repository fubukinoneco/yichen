import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import { localOverviewDiskFolder, localOverviewFolderLabels } from "../src/components/resources/local-resource-catalog-presentation.js";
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
    iconDescriptor: null,
    name,
    catalogTitle: "规范命名",
    responsible: "责任主体",
    summary: "简介",
    tags: ["标签"],
    catalogNames: "规范命名",
    materials: 0,
    notes: "",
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
    diskFolder: itemId === null ? null : `C:\\resources\\${itemId}`,
    modified: "2026-12-09 12:06",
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

test("local overview migrates its version preference to modified time and removes series", () => {
  assert.deepEqual(LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS, [
    "package",
    "containment",
    "icon",
    "name",
    "responsible",
    "summary",
    "tags",
    "modified",
    "view",
  ]);
  assert.deepEqual(parseLocalResourceOverviewColumns(null), [
    ...LOCAL_RESOURCE_OVERVIEW_DEFAULT_COLUMNS,
  ]);
  assert.deepEqual(parseLocalResourceOverviewColumns("[]"), []);
  assert.deepEqual(parseLocalResourceOverviewColumns('["version","modified","series"]'), ["modified"]);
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
      logicalFolder: "文档 / 作品",
      rows: [
        row("entry-a", 1, "item-a", "甲"),
        row("entry-a", 1, "item-b", "乙"),
      ],
    },
    {
      entryId: "entry-empty",
      packageName: "空包",
      logicalFolder: null,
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
  assert.match(html, /data-column="containment"><span[^>]+title="C:\\resources\\item-a">/);
  assert.match(html, /title="C:\\resources\\item-b"><small>磁盘<\/small>C:\\resources\\item-b/);
  assert.match(html, /<small>虚拟<\/small>文档 \/ 作品/);
  assert.match(html, /resource-overview-table__muted">未取得</);
  assert.match(html, /<tbody class="resource-overview-table__group">/);
  assert.match(
    html,
    /title="事实索引完成" data-resource-level="item" data-parent-entry-id="entry-a"/,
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
    "责任者",
    "简介",
    "标签",
    "最后修改时间",
    "查看",
  ].map((label) => html.indexOf(`>${label}</th>`));
  assert.ok(headers.every((position) => position >= 0));
  assert.deepEqual(
    headers,
    [...headers].sort((left, right) => left - right),
  );
  assert.doesNotMatch(html, />刷新<|>所属系列<|>版本</);
});

test("local overview resolves logical folders only from the owner's directory records", () => {
  const labels = localOverviewFolderLabels(
    [
      { folder_id: 1, parent_folder_id: null, name: "作品" },
      { folder_id: 2, parent_folder_id: 1, name: "图片" },
      { folder_id: 3, parent_folder_id: 4, name: "循环甲" },
      { folder_id: 4, parent_folder_id: 3, name: "循环乙" },
    ],
    [
      { resource_id: 10, folder_id: 2, display_name: "已归类", has_items: true },
      { resource_id: 11, folder_id: null, display_name: "未归类", has_items: true },
      { resource_id: 12, folder_id: 3, display_name: "循环", has_items: false },
      { resource_id: 13, folder_id: 7, display_name: "未取得", has_items: true },
    ],
  );
  assert.deepEqual([...labels], [[10, "作品 / 图片"], [11, "未分类"]]);
  assert.equal(labels.has(14), false);
});

test("local overview shows an exact disk directory only for authorized local boundaries", () => {
  const resource = { absolute_folder_path: "I:\\resources", source_issue: null };
  const file = {
    boundary_kind: "single_file" as const,
    source_refs: [{ role: "resource_boundary", relative_ref: "作品甲/正文.txt" }],
  };
  assert.equal(localOverviewDiskFolder(resource, file), "I:\\resources\\作品甲");
  assert.equal(localOverviewDiskFolder(resource, { ...file, boundary_kind: "directory", source_refs: [{ role: "resource_boundary", relative_ref: "作品乙" }] }), "I:\\resources\\作品乙");
  assert.equal(localOverviewDiskFolder(resource, { ...file, boundary_kind: "directory", source_refs: [{ role: "resource_boundary", relative_ref: "." }] }), "I:\\resources");
  assert.equal(localOverviewDiskFolder({ ...resource, absolute_folder_path: "/resources/" }, file), "/resources/作品甲");
  assert.equal(localOverviewDiskFolder(resource, null), "I:\\resources");
  assert.equal(localOverviewDiskFolder({ ...resource, source_issue: "container_missing" }, file), null);
  assert.equal(localOverviewDiskFolder({ ...resource, absolute_folder_path: "relative" }, file), null);
  assert.equal(localOverviewDiskFolder(resource, { ...file, boundary_kind: "virtual" }), null);
  assert.equal(localOverviewDiskFolder(resource, { ...file, source_refs: [{ role: "candidate_source", relative_ref: "child/a.txt" }] }), null);
  assert.equal(localOverviewDiskFolder(resource, { ...file, source_refs: [...file.source_refs, { role: "resource_boundary", relative_ref: "second/a.txt" }] }), null);
  for (const ref of [".", "/abs.txt", "child/../file.txt", "I:/root.txt", ".. /file.txt", "folder\\file.txt"]) {
    assert.equal(localOverviewDiskFolder(resource, { ...file, source_refs: [{ role: "resource_boundary", relative_ref: ref }] }), null, ref);
  }
});

test("local overview distinguishes an unavailable catalog from an empty catalog", () => {
  const html = renderToStaticMarkup(
    <LocalResourceOverviewTable
      packages={[]}
      preferenceScope="test"
      loading={false}
      error="本地目录暂不可用"
      onView={() => undefined}
    />,
  );
  assert.match(html, /role="alert">本地目录暂不可用</);
  assert.match(html, />未取得本地资源结果</);
  assert.doesNotMatch(html, /0 个资源包|暂无本地资源/);
});
