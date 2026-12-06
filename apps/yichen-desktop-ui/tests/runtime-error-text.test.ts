import assert from "node:assert/strict";
import test from "node:test";

import {
  componentInstanceCapacityErrorText,
  llmWorkbenchErrorText,
  runtimeErrorText,
  serverAuthorizationManagementErrorText,
} from "../src/core/runtime-error-text.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

test("unconfigured workbench chat names the missing configuration without a retry loop", () => {
  assert.equal(
    llmWorkbenchErrorText("llm.workbench.chat_unconfigured", "请求失败"),
    "工作台尚未配置可用的对话渠道或默认模型。",
  );
});

test("retired member mutations name the existing authorization management pages", () => {
  for (const cause of [
    new DesktopRuntimeError(
      "server.authorization_management_required",
      "test-trace",
    ),
    new Error("server.authorization_legacy_roles_retired"),
  ]) {
    const text = runtimeErrorText(cause, "保存失败");
    assert.match(text, /服务器“成员”或“分组与权限”页/u);
    assert.doesNotMatch(text, /请重试|已撤销|已保存/u);
  }
  assert.equal(
    serverAuthorizationManagementErrorText(
      "server.member_status_update_failed",
    ),
    null,
  );
  assert.equal(
    runtimeErrorText(new Error("private-key"), "保存失败"),
    "保存失败",
  );
});

test("component capacity errors render the server-provided instance limit", () => {
  const error = new DesktopRuntimeError(
    "component.instance_create_capacity_reached",
    "0123456789abcdef0123456789abcdef",
    {
      category: "rate_limited",
      retryability: "after_condition",
      safe_params: { max_instances: 4 },
    },
  );

  assert.equal(
    componentInstanceCapacityErrorText(error),
    "当前组件可创建实例上限为4，已满，请先清理旧实例。",
  );
  assert.equal(
    runtimeErrorText(error, "无法打开资源"),
    "当前组件可创建实例上限为4，已满，请先清理旧实例。",
  );
});

test("component capacity errors do not invent an unknown instance limit", () => {
  const error = new DesktopRuntimeError(
    "component.instance_create_capacity_reached",
    "0123456789abcdef0123456789abcdef",
  );

  assert.equal(
    componentInstanceCapacityErrorText(error),
    "当前组件可创建实例已达上限，请先清理旧实例。",
  );
});

test("other desktop errors keep the caller-specific fallback and stable code", () => {
  const error = new DesktopRuntimeError(
    "external_platform.kugou_api_error",
    "0123456789abcdef0123456789abcdef",
  );

  assert.equal(
    runtimeErrorText(error, "无法打开资源"),
    "无法打开资源（external_platform.kugou_api_error）",
  );
});

test("Workbench settings can render a safe runtime code without exception text", () => {
  const error = new DesktopRuntimeError(
    "llm.workbench.runtime_unavailable",
    "0123456789abcdef0123456789abcdef",
  );

  assert.equal(
    runtimeErrorText(error, "LLM 工作台设置暂时不可用"),
    "当前无法连接 LLM 工作台，请检查运行状态后刷新。",
  );
});

test("Workbench input failures explain the field instead of claiming service unavailability", () => {
  for (const [code, expected] of [
    ["llm.workbench.providers.models_required", /没有填写模型/u],
    ["llm.workbench.providers.model_invalid", /模型 ID.*提供商模型名/u],
    ["llm.workbench.providers.base_url_invalid", /基础地址/u],
    ["llm.workbench.providers.base_url_insecure", /HTTPS/u],
    ["llm.workbench.providers.concurrency_invalid", /1 到 32/u],
    ["llm.workbench.providers.auth_kind_immutable", /不能更改认证方式/u],
    ["llm.workbench.providers.system_managed", /系统渠道只读/u],
    ["llm.workbench.providers.channel_not_found", /已不存在/u],
    ["llm.workbench.providers.receipt_capacity_exhausted", /本次未保存/u],
    ["llm.workbench.providers.request_invalid", /未通过校验/u],
  ] as const) {
    const text = runtimeErrorText(
      new DesktopRuntimeError(code, "test-trace", {
        category: "validation",
        retryability: "never",
        safe_params: { credential_value: "must-not-appear-in-message" },
      }),
      "渠道管理暂时不可用",
    );
    assert.match(text, expected);
    assert.doesNotMatch(text, /暂时不可用|must-not-appear/u);
  }
});

test("control business rejections use stable codes with an honest unknown fallback", () => {
  for (const [code, expected] of [
    ["settings_revision_conflict", /设置版本已变化/u],
    ["settings_patch_invalid", /设置参数不正确/u],
    ["settings_model_unavailable", /所选模型当前不可用/u],
    ["settings_authority_exceeded", /允许的子模型与子任务槽位/u],
    ["settings_receipt_capacity_exhausted", /记录已达上限/u],
    ["control_idempotency_conflict", /请求与已有记录冲突/u],
  ] as const) {
    assert.match(llmWorkbenchErrorText(code, "设置保存失败"), expected);
  }
  assert.equal(llmWorkbenchErrorText(null, "设置保存失败"), "设置保存失败");
  assert.equal(
    llmWorkbenchErrorText("settings_future_rejection", "设置保存失败"),
    "设置保存失败（settings_future_rejection）",
  );
  assert.equal(
    llmWorkbenchErrorText("secret=must-not-render", "设置保存失败"),
    "设置保存失败",
  );
  assert.equal(
    runtimeErrorText(new Error("private-key"), "保存失败"),
    "保存失败",
  );
  assert.equal(
    runtimeErrorText(
      new DesktopRuntimeError("constructor", "trace"),
      "保存失败",
    ),
    "保存失败（constructor）",
  );
});

test("search and OCR errors explain conflicts, limits and actual runtime prerequisites", () => {
  for (const [code, expected] of [
    ["llm.workbench.web.request_invalid", /结果数.*超时/u],
    ["llm.workbench.web.settings_conflict", /搜索设置版本已变化/u],
    ["llm.workbench.web.credential_conflict", /搜索凭据版本已变化/u],
    ["llm.workbench.web.active_tasks", /活动任务.*本次.*未保存/u],
    ["llm.workbench.web.rebuild_failed", /本次未保存/u],
    ["llm.workbench.web.persisted_rebuild_failed", /已写入.*不要再次更新密钥/u],
    ["llm.workbench.ocr.request_invalid", /OCR 参数不正确/u],
    ["llm.workbench.ocr.policy_conflict", /策略版本已变化/u],
    ["llm.workbench.ocr.probe_required", /尚未检测/u],
    ["llm.workbench.ocr.local_model_missing", /缺少.*模型文件/u],
    ["llm.workbench.ocr.python_dependency_missing", /缺少.*运行依赖/u],
    ["llm.workbench.ocr.model_preparing", /正在准备/u],
    ["llm.workbench.ocr.worker_timed_out", /执行超时/u],
    ["llm.workbench.runtime_not_started", /尚未启动/u],
  ] as const) {
    assert.match(
      runtimeErrorText(new DesktopRuntimeError(code, "test-trace"), "保存失败"),
      expected,
    );
  }
});

test("remaining management and runtime codes explain causes and recovery without raw messages", () => {
  for (const [code, expected] of [
    ["llm.workbench.providers.active_tasks", /活动任务.*核对.*不要重复创建/u],
    ["llm.workbench.operation_forbidden", /无权.*授权/u],
    ["llm.workbench.request_invalid", /请求格式或参数不正确/u],
    ["llm.workbench.operation_failed", /操作失败.*核对/u],
    ["llm.workbench.not_ready", /尚未就绪.*等待/u],
    ["llm.workbench.not_running", /未运行.*重新连接/u],
    ["llm.workbench.identity_changed", /身份或会话已变化/u],
    ["llm.workbench.protocol_timed_out", /协议响应超时.*不要连续提交/u],
    ["llm.workbench.protocol_disconnected", /连接已中断.*不要连续提交/u],
    ["llm.workbench.startup_failed", /启动失败.*运行环境/u],
    ["llm.workbench.response_invalid", /返回格式不正确.*核对/u],
    ["llm.workbench.request_failed", /未能完成请求.*核对/u],
    ["llm.workbench.authentication_failed", /认证失败.*凭据/u],
    ["llm.workbench.ocr.probe_identity_mismatch", /模型身份不一致.*重新检测/u],
    ["llm.workbench.ocr.probe_failed", /检测未通过.*重新检测/u],
    ["llm.workbench.ocr.operation_failed", /操作失败.*核对/u],
    ["llm.workbench.ocr.model_snapshot_unavailable", /无法读取.*模型快照/u],
  ] as const) {
    assert.match(llmWorkbenchErrorText(code, "未知错误"), expected);
  }
});

test("resource use lease and source fence errors have actionable text", () => {
  const traceId = "0123456789abcdef0123456789abcdef";
  assert.equal(
    runtimeErrorText(
      new DesktopRuntimeError("resource.use_prepare_expired", traceId),
      "无法打开资源",
    ),
    "临时准备已过期，请重新打开资源。",
  );
  assert.equal(
    runtimeErrorText(
      new DesktopRuntimeError("resource.use_source_changed", traceId),
      "无法打开资源",
    ),
    "资源来源已发生变化，请重新打开资源。",
  );
});
