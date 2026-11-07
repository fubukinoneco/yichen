import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import type {
  ErrorEnvelope,
  TaskEnvelope,
  YichenToolConfirmationRequest,
} from "../../../.tmp/yichen-contracts/index.js";
import { resolveSafeMessage } from "../src/core/error-message.js";
import {
  confirmationViewFromRequest,
  ErrorState,
  FormFieldErrors,
  TaskProgressView,
} from "../src/tools/operation-feedback.js";

const resolveMessage = (_key: string) => "本地化消息";

test("field validation maps stable paths to form controls", () => {
  const html = renderToStaticMarkup(
    <FormFieldErrors
      errors={[
        {
          path: "title.value",
          code: "journal.title_required",
          message_key: "error.journal.title_required",
        },
      ]}
      resolveMessage={resolveMessage}
    />,
  );
  assert.match(html, /href="#field-control-title-value"/);
  assert.match(html, /id="field-error-title-value"/);
  assert.doesNotMatch(html, /journal.title_required<\/a>/);
});

test("confirmation adapter preserves the immutable backend binding", () => {
  const request: YichenToolConfirmationRequest = {
    risk: "consequential",
    title: "移动资源",
    summary: "资源容器将移动到新位置。",
    details: [],
    binding: {
      plan_id: "plan-01",
      plan_version: 2,
      target_type: "resource.container",
      target_id: "resource-01",
      expected_revision: 3,
    },
  };
  assert.deepEqual(
    confirmationViewFromRequest(request).binding,
    request.binding,
  );
  assert.throws(() =>
    confirmationViewFromRequest({ ...request, risk: "routine" }),
  );
});

test("task progress and retry presentation follow structured state", () => {
  const running = task("running");
  const runningHtml = renderToStaticMarkup(
    <TaskProgressView task={running} resolveMessage={resolveMessage} />,
  );
  assert.match(runningHtml, /value="2"/);
  assert.match(runningHtml, /max="10"/);

  const failedError = error("manual");
  const failedHtml = renderToStaticMarkup(
    <TaskProgressView
      task={{ ...task("failed"), error: failedError, progress: null }}
      resolveMessage={resolveMessage}
      onRetry={() => undefined}
    />,
  );
  assert.match(failedHtml, /重试/);

  const terminalHtml = renderToStaticMarkup(
    <ErrorState error={error("never")} resolveMessage={resolveMessage} />,
  );
  assert.doesNotMatch(terminalHtml, /重试/);
});

test("unknown error keys use the safe generic message instead of raw keys", () => {
  const resolver = (key: string) =>
    key === "error.system.unknown" ? "通用错误" : key;
  assert.equal(
    resolveSafeMessage("error.plugin.unpublished", resolver),
    "通用错误",
  );
  assert.equal(resolveSafeMessage("not a protocol key", resolver), "通用错误");
  assert.equal(
    resolveSafeMessage(
      "error.plugin.unpublished",
      () => "error.plugin.unpublished",
    ),
    "当前操作未完成，请稍后重试。",
  );
});

function task(state: TaskEnvelope<unknown>["state"]): TaskEnvelope<unknown> {
  return {
    protocol_version: { major: 0, minor: 1 },
    trace: {
      trace_id: "0123456789abcdef0123456789abcdef",
      span_id: "0123456789abcdef",
      parent_span_id: null,
    },
    task_id: "task-01",
    task: "resource.scan",
    state,
    progress: { completed_units: 2, total_units: 10, message_key: null },
    result: null,
    error: null,
  };
}

function error(retryability: ErrorEnvelope["retryability"]): ErrorEnvelope {
  return {
    code: "resource.scan_failed",
    category: "internal",
    message_key: "error.resource.scan_failed",
    retryability,
    severity: "error",
    trace_id: "0123456789abcdef0123456789abcdef",
  };
}
