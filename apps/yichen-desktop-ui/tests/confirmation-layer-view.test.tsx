import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import { createComponentInstanceDestroyConfirmation } from "../src/components/component-catalog-model.js";
import { requireStandardFeedbackTool } from "../src/tools/standard-tools/operation-feedback.js";
import {
  ConfirmationLayer,
  LocalConfirmationLayer,
} from "../src/ui/confirmation-layer.js";

test("confirmation layer carries immutable binding fields into the rendered plan", () => {
  const html = renderToStaticMarkup(
    <ConfirmationLayer
      model={{
        binding: {
          plan_id: "a".repeat(32),
          plan_version: 3,
          target_type: "resource.container",
          target_id: "resource-42",
          expected_revision: 7,
        },
        risk: "destructive",
        title: "确认操作",
        summary: "此操作会修改资源。",
        details: ["资源 A"],
        confirmLabel: "确认执行",
        cancelLabel: "取消",
      }}
      busy={false}
      error={null}
      onCancel={() => {}}
      onConfirm={async () => {}}
    />,
  );

  assert.match(html, /data-risk="destructive"/);
  assert.match(html, new RegExp(`data-plan-id="${"a".repeat(32)}"`));
  assert.match(html, /data-plan-version="3"/);
  assert.match(html, /data-target-type="resource.container"/);
  assert.match(html, /data-target-id="resource-42"/);
  assert.match(html, /data-expected-revision="7"/);
  assert.match(html, /确认执行/);
  assert.match(html, /资源 A/);
});

test("local room close confirmation never invents a native approval binding", () => {
  const html = renderToStaticMarkup(
    <LocalConfirmationLayer
      model={{
        risk: "destructive",
        title: "关闭像素房间",
        summary: "未保存的修改将放弃，已保存的内容保留。",
        details: [],
        confirmLabel: "放弃修改并关闭",
        cancelLabel: "取消",
      }}
      busy={false}
      error={null}
      onCancel={() => {}}
      onConfirm={() => {}}
    />,
  );
  assert.match(html, /class="confirmation-layer"/);
  assert.match(html, /data-risk="destructive"/);
  assert.match(html, /放弃修改并关闭/);
  assert.match(html, /已保存的内容保留/);
  assert.doesNotMatch(html, /data-(plan|target|expected-revision)/);
  assert.doesNotMatch(html, /disabled/);
});

test("native confirmation without a revision still renders the unchanged none marker", () => {
  const html = renderToStaticMarkup(
    <ConfirmationLayer
      model={{
        binding: {
          plan_id: "b".repeat(32),
          plan_version: 1,
          target_type: "desktop.application",
          target_id: "yichen",
          expected_revision: null,
        },
        risk: "routine",
        title: "确认退出",
        summary: "退出应用。",
        details: [],
        confirmLabel: "退出",
        cancelLabel: "取消",
      }}
      busy={true}
      error={null}
      onCancel={() => {}}
      onConfirm={async () => {}}
    />,
  );
  assert.match(html, /data-expected-revision="none"/);
  assert.match(html, /disabled/);
});

test("component destroy uses the registered confirmation renderer and shared layer", () => {
  const confirmation = createComponentInstanceDestroyConfirmation(
    { componentId: "yichen.journal", displayName: "日志" },
    {
      contract_version: 1,
      instance_id: "journal-12",
      component_id: "yichen.journal",
      component_version: "0.2.0",
      person_id: "person-1",
      workspace_id: "workspace-1",
      desktop_session_id: "session-1",
      instance_label: null,
      state: "active",
      revision: 12,
      created_at_unix_ms: 1,
    },
  );
  const feedback = requireStandardFeedbackTool();
  const html = renderToStaticMarkup(
    <ConfirmationLayer
      model={feedback.confirmation(confirmation.request)}
      busy={false}
      error={null}
      onCancel={() => {}}
      onConfirm={async () => {}}
    />,
  );

  assert.match(html, /data-risk="destructive"/);
  assert.match(html, /data-target-type="component.instance"/);
  assert.match(html, /data-target-id="journal-12"/);
  assert.match(html, /data-expected-revision="12"/);
  assert.match(html, /销毁.*日志.*实例/);
});
