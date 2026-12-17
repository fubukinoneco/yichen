import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { presentFrameworkOutputs } from "../src/modules/conversation/framework-conversation-state.js";
import { FrameworkOutputDeliveryNotice } from "../src/modules/conversation/framework-output-delivery-notice.js";
import {
  type FrameworkOutputMetadata,
  hasValidFrameworkOutputMetadata,
  mergeFrameworkMessages,
  readFrameworkMessages,
} from "../src/platform/framework-conversation-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../src/platform/remote-capability-runtime.js";
import { createServerConversationRuntime } from "../src/platform/server-conversation-runtime.js";

const workspaceId = "a".repeat(32);
const threadId = "b".repeat(32);
const metadata = {
  response_id: "proactive-response",
  response_ordinal: 0,
  response_segment_count: 3,
};

function historyRuntime(parts: ReadonlyArray<Record<string, unknown>>) {
  const calls: string[] = [];
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      calls.push(request.action);
      const server = request.action === "conversation.messages_list";
      assert.equal(request.effect, "read_only");
      assert.equal(
        request.content_id,
        server ? "server.conversation" : "framework.beichen",
      );
      assert.deepEqual(
        request.arguments,
        server
          ? { thread_id: threadId, before_thread_sequence: null, limit: 60 }
          : { cursor: null },
      );
      const messages = parts.map((part, index) =>
        server
          ? {
              message_id: (index + 1).toString(16).padStart(32, "0"),
              thread_id: threadId,
              author_member_id: "c".repeat(32),
              author_display_name: "北辰",
              author_role_id: "framework",
              author_role_label: "北辰",
              author_role_kind: "member",
              reply_to_message_id: null,
              body_text: "已送达部分",
              thread_sequence: index + 1,
              workspace_event_sequence: index + 1,
              created_at_unix_ms: index + 1,
              ...part,
            }
          : {
              message_id: `proactive:${index}`,
              role: "assistant",
              text: "已送达部分",
              created_at_unix_ms: index + 1,
              ...part,
            },
      );
      return {
        content_id: request.content_id,
        action: request.action,
        data: server
          ? {
              message_page: {
                thread_id: threadId,
                messages,
                next_before_thread_sequence: null,
              },
            }
          : { messages, next_cursor: null },
      };
    },
  };
  return { runtime, calls };
}

function present(
  parts: ReadonlyArray<FrameworkOutputMetadata & { text: string }>,
) {
  const outputs = presentFrameworkOutputs(
    parts,
    (row) => row.text,
    () => true,
  );
  assert.equal(outputs.length, 1);
  const output = outputs[0];
  assert.ok(output);
  return output;
}

test("optional publication metadata validates the exact enum and nullable public code", () => {
  assert.equal(hasValidFrameworkOutputMetadata({}), true);
  assert.equal(hasValidFrameworkOutputMetadata(metadata), true);
  for (const status of ["delivered", "failed", "publication_uncertain"]) {
    assert.equal(
      hasValidFrameworkOutputMetadata({
        ...metadata,
        response_delivery_status: status,
        response_error_code: null,
      }),
      true,
    );
  }
  for (const fields of [
    { response_delivery_status: "pending" },
    { response_delivery_status: "completed" },
    { response_delivery_status: null },
    { response_error_code: 1 },
    { response_error_code: { code: "framework.delivery_failed" } },
  ]) {
    assert.equal(
      hasValidFrameworkOutputMetadata({ ...metadata, ...fields }),
      false,
    );
  }
  assert.equal(
    hasValidFrameworkOutputMetadata({ response_delivery_status: "failed" }),
    false,
  );
  assert.equal(
    hasValidFrameworkOutputMetadata({ response_error_code: null }),
    false,
  );
});

test("personal and server history preserve proactive failure evidence without inventing runs or extra reads", async () => {
  for (const status of ["failed", "publication_uncertain"] as const) {
    const fixture = historyRuntime([
      {
        ...metadata,
        response_delivery_status: status,
        response_error_code: `framework.${status === "failed" ? "delivery_failed" : status}`,
      },
    ]);
    const personal = await readFrameworkMessages(fixture.runtime, workspaceId);
    const server = await createServerConversationRuntime(
      fixture.runtime,
    ).messages(workspaceId, threadId, { limit: 60 });
    assert.equal(personal.framework_runs, undefined);
    assert.equal(server.framework_runs, undefined);
    for (const messages of [
      personal.messages,
      server.messages.map((row) => ({ ...row, text: row.body_text })),
    ]) {
      const output = present(messages);
      assert.equal(output.deliveryStatus, status);
      assert.equal(output.complete, false);
      assert.equal(output.contentComplete, false);
      const html = renderToStaticMarkup(
        <FrameworkOutputDeliveryNotice {...output} />,
      );
      assert.match(html, /role="alert"/);
      assert.match(
        html,
        status === "failed" ? /回复送达失败/ : /回复送达未确认/,
      );
      assert.match(html, /已显示部分内容/);
      assert.match(html, /framework\.(delivery_failed|publication_uncertain)/);
      assert.doesNotMatch(html, /等待|正在|完整送达|spin|loader/);
    }
    assert.deepEqual(fixture.calls, [
      "framework.messages",
      "conversation.messages_list",
    ]);
  }
});

test("both history parsers reject invalid optional metadata instead of silently claiming completion", async () => {
  for (const fields of [
    { ...metadata, response_delivery_status: "pending" },
    { ...metadata, response_delivery_status: "failed", response_error_code: 4 },
    { response_delivery_status: "failed" },
  ]) {
    const fixture = historyRuntime([fields]);
    await assert.rejects(
      readFrameworkMessages(fixture.runtime, workspaceId),
      /记录无效/,
    );
    await assert.rejects(
      createServerConversationRuntime(fixture.runtime).messages(
        workspaceId,
        threadId,
        {
          limit: 60,
        },
      ),
      /invalid message page/,
    );
  }
});

test("overlapping personal history pages replace old prefix metadata without duplicate bubbles", () => {
  const prefix = {
    ...metadata,
    message_id: "proactive:0",
    session_id: "session",
    role: "assistant" as const,
    text: "已送达部分",
    created_at_unix_ms: 2,
  };
  const merged = mergeFrameworkMessages(
    [prefix],
    [
      {
        message_id: "older:user",
        role: "user",
        text: "较早消息",
        created_at_unix_ms: 1,
      },
      {
        ...prefix,
        response_delivery_status: "failed",
        response_error_code: "framework.delivery_failed",
      },
    ],
  );
  assert.deepEqual(
    merged.map((message) => message.message_id),
    ["older:user", "proactive:0"],
  );
  const output = present(
    merged.filter((message) => message.role === "assistant"),
  );
  assert.equal(output.deliveryStatus, "failed");
  assert.equal(output.complete, false);
  assert.equal(output.errorCode, "framework.delivery_failed");
  assert.match(
    renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...output} />),
    /回复送达失败/,
  );
});

test("complete presentation requires every ordinal and delivered evidence on every segment", () => {
  const parts = [2, 0, 1].map((ordinal) => ({
    ...metadata,
    response_ordinal: ordinal,
    response_delivery_status: "delivered" as const,
    response_error_code: null,
    text: `${ordinal}:${"x".repeat(3000)}`,
  }));
  const output = present(parts);
  assert.equal(
    output.text,
    [0, 1, 2].map((ordinal) => `${ordinal}:${"x".repeat(3000)}`).join(""),
  );
  assert.equal(output.contentComplete, true);
  assert.equal(output.complete, true);
  assert.equal(
    renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...output} />),
    "",
  );

  const gap = present(parts.filter((part) => part.response_ordinal !== 1));
  assert.equal(gap.complete, false);
  assert.equal(gap.deliveryStatus, "delivered");
  assert.match(
    renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...gap} />),
    /回复内容尚未完整加载/,
  );
  const mismatchedCount = presentFrameworkOutputs(
    parts.map((part, index) => ({
      ...part,
      response_segment_count: index === 0 ? 4 : 3,
    })),
    (row) => row.text,
    () => true,
  );
  assert.deepEqual(mismatchedCount.map((row) => row.text), parts.map((part) => part.text));
  for (const row of mismatchedCount) {
    assert.equal(row.segments.length, 1);
    assert.equal(row.responseId, null);
    assert.equal(row.complete, false);
    assert.equal(row.contentComplete, false);
    assert.equal(row.deliveryStatus, null);
  }
});

test("legacy or mixed evidence stays objectively unconfirmed even when all content is loaded", () => {
  const legacy = [0, 1, 2].map((ordinal) => ({
    ...metadata,
    response_ordinal: ordinal,
    text: `part-${ordinal}`,
  }));
  for (const parts of [
    legacy,
    legacy.map((part, index) => ({
      ...part,
      ...(index === 0
        ? { response_delivery_status: "delivered" as const }
        : {}),
    })),
  ]) {
    const output = present(parts);
    assert.equal(output.contentComplete, true);
    assert.equal(output.complete, false);
    assert.equal(output.deliveryStatus, null);
    const html = renderToStaticMarkup(
      <FrameworkOutputDeliveryNotice {...output} />,
    );
    assert.match(html, /完整投递未确认/);
    assert.doesNotMatch(html, /等待|正在|spin|loader/);
  }
  const prefix = present(legacy.slice(0, 1));
  assert.match(
    renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...prefix} />),
    /已显示部分内容，完整投递未确认/,
  );
});

test("terminal failure or uncertainty is never overridden by full ordinals or other delivered rows", () => {
  for (const status of ["failed", "publication_uncertain"] as const) {
    const output = present(
      [0, 1, 2].map((ordinal) => ({
        ...metadata,
        response_ordinal: ordinal,
        response_delivery_status:
          ordinal === 1 ? status : ("delivered" as const),
        response_error_code: ordinal === 1 ? `framework.${status}` : null,
        text: `part-${ordinal}`,
      })),
    );
    assert.equal(output.contentComplete, true);
    assert.equal(output.complete, false);
    assert.equal(output.deliveryStatus, status);
    assert.equal(output.errorCode, `framework.${status}`);
    assert.match(
      renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...output} />),
      /role="alert"/,
    );
  }
});

test("normal messages remain unchanged and do not inherit assistant publication notices", () => {
  const [output] = presentFrameworkOutputs(
    [
      {
        ...metadata,
        response_delivery_status: "failed" as const,
        text: "普通消息",
      },
    ],
    (row) => row.text,
    () => false,
  );
  assert.ok(output);
  assert.equal(output.text, "普通消息");
  assert.equal(output.responseId, null);
  assert.equal(output.complete, true);
  assert.equal(
    renderToStaticMarkup(<FrameworkOutputDeliveryNotice {...output} />),
    "",
  );
});
