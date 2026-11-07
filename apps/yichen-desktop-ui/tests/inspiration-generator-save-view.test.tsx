import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import type { ComponentHostPorts } from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import { InspirationGeneratorView } from "../../../components/system/yichen.inspiration_generator/frontend/inspiration-generator-view.js";
import {
  type ComponentSnapshot,
  cloneTemplate,
  emptyRichDocument,
  type InspirationInstanceStatePort,
} from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import { DEFAULT_INSPIRATION_TEMPLATE } from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";

test("combination results expose explicit TXT and XLSX saving with resource-data as the default", () => {
  const template = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
  const rowEntry = template.row_axis.entries[0];
  assert.ok(rowEntry);
  const controller = new InspirationGeneratorController({
    template,
    workbench: host.workbench,
    createRequestId: () => "request-test",
  });
  const explicitFixture = {
    template,
    extra_prompt: emptyRichDocument(),
    rounds_input: 1,
    session: {
      schema_version: "1",
      generation_session_id: "session-test",
      template,
      extra_prompt: emptyRichDocument(),
      target_rounds: 1,
      phase: "combine",
      stop_requested: false,
      cache_limit_reached: false,
      rounds: [
        {
          round_id: "round-test",
          round_index: 1,
          status: "accepted",
          attempts: [],
          attempt_history: [],
          rows: [
            {
              round_id: "round-test",
              round_index: 1,
              row_entry_id: rowEntry.row_entry_id,
              candidate_revision: 1,
              values: {},
              combined_text: "可复制的组合结果",
              status: "valid",
            },
          ],
          rejected_rows: [],
          candidate_revisions: { [rowEntry.row_entry_id]: 1 },
        },
      ],
      created_at: "2026-08-15T00:00:00.000Z",
      updated_at: "2026-08-15T00:00:00.000Z",
    },
    active_execution_ref: null,
    delivery_timing: null,
    reattach_required_asset_ids: [],
  } satisfies ComponentSnapshot;
  test.mock.method(controller, "getSnapshot", () => explicitFixture);

  const html = renderToStaticMarkup(
    <InspirationGeneratorView
      controller={controller}
      host={host}
      initialTemplate={template}
      statePort={statePort(template)}
    />,
  );

  assert.match(html, /aria-label="保存文件名"/u);
  assert.match(html, /aria-label="保存 TXT"/u);
  assert.match(html, /aria-label="保存 XLSX"/u);
  assert.match(html, /value="resource_data" selected=""/u);
  assert.match(html, /手选目录/u);
  assert.match(html, /保存所选格式/u);
  const saveButton = html.match(/<button[^>]*class="ig-primary-button"[^>]*>/u)?.[0];
  assert.ok(saveButton);
  assert.doesNotMatch(saveButton, /disabled/u);
  assert.doesNotMatch(html, /暂不支持保存|自行复制组合结果并保存/u);
});

test("an unconfirmed stop keeps the retry action enabled and explains the failure", () => {
  const template = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
  const executionRef = `task:${"a".repeat(64)}`;
  const controller = new InspirationGeneratorController({
    template,
    workbench: host.workbench,
    createRequestId: () => "request-test",
  });
  const explicitFixture = {
    template,
    extra_prompt: emptyRichDocument(),
    rounds_input: 1,
    session: {
      schema_version: "1",
      generation_session_id: "session-stopping",
      template,
      extra_prompt: emptyRichDocument(),
      target_rounds: 1,
      phase: "stopping",
      stop_requested: true,
      cache_limit_reached: false,
      last_error: "工作台尚未确认任务终态；已保留任务引用，请稍后再次停止。",
      rounds: [
        {
          round_id: "round-stopping",
          round_index: 1,
          status: "running",
          attempts: [
            {
              attempt_index: 1,
              kind: "generation",
              external_task_ref: "request-stopping",
              execution_ref: executionRef,
              business_object_id: "round:round-stopping",
              source_revision: template.template_revision,
              status: "submitted",
            },
          ],
          attempt_history: [],
          rows: [],
          rejected_rows: [],
          candidate_revisions: {},
        },
      ],
      created_at: "2026-08-15T00:00:00.000Z",
      updated_at: "2026-08-15T00:00:00.000Z",
    },
    active_execution_ref: executionRef,
    delivery_timing: null,
    reattach_required_asset_ids: [],
  } satisfies ComponentSnapshot;
  test.mock.method(controller, "getSnapshot", () => explicitFixture);

  const html = renderToStaticMarkup(
    <InspirationGeneratorView
      controller={controller}
      host={host}
      initialTemplate={template}
      statePort={statePort(template, "results")}
    />,
  );

  assert.match(html, /重新尝试停止/u);
  assert.doesNotMatch(html, /class="ig-stop-button" disabled=""/u);
  assert.match(html, /工作台尚未确认任务终态/u);
  assert.match(html, /class="ig-error-box" role="alert"/u);
});

const host: ComponentHostPorts = {
  workbench: {
    taskSubmit: async () => {
      throw new Error("unexpected Workbench submission");
    },
    taskGet: async () => {
      throw new Error("unexpected Workbench poll");
    },
    taskCancel: async () => {
      throw new Error("unexpected Workbench cancellation");
    },
    terminalReportPull: async () => {
      throw new Error("unexpected Workbench terminal pull");
    },
    terminalReportAck: async () => {
      throw new Error("unexpected Workbench terminal ack");
    },
  },
  ImagePreview: () => null,
  exporter: {
    createXlsx: async () => {
      throw new Error("saving is disabled");
    },
    saveAs: async () => {
      throw new Error("saving is disabled");
    },
  },
  createRequestId: () => "request-test",
  selectPromptImages: async () => [],
  wait: async () => {},
  notify: () => {},
};

function statePort(
  template: typeof DEFAULT_INSPIRATION_TEMPLATE,
  stage: "combine" | "results" = "combine",
): InspirationInstanceStatePort {
  return {
    getViewState: () => ({
      draft: cloneTemplate(template),
      extra_prompt: emptyRichDocument(),
      rounds_input: 1,
      stage,
      template_library: [cloneTemplate(template)],
      selected_template_id: template.template_id,
    }),
    updateViewState: () => {},
    getContentRevision: () => 1,
    markExported: () => {
      throw new Error("saving is disabled");
    },
  };
}
