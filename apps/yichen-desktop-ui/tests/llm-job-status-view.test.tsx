import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type { JobRecord } from "../../../.tmp/yichen-contracts/index.js";
import {
  isLlmJob,
  LlmJobStatusView,
  llmJobStateText,
  roleStatusLabel,
} from "../src/components/jobs/llm-job-status-view.js";
import type { BeichenModelRoleStatus } from "../src/platform/beichen-runtime.js";

test("LLM job status is a manual-first system surface with resource summaries", () => {
  const html = renderToStaticMarkup(<LlmJobStatusView presentation="full" />);

  assert.match(html, /LLM 作业状态/);
  assert.match(html, /系统资源占用/);
  assert.match(html, /CPU/);
  assert.match(html, /内存/);
  assert.match(html, /显存/);
  assert.match(html, /北辰中枢/);
  assert.match(html, /易辰 LLM 作业/);
  assert.match(html, /LLM 工作台默认模型/);
  assert.match(html, /自动刷新/);
  assert.doesNotMatch(html, /type="checkbox" checked/u);
  assert.doesNotMatch(html, /暂停|取消/);
});

test("sidebar presentation stays compact and may open the full page", () => {
  const html = renderToStaticMarkup(
    <LlmJobStatusView
      presentation="sidebar"
      onOpenFullPage={() => undefined}
    />,
  );

  assert.match(html, /llm-job-status--sidebar/);
  assert.match(html, /打开完整 LLM 作业状态页面/);
  assert.match(html, /易辰 LLM 工作台/);
  assert.doesNotMatch(html, /LLM 渠道/);
});

test("LLM job status filters by registered LLM job type or step operation", () => {
  const viaToolboxStep: Pick<JobRecord, "job_type" | "steps"> = {
    job_type: "resource.index",
    steps: [
      {
        operation: "llm.toolbox.execute",
      } as JobRecord["steps"][number],
    ],
  };

  assert.equal(isLlmJob({ job_type: "llm.toolbox", steps: [] }), true);
  assert.equal(isLlmJob(viaToolboxStep), true);
  assert.equal(isLlmJob({ job_type: "resource.scan", steps: [] }), false);
});

test("LLM job status presents every current job contract state", () => {
  assert.equal(llmJobStateText("queued"), "排队中");
  assert.equal(llmJobStateText("pause_requested"), "等待暂停");
  assert.equal(llmJobStateText("cancel_requested"), "等待取消");
  assert.equal(llmJobStateText("interrupted"), "已中断");
});

test("model role status describes disabled, failed, ready and running states", () => {
  const base: BeichenModelRoleStatus = {
    enabled: true,
    channel_id: "local_placeholder",
    model_id: "sensevoice_zh_int8",
    availability: "ready",
    loaded: false,
    last_invoked_at: null,
    last_succeeded_at: null,
    last_failed_at: null,
    last_error_code: null,
  };

  assert.equal(roleStatusLabel(base), "可用");
  assert.equal(roleStatusLabel({ ...base, enabled: false }), "已关闭");
  for (const enabled of [true, false]) {
    assert.equal(roleStatusLabel({ ...base, enabled, availability: "unavailable", channel_id: null, model_id: null }), "配置不可用");
  }
  assert.equal(
    roleStatusLabel({ ...base, availability: "unavailable" }),
    "无法连接",
  );
  assert.equal(roleStatusLabel({ ...base, loaded: true }), "运行中");
});
