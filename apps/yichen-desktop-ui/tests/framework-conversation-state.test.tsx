import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { mergeThreadReadState } from "../src/modules/conversation/conversation-surface.js";
import {
  frameworkRunCanCancel,
  frameworkRunStatusLabel,
  presentFrameworkOutputs,
  frameworkQuestionVisible,
} from "../src/modules/conversation/framework-conversation-state.js";
import { FrameworkRunControls } from "../src/modules/conversation/framework-run-controls.js";
import { frameworkRun } from "./fixtures/framework-run.js";

const handlers = { onRespond: async () => {}, onCancel: async () => {} };

test("question controls omit body only after a complete assistant message behind the real request anchor contains it", () => {
  const run = frameworkRun({ status: "waiting_for_confirmation", interaction: { interaction_id: "ask", kind: "confirmation", prompt: "请批准目标修改", subject: "文件修改", expected_format: null, expires_at: null } });
  const user = { id: run.request_id, assistant: false, text: "开始", contentComplete: true };
  const question = { id: "question", assistant: true, text: "文件修改\n\n请批准目标修改", contentComplete: true };
  assert.equal(frameworkQuestionVisible(run, [user, question]), true);
  assert.equal(frameworkQuestionVisible(run, [question, user]), false);
  assert.equal(frameworkQuestionVisible(run, [question]), false);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, contentComplete: false }]), false);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, assistant: false }]), false);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, text: "文件修改" }]), false);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, text: "before[image]文件修改\n\n请批准目标修改", fragments: ["before", null, "文件修改\n\n请批准目标修改"] }]), true);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, text: "before[image]文件修改\n\n请批准目标修改", fragments: ["before", null, "文件修改\n\n请批准", "目标修改"] }]), true);
  assert.equal(frameworkQuestionVisible(run, [user, { ...question, text: "before", fragments: ["文件修改\n\n请批准", null, "目标修改"] }]), false);
  const html = renderToStaticMarkup(<FrameworkRunControls run={run} questionVisible={frameworkQuestionVisible(run, [user, question])} {...handlers} />);
  assert.doesNotMatch(html, /请批准目标修改|文件修改/);
  assert.match(html, /批准|拒绝/);
  const legacy = renderToStaticMarkup(<FrameworkRunControls run={run} {...handlers} />);
  assert.match(legacy, /请批准目标修改/);
});

test("remote confirmation and input have dedicated controls, with no normal-message approval fallback", () => {
  const confirmation = frameworkRun({
    status: "waiting_for_confirmation",
    interaction: {
      interaction_id: "confirmation-1",
      kind: "confirmation",
      prompt: "确认此项操作",
      subject: "更新指定文件",
      expected_format: null,
      expires_at: null,
    },
  });
  const confirmed = renderToStaticMarkup(
    <FrameworkRunControls run={confirmation} {...handlers} />,
  );
  assert.match(confirmed, /批准/);
  assert.match(confirmed, /拒绝/);
  assert.match(confirmed, /取消本次北辰请求/);
  assert.doesNotMatch(confirmed, /textarea/);
  const input = renderToStaticMarkup(
    <FrameworkRunControls
      run={frameworkRun({
        status: "waiting_for_input",
        interaction: {
          interaction_id: "input-1",
          kind: "input",
          prompt: "补充本次参数",
          subject: null,
          expected_format: { type: "string" },
          expires_at: null,
        },
      })}
      {...handlers}
    />,
  );
  assert.match(input, /本次请求的补充信息/);
  assert.match(input, /提交补充信息/);
  assert.doesNotMatch(input, /批准/);
});

test("terminal errors and uncertain delivery are not mistaken for successful completion", () => {
  const run = frameworkRun({
    status: "completed",
    terminal: false,
    delivery_status: "pending",
  });
  assert.equal(frameworkRunStatusLabel(run), "回复正在送达");
  assert.equal(frameworkRunCanCancel(run), false);
  assert.equal(
    frameworkRunStatusLabel({
      ...run,
      delivery_status: "publication_uncertain",
    }),
    "回复送达未确认",
  );
  const failed = renderToStaticMarkup(
    <FrameworkRunControls
      run={frameworkRun({
        status: "failed",
        terminal: true,
        error_code: "framework.delivery_failed",
        delivery_status: "failed",
      })}
      {...handlers}
    />,
  );
  assert.match(failed, /framework\.delivery_failed/);
  assert.doesNotMatch(failed, /取消本次北辰请求/);
});

test("long reply presentation joins all segments in ordinal order and exposes missing segments", () => {
  const segments = [
    { ordinal: 2, text: "TAIL" },
    { ordinal: 0, text: "HEAD" },
    { ordinal: 1, text: "\n".repeat(9000) },
  ].map((part) => ({
    response_id: "response-1",
    response_ordinal: part.ordinal,
    response_segment_count: 3,
    response_delivery_status: "delivered" as const,
    text: part.text,
  }));
  const complete = presentFrameworkOutputs(
    segments,
    (row) => row.text,
    () => true,
  );
  assert.equal(complete[0]?.text, `HEAD${"\n".repeat(9000)}TAIL`);
  assert.equal(complete[0]?.complete, true);
  assert.equal(
    presentFrameworkOutputs(
      segments.slice(0, 1),
      (row) => row.text,
      () => true,
    )[0]?.complete,
    false,
  );
});

test("a retried send summary cannot move the displayed read cursor backwards", () => {
  const previous = {
    thread_id: "a".repeat(32),
    kind: "public_room" as const,
    display_name: "Public",
    peer_member_id: null,
    peer_role_id: null,
    peer_role_label: null,
    latest_thread_sequence: 90,
    latest_workspace_event_sequence: 90,
    last_read_thread_sequence: 80,
    unread_count: 10,
    last_message_preview: "Latest",
    updated_at_unix_ms: 90,
  };
  const merged = mergeThreadReadState(previous, {
    ...previous,
    latest_thread_sequence: 70,
    latest_workspace_event_sequence: 70,
    last_read_thread_sequence: 30,
    unread_count: 40,
    last_message_preview: "Old",
    updated_at_unix_ms: 70,
  });
  assert.equal(merged.last_read_thread_sequence, 80);
  assert.equal(merged.latest_thread_sequence, 90);
  assert.equal(merged.unread_count, 10);
  assert.equal(merged.last_message_preview, "Latest");
});
