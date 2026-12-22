import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type {
  JobRecord,
  ResourceTaskProjection,
  StandardTaskProjection,
} from "../../../.tmp/yichen-contracts/index.js";
import { JobRows } from "../src/components/jobs/job-center-view.js";
import {
  OriginalOwnerDetail,
  OriginalTaskProgress,
  StandardTaskPanel,
  displayReport,
  standardTaskIsActive,
  standardTaskSourceErrorLabel,
  standardTaskStateLabel,
  standardTaskInitiatorLabel,
  summarizeStandardTasks,
} from "../src/components/jobs/standard-task-panel.js";
import { createSystemJobStatusCoordinator } from "../src/components/jobs/system-job-status-store.js";

function task(
  overrides: Partial<StandardTaskProjection> = {},
): StandardTaskProjection {
  return {
    schema_version: 1,
    provider_id: "yichen.framework_jobs",
    type_id: "yichen.framework_jobs.job",
    type_version: 1,
    task_ref: "job:1",
    owner_locator: null,
    revision: "job:7",
    workspace_id: "personal-source",
    title: "Original task",
    state: "running",
    phase: "original-step",
    terminal: false,
    progress: null,
    available_actions: ["pause", "cancel"],
    receipt: null,
    created_at_unix_ms: 10,
    updated_at_unix_ms: 20,
    owner_detail: null,
    ...overrides,
  };
}

test("trusted Host projection labels the real server member and does not invent a local initiator", () => {
  assert.equal(standardTaskInitiatorLabel(task()), null);
  const member = "a".repeat(32);
  const observed = task({ presentation_provenance: { kind: "server_member_component",
    workspace_id: "published-source", member_id: member, component_id: "yichen.entry_wordbook",
    originating_instance_id: "originating-remote-instance" } });
  assert.equal(standardTaskInitiatorLabel(observed), "服务器成员 " + member);
  assert.equal(observed.workspace_id, "personal-source");
});

test("unknown original totals remain indeterminate and published resource state is not an invented terminal", () => {
  for (const progress of [
    null,
    { completed_units: 7 },
    { completed_units: 7, total_units: null, message_key: null },
  ]) {
    const html = renderToStaticMarkup(
      <OriginalTaskProgress task={task({ progress })} />,
    );
    assert.match(html, /<progress/);
    assert.doesNotMatch(html, /value=|max=/);
    assert.match(html, /总量未知/);
  }
  const known = renderToStaticMarkup(
    <OriginalTaskProgress
      task={task({
        progress: { completed_units: 7, total_units: 9, message_key: null },
      })}
    />,
  );
  assert.match(known, /value="7"/);
  assert.match(known, /max="9"/);
  const published = task({
    state: "published",
    terminal: null,
    available_actions: [],
    created_at_unix_ms: null,
  });
  assert.equal(standardTaskStateLabel(published), "已发布");
  assert.equal(published.terminal, null);
  assert.equal(standardTaskIsActive(published), false);
  assert.equal(standardTaskIsActive(task({ state: "interrupted" })), true);
});

test("an interrupted formal dispatch needs a receipt, not an indeterminate running bar", () => {
  const progress = { completed_units: 0, total_units: null, message_key: null };
  const job: JobRecord = {
    job_id: "job:1",
    job_type: "xingshi.formal.daily_event",
    workspace_id: "business-workspace",
    created_by: "owner",
    trace: { trace_id: "a".repeat(32), span_id: "b".repeat(16), parent_span_id: null },
    state: "interrupted",
    current_step_id: "03-daily-event",
    steps: [{
      step_id: "03-daily-event",
      operation: "xingshi.formal.daily_event",
      state: "interrupted",
      replay_policy: "non_replayable",
      checkpoint_ref: "yichen.jobs.effect_dispatch.v1",
      attempt: 1,
      max_attempts: 3,
      progress,
      error: null,
      started_at_unix_ms: 11,
      finished_at_unix_ms: null,
    }],
    progress,
    cancellation: null,
    error: null,
    created_at_unix_ms: 10,
    updated_at_unix_ms: 20,
    revision: 7,
  };
  const held = task({
    state: job.state,
    phase: job.current_step_id,
    available_actions: [],
    progress,
    owner_detail: { kind: "framework", job },
  });
  assert.equal(standardTaskIsActive(held), true);
  assert.equal(standardTaskStateLabel(held), "模型回执待核对");
  const html = renderToStaticMarkup(<OriginalTaskProgress task={held} />);
  assert.doesNotMatch(html, /<progress|已取消|已完成/);
  assert.match(html, /已中断/);
  for (const other of [
    { ...job, job_type: "transfer.download" },
    { ...job, current_step_id: "other-step" },
    { ...job, steps: job.steps.map(step => ({ ...step, replay_policy: "idempotent" as const })) },
  ]) {
    assert.equal(standardTaskStateLabel({ ...held, owner_detail: { kind: "framework", job: other } }), "已中断");
  }
  const known = { ...held, progress: { completed_units: 3, total_units: 8 } };
  assert.match(renderToStaticMarkup(<OriginalTaskProgress task={known} />), /value="3"/);
});

test("the standard panel displays healthy original tasks and failed sources without rendering or polling another owner", () => {
  const coordinator = createSystemJobStatusCoordinator();
  const page = {
    schema_version: 1,
    tasks: [task()],
    providers: [
      {
        provider_id: "yichen.framework_jobs",
        display_name: "Framework",
        task_types: [
          {
            type_id: "yichen.framework_jobs.job",
            type_version: 1,
            owner_adapter: "framework.postgres_jobs.v1",
            display_name: "System Job",
            actions: ["pause" as const, "resume" as const, "cancel" as const],
          },
        ],
        available: true,
        has_more: true,
        error_code: null,
      },
      {
        provider_id: "unavailable.component",
        display_name: "Unavailable Component",
        task_types: [],
        available: false,
        has_more: false,
        error_code: "standard_task.owner_unavailable",
      },
    ],
  };
  const html = renderToStaticMarkup(
    <StandardTaskPanel
      page={page}
      providerFilter={null}
      sourceAvailable
      activeOnly={false}
      coordinator={coordinator}
    />,
  );
  assert.match(html, /Original task/);
  assert.match(html, /Unavailable Component：来源不可用/);
  assert.match(html, /1 项，还有记录/);
  assert.match(html, /aria-label="任务来源"/);
  assert.match(html, /aria-label="暂停 Original task"/);
  assert.match(html, /aria-label="取消 Original task"/);
  assert.doesNotMatch(html, /aria-label="继续 Original task"/);
  assert.equal(
    coordinator.getSnapshot().tasks,
    null,
    "SSR must not create a second owner fact or start reads",
  );
  const nonlocal = renderToStaticMarkup(
    <StandardTaskPanel
      page={null}
      providerFilter={null}
      sourceAvailable={false}
      activeOnly
      coordinator={coordinator}
    />,
  );
  assert.match(nonlocal, /本机工作区任务不可用/);
  assert.doesNotMatch(nonlocal, /aria-label="取消 /);
});

test("passive resource headers preserve raw execution states and unverified publication while busy and not-ready sources stay local", () => {
  const resources = [
    task({
      provider_id: "yichen.resource_manager",
      type_id: "yichen.resource_manager.stage1",
      task_ref: "stage1-run:original",
      owner_locator: "resource:7",
      state: "waiting_for_channel",
      phase: "pause_requested",
      available_actions: [],
      revision: "head:2:source:3:generation:none",
    }),
    task({
      provider_id: "yichen.resource_manager",
      type_id: "yichen.resource_manager.stage2",
      task_ref: "stage2-package:12",
      owner_locator: "resource:7",
      state: "prepared",
      phase: null,
      available_actions: [],
      revision: "source:2:generation:3",
    }),
    task({
      provider_id: "yichen.resource_manager",
      type_id: "yichen.resource_manager.stage3",
      task_ref: "stage3-session:reading",
      owner_locator: "resource:7",
      state: "reading",
      phase: null,
      available_actions: [],
      revision: "source:2:generation:3",
    }),
    task({
      provider_id: "yichen.resource_manager",
      type_id: "yichen.resource_manager.stage3",
      task_ref: "stage3-session:review",
      owner_locator: "resource:7",
      state: "ready_for_review",
      phase: null,
      terminal: true,
      available_actions: [],
      revision: "source:2:generation:4",
    }),
  ];
  assert.deepEqual(summarizeStandardTasks(resources), {
    running: 1,
    queued: 2,
    failed: 0,
  });
  const reviewTask = resources[3];
  assert.ok(reviewTask, "fixture includes the original review header");
  assert.equal(standardTaskIsActive(reviewTask), false);
  const html = renderToStaticMarkup(
    <StandardTaskPanel
      page={{
        schema_version: 1,
        tasks: resources,
        providers: [
          {
            provider_id: "yichen.resource_manager",
            display_name: "Resource",
            task_types: [],
            available: true,
            has_more: true,
            error_code: null,
          },
          {
            provider_id: "busy.component",
            display_name: "Workbench",
            task_types: [],
            available: false,
            has_more: false,
            error_code: "standard_task.owner_busy",
          },
          {
            provider_id: "uninitialized.component",
            display_name: "Uninitialized",
            task_types: [],
            available: false,
            has_more: false,
            error_code: "standard_task.owner_not_ready",
          },
        ],
      }}
      providerFilter={null}
      sourceAvailable
      activeOnly={false}
      coordinator={createSystemJobStatusCoordinator()}
    />,
  );
  assert.match(html, /等待渠道/);
  assert.match(html, /等待暂停/);
  assert.match(html, /已准备/);
  assert.match(html, /读取中/);
  assert.match(html, /待审阅/);
  assert.match(html, /Workbench：任务来源忙，请稍后刷新/);
  assert.match(html, /Uninitialized：任务来源尚未就绪/);
  assert.equal(html.match(/发布证据未核/g)?.length, 4);
  assert.doesNotMatch(
    html,
    /已发布|aria-label="取消|aria-label="暂停|value="1"|max="1"/,
  );
  assert.equal(
    standardTaskSourceErrorLabel("standard_task.owner_denied"),
    "工作区来源已变化或无访问权限",
  );
  assert.equal(
    standardTaskSourceErrorLabel("standard_task.receipt_unavailable"),
    "原任务报告尚不可用",
  );
  assert.equal(
    standardTaskSourceErrorLabel("unknown.private.detail"),
    "来源不可用",
  );
});

test("provider detail keeps the original resource source/fence and original framework business workspace", () => {
  const original: ResourceTaskProjection = {
    task_id: "stage1-run:original",
    owner_id: "original-person",
    resource_id: 7,
    stage: "stage1",
    subject: { kind: "resource" },
    source_kind: "stage1_run",
    source_id: "original-source",
    source_revision: 2,
    generation: 3,
    state: "published",
    attention: "none",
    progress: { completed_units: 0, total_units: 0, basis_points: 10000 },
    dependency: { kind: "independent" },
    source_fence: {
      observed_sha256: "a".repeat(64),
      current_sha256: "a".repeat(64),
      verification: "current",
    },
    review_id: null,
    error_code: null,
    updated_at_unix_ms: 10,
  };
  const resource = renderToStaticMarkup(
    <OriginalOwnerDetail
      task={task({ owner_detail: { kind: "resource", task: original } })}
    />,
  );
  assert.match(resource, /stage1_run \/ original-source/);
  assert.match(resource, /2 \/ 3/);
  assert.match(resource, /current/);
  const job = {
    trace: {
      trace_id: "a".repeat(32),
      span_id: "b".repeat(16),
      parent_span_id: null,
    },
    job_id: "job:1",
    job_type: "xingshi.formal.weekly_journal",
    workspace_id: "original-business-workspace",
    created_by: "original-person",
    state: "queued" as const,
    steps: [
      {
        step_id: "original-step",
        operation: "xingshi.formal.preflight",
        state: "pending" as const,
        replay_policy: "idempotent" as const,
        checkpoint_ref: null,
        attempt: 0,
        max_attempts: 3,
        progress: { completed_units: 0, total_units: null, message_key: null },
        error: null,
        started_at_unix_ms: null,
        finished_at_unix_ms: null,
      },
    ],
    current_step_id: null,
    progress: { completed_units: 0, total_units: null, message_key: null },
    cancellation: null,
    error: null,
    created_at_unix_ms: 10,
    updated_at_unix_ms: 20,
    revision: 7,
  };
  const framework = renderToStaticMarkup(
    <OriginalOwnerDetail
      task={task({ owner_detail: { kind: "framework", job } })}
    />,
  );
  assert.match(framework, /original-business-workspace/);
  assert.match(framework, /original-person/);
  assert.match(framework, /xingshi.formal.weekly_journal/);
  assert.doesNotMatch(framework, /personal-source/);
  for (const progress of [
    { completed_units: 7 },
    { completed_units: 7, total_units: null },
    { completed_units: 7, total_units: 0 },
  ]) {
    const rows = renderToStaticMarkup(
      <JobRows
        jobs={[{ ...job, progress }]}
        busyJob={null}
        onControl={() => undefined}
      />,
    );
    assert.match(rows, /总量未知/);
    assert.doesNotMatch(rows, /value=|max=/);
  }
  const knownRows = renderToStaticMarkup(
    <JobRows
      jobs={[{ ...job, progress: { completed_units: 7, total_units: 9 } }]}
      busyJob={null}
      onControl={() => undefined}
    />,
  );
  assert.match(knownRows, /value="7"/);
  assert.match(knownRows, /max="9"/);
});

test("terminal report display requires the original task and receipt and remains a bounded passive summary", () => {
  const terminal = task({
    task_ref: "task:original",
    state: "terminal",
    terminal: true,
    available_actions: [],
    receipt: { receipt_ref: "report:original", state: "completed" },
  });
  const report = {
    schema_version: "terminal-report.v1",
    report_ref: "report:original",
    execution_ref: "task:original",
    result_summary: "Original business result",
    terminal_disposition: "completed",
    artifacts: [{ private_owner_payload: "not for this display" }],
  };
  assert.deepEqual(displayReport(report, terminal), {
    report_ref: report.report_ref,
    execution_ref: report.execution_ref,
    result_summary: report.result_summary,
    terminal_disposition: report.terminal_disposition,
  });
  for (const malformed of [
    { ...report, execution_ref: "task:other" },
    { ...report, report_ref: "report:other" },
    { ...report, terminal_disposition: "failed" },
    { ...report, result_summary: "" },
    { ...report, result_summary: "x".repeat(32769) },
  ]) {
    assert.throws(() => displayReport(malformed, terminal));
  }
});
