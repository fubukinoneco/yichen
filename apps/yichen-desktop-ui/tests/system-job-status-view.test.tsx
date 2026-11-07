import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type {
  SystemResourceSnapshot,
  YichenCapabilityRegistryEntry,
  YichenCapabilityRegistrySnapshot,
} from "../../../.tmp/yichen-contracts/index.js";
import { createSystemJobStatusCoordinator } from "../src/components/jobs/system-job-status-store.js";
import {
  DefaultRouteOverview,
  ResourceComparison,
  SystemActivityPanel,
  SystemJobStatusView,
  SystemReadStatusPanel,
  ToolRegistryPanel,
} from "../src/components/jobs/system-job-status-view.js";
import { idleSystemActivity } from "./system-activity-fixture.js";

const resources: SystemResourceSnapshot = {
  cpu_usage_milli_percent: 12_500,
  memory_used_bytes: 8 * 1_073_741_824,
  memory_total_bytes: 16 * 1_073_741_824,
  gpu_memory: {
    adapter_count: 1,
    used_bytes: 2 * 1_073_741_824,
    total_bytes: 8 * 1_073_741_824,
    source: "nvidia_smi",
  },
  application_resources: {
    process_count: 5,
    cpu_usage_milli_percent: 1_200,
    resident_memory_bytes: 512 * 1_048_576,
    gpu_memory_used_bytes: 128 * 1_048_576,
  },
  sampled_at_unix_ms: 1,
};

test("compact resource comparison shows machine and application usage", () => {
  const html = renderToStaticMarkup(
    <ResourceComparison snapshot={resources} compact />,
  );
  assert.match(html, /本机与易辰资源占用/);
  assert.match(html, /12\.5%/);
  assert.match(html, /1\.2%/);
  assert.match(html, /512 MB/);
  assert.match(html, /128 MB/);
  assert.match(html, /5 个易辰相关进程/);
});

test("default route overview names both independent channel owners", () => {
  const html = renderToStaticMarkup(
    <DefaultRouteOverview
      workbench={{
        channel_id: "openai",
        model_id: "primary",
        availability: "ready",
      }}
      beichen={beichenStatus()}
      compact
    />,
  );
  assert.match(html, /LLM 工作台/);
  assert.match(html, /openai/);
  assert.match(html, /北辰中枢/);
  assert.match(html, /deepseek/);
});

test("full tool registry is a read-only projection of framework entries", () => {
  const entries = [
    entry("yichen.journal", "日志", ["yichen.journal.content"]),
    entry("yichen.music_player", "音乐播放器", ["yichen.music_player.content"]),
    entry("yichen.research_reader", "研读剧场", []),
    entry("yichen.video_player", "视频播放器", []),
  ];
  const snapshot: YichenCapabilityRegistrySnapshot = {
    schema_version: 1,
    generation: 4,
    catalog_hash: "a".repeat(64),
    refreshed_at_unix_ms: 100,
    sources: [
      { kind: "module", state: "fresh", status_code: null },
      { kind: "component", state: "fresh", status_code: null },
    ],
    entries,
  };
  const html = renderToStaticMarkup(<ToolRegistryPanel snapshot={snapshot} />);
  assert.match(html, /日志/);
  assert.match(html, /音乐播放器/);
  assert.match(html, /研读剧场/);
  assert.match(html, /视频播放器/);
  assert.match(html, /界面能力/);
  assert.doesNotMatch(html, /<button|<input/);
});

test("sidebar omits tool registry details", () => {
  const html = renderToStaticMarkup(
    <SystemJobStatusView
      runtimeScope="session-test"
      presentation="sidebar"
      sidebarMode="quick_status"
    />,
  );
  assert.match(html, /系统工作状态/);
  assert.match(html, /本机资源与模型接口/);
  assert.match(html, /CPU/);
  assert.match(html, /内存/);
  assert.match(html, /显存/);
  assert.match(html, /LLM 工作台/);
  assert.match(html, /北辰中枢/);
  assert.match(html, /自动刷新/);
  assert.equal((html.match(/aria-label="打开运行终端"/g) ?? []).length, 1);
  assert.match(html, /模块与任务活动/);
  assert.ok(html.indexOf("打开运行终端") > html.indexOf("模块与任务活动"));
  assert.ok(html.indexOf("模块与任务活动") > html.indexOf("模型接口</h2>"));
  assert.doesNotMatch(html, /持续作业|近期提醒/);
  assert.doesNotMatch(html, /工具注册表|易辰框架工具/);
});

test("non-quick status views leave the terminal launcher to their host", () => {
  for (const presentation of ["sidebar", "full"] as const) {
    const html = renderToStaticMarkup(
      <SystemJobStatusView
        runtimeScope="session-test"
        presentation={presentation}
      />,
    );
    assert.doesNotMatch(html, /aria-label="打开运行终端"/);
  }
});

test("activity panel separates running services from unfinished tasks", () => {
  const html = renderToStaticMarkup(
    <SystemActivityPanel snapshot={idleSystemActivity()} />,
  );
  assert.equal((html.match(/无未完成任务/g) ?? []).length, 2);
  assert.equal((html.match(/服务：运行中/g) ?? []).length, 2);
  assert.doesNotMatch(html, /数据库|远程会话|在线成员|退出前活动未完整检查/);
});

test("activity panel shows real work states and precise source failures", () => {
  const snapshot = idleSystemActivity();
  snapshot.workbench_tasks = {
    queued: 2,
    active: 1,
    waiting: 1,
    cancelling: 0,
    finalizing: 0,
  };
  snapshot.beichen_active_requests = null;
  snapshot.beichen_pending_requests = null;
  snapshot.errors = [
    { source: "beichen", code: "system_activity.beichen_busy" },
  ];
  const html = renderToStaticMarkup(
    <SystemActivityPanel snapshot={snapshot} />,
  );
  assert.match(html, /执行中 1，排队 2，待回复 1/);
  assert.match(html, /北辰中枢任务状态读取失败/);
  assert.match(html, /system_activity.beichen_busy/);
  assert.doesNotMatch(html, /无未完成任务/);
});

test("source read status distinguishes deferred old data from unknown counts", () => {
  const reads = createSystemJobStatusCoordinator().getSnapshot().reads;
  const html = renderToStaticMarkup(
    <SystemReadStatusPanel
      reads={{
        ...reads,
        resources: { phase: "fresh", updatedAtUnixMs: 10, errorCode: null },
        beichen: {
          phase: "deferred",
          updatedAtUnixMs: 10,
          errorCode: "beichen.llm_role_status_busy",
        },
        activity: {
          phase: "deferred",
          updatedAtUnixMs: null,
          errorCode: "system_activity.workbench_busy",
        },
      }}
    />,
  );
  assert.match(html, /延后读取，沿用 .* 快照/);
  assert.match(html, /延后读取，状态未知/);
  assert.doesNotMatch(
    html,
    /系统资源|工作台正在处理其他请求|beichen\.llm_role_status_busy/,
  );
});

test("a deferred activity snapshot shows unknown work rather than a sticky busy alert", () => {
  const snapshot = idleSystemActivity();
  snapshot.workbench_tasks = null;
  snapshot.errors = [
    { source: "llm_workbench", code: "system_activity.workbench_busy" },
  ];
  const html = renderToStaticMarkup(
    <SystemActivityPanel
      snapshot={snapshot}
      readState={{
        phase: "deferred",
        updatedAtUnixMs: 10,
        errorCode: "system_activity.workbench_busy",
      }}
    />,
  );
  assert.match(html, /任务状态未取得/);
  assert.doesNotMatch(html, /system_activity\.workbench_busy|role="alert"/);
});

function entry(
  sourceId: string,
  displayName: string,
  toolPackageIds: ReadonlyArray<string>,
): YichenCapabilityRegistryEntry {
  return {
    entry_id: `component.${sourceId.replaceAll(".", "_")}`,
    kind: "component",
    source_id: sourceId,
    display_name: displayName,
    summary: `${displayName}状态`,
    availability: "available",
    workspace_scope: "personal",
    exposed_to_beichen: toolPackageIds.length > 0,
    exposure_configurable: toolPackageIds.length > 0,
    provider_modules:
      toolPackageIds.length === 0
        ? []
        : [`component.${sourceId.replaceAll(".", "_")}`],
    tool_package_ids: [...toolPackageIds],
    operations: [],
  };
}

function beichenStatus() {
  const role = {
    enabled: true,
    channel_id: "deepseek",
    model_id: "chat",
    availability: "ready" as const,
    loaded: true,
    last_invoked_at: null,
    last_succeeded_at: null,
    last_failed_at: null,
    last_error_code: null,
  };
  return {
    schema_version: "1.0" as const,
    captured_at: "2026-07-19T00:00:00Z",
    runtime: { status: "ready", generation: 1 },
    activity: {
      state: "idle" as const,
      role: null,
      operation: null,
      channel_id: null,
      model_id: null,
      started_at: null,
    },
    roles: {
      primary_chat: role,
      vision: role,
      tts: role,
      stt: role,
      embedding: role,
      rerank: role,
    },
  };
}
