import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  ComponentInstanceRecord,
  ComponentViewportStyleSummary,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  ComponentInstanceDialog,
  normalizeComponentInstanceLabel,
} from "../src/components/component-instance-dialog.js";
import {
  INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE,
  InstanceManagementMenu,
  requestInstanceEdit,
} from "../src/ui/instance-management-menu.js";

const instance: ComponentInstanceRecord = {
  contract_version: 1,
  instance_id: "journal-instance-1",
  component_id: "yichen.journal",
  component_version: "1.0.0",
  person_id: "person-1",
  workspace_id: "workspace-1",
  desktop_session_id: "desktop-personal",
  instance_label: "旅行日志",
  state: "active",
  revision: 2,
  created_at_unix_ms: 1,
};

const styles: ComponentViewportStyleSummary[] = [
  style("journal.standard", "标准编辑", 760, 560),
  style("journal.focus", "沉浸写作", 920, 640),
  style("journal.glance", "今日摘要", 360, 300),
];

test("component creation renders a zero-side-effect style preview selection", () => {
  const html = renderToStaticMarkup(
    <ComponentInstanceDialog
      mode="create"
      componentName="日志"
      instance={null}
      styles={styles}
      initialStyleId="journal.standard"
      busy={false}
      error={null}
      onCancel={() => {}}
      onConfirm={() => {}}
    />,
  );

  assert.match(html, /新建日志实例/);
  assert.match(html, /aria-label="关闭" title="关闭"/);
  assert.equal((html.match(/type="radio"/g) ?? []).length, 3);
  assert.match(html, /标准编辑/);
  assert.match(html, /沉浸写作/);
  assert.match(html, /今日摘要/);
  assert.doesNotMatch(html, /实例名称/);
});

test("component editing exposes the persisted label and the same style choices", () => {
  const html = renderToStaticMarkup(
    <ComponentInstanceDialog
      mode="edit"
      componentName="日志"
      instance={instance}
      personId={"a".repeat(64)}
      styles={styles}
      initialStyleId="journal.focus"
      busy={false}
      error={null}
      onCancel={() => {}}
      onConfirm={() => {}}
    />,
  );

  assert.match(html, /编辑组件实例/);
  assert.match(html, /实例名称/);
  assert.match(html, /value="旅行日志"/);
  assert.match(html, /checked="" value="journal.focus"/);
  assert.match(html, /组件外观/);
  assert.match(html, /视窗与完整子页面共用标准底板/);
  assert.match(html, /单图/);
  assert.match(html, /导入图片文件夹/);
  assert.match(html, /视窗整体透明度/);
  assert.match(html, /图片透明度/);
  assert.match(html, /组件完整子页面/);
  assert.doesNotMatch(html, /当前视窗样式不允许用户图片/);
  assert.match(html, /保存组件外观/);
});

test("instance label normalization trims, clears and counts Unicode code points", () => {
  assert.equal(normalizeComponentInstanceLabel("   "), null);
  assert.equal(normalizeComponentInstanceLabel("  随笔  "), "随笔");
  assert.equal(
    [...(normalizeComponentInstanceLabel("界".repeat(120)) ?? "")].length,
    96,
  );
});

test("the shared instance edit gate blocks locked layouts without running edits", () => {
  let editCount = 0;
  let unavailableCount = 0;

  assert.equal(
    requestInstanceEdit(
      "locked",
      () => (editCount += 1),
      () => (unavailableCount += 1),
    ),
    false,
  );
  assert.equal(editCount, 0);
  assert.equal(unavailableCount, 1);
  assert.match(INSTANCE_EDIT_REQUIRES_LAYOUT_MESSAGE, /布局编辑模式/);

  assert.equal(
    requestInstanceEdit(
      "editing",
      () => (editCount += 1),
      () => (unavailableCount += 1),
    ),
    true,
  );
  assert.equal(editCount, 1);
  assert.equal(unavailableCount, 1);
});

test("a disabled create command explains the exact component capacity limit", () => {
  const message = "当前组件可创建实例上限为4，已满，请先清理旧实例。";
  const html = renderToStaticMarkup(
    <InstanceManagementMenu
      x={10}
      y={10}
      label="音乐播放器实例菜单"
      createLabel="新建实例"
      createIcon={<span aria-hidden="true">+</span>}
      createDisabled={true}
      createDisabledReason={message}
      rows={[]}
      emptyLabel="当前没有实例"
      onCreate={() => {}}
      onClose={() => {}}
    />,
  );

  assert.match(html, /<button[^>]+disabled=""[^>]+title=/);
  assert.match(html, /role="status"/);
  assert.match(html, new RegExp(message));
});

function style(
  viewportStyleId: string,
  displayName: string,
  width: number,
  height: number,
): ComponentViewportStyleSummary {
  return {
    viewport_style_id: viewportStyleId,
    display_name: displayName,
    purpose: `${displayName}用途`,
    supported_view_ids: ["yichen.journal.view.window"],
    geometry: {
      min_width: 280,
      min_height: 220,
      default_width: width,
      default_height: height,
      max_width: null,
      max_height: null,
      resizable: true,
    },
    style_profile_ref: `${viewportStyleId}.profile`,
    background_policy: "none",
    effect_ids: [],
  };
}
