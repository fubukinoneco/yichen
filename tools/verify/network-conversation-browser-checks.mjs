import assert from "node:assert/strict";

export async function verifyNetworkDeliveryAndSend(page) {
  await page.getByRole("button", { name: "批准", exact: true }).waitFor();
  const baseline = await page.evaluate(() =>
    window.networkConversationTest.getSnapshot(),
  );
  await page.evaluate(() => {
    window.networkConversationTest.resetCalls();
    window.networkConversationTest.deferNextRead("framework.messages");
  });
  const composer = page.getByRole("textbox", { name: "发送给远端北辰" });
  for (const text of ["first accepted", "second accepted", "third accepted"]) {
    await composer.fill(text);
    await page.getByRole("button", { name: "发送", exact: true }).click();
    await page.waitForFunction(
      (count) =>
        window.networkConversationTest.calls.filter(
          (call) => call.action === "framework.send",
        ).length === count,
      text.startsWith("first") ? 1 : text.startsWith("second") ? 2 : 3,
    );
    await page.waitForFunction(
      () => !document.querySelector('[aria-label="发送给远端北辰"]').disabled,
    );
  }
  assert.equal(
    await page.evaluate(() => window.networkConversationTest.pendingReads()),
    1,
  );
  const waitingCalls = await page.evaluate(
    () => window.networkConversationTest.calls,
  );
  assert.equal(
    waitingCalls.filter((call) => call.action === "framework.messages").length,
    1,
  );
  assert.equal(
    new Set(
      waitingCalls
        .filter((call) => call.action === "framework.send")
        .map((call) => call.idempotency_key),
    ).size,
    3,
  );
  await page.evaluate(() => window.networkConversationTest.releaseReads());
  await page.waitForFunction(
    () =>
      window.networkConversationTest.calls.filter(
        (call) => call.action === "framework.messages",
      ).length === 2,
  );
  const failed = {
    ...baseline.personalMessages.find(
      (message) => message.role === "assistant",
    ),
    message_id: "orphan-prefix",
    request_id: "orphan",
    text: "PERSONAL_PARTIAL_PREFIX",
    response_id: "orphan-response",
    response_ordinal: 0,
    response_segment_count: 3,
    response_delivery_status: "failed",
    response_error_code: "framework.delivery_failed",
  };
  await page.evaluate((message) => {
    window.networkConversationTest.setSnapshot({
      personalMessages: [message],
      runs: [],
    });
    window.networkConversationTest.replaceRuntime();
  }, failed);
  await page.getByText("PERSONAL_PARTIAL_PREFIX", { exact: true }).waitFor();
  await page.getByRole("alert").filter({ hasText: "回复送达失败。" }).waitFor();
  assert.equal(
    await page.locator(".conversation-module__message .spin").count(),
    0,
  );
  assert.equal(
    await page.getByText("完整投递未确认。", { exact: true }).count(),
    0,
  );

  const uncertain = {
    ...baseline.serverMessages.find(
      (message) => message.author_role_id === "framework",
    ),
    body_text: "SERVER_UNCERTAIN_PREFIX",
    response_id: "orphan-server-response",
    response_ordinal: 0,
    response_segment_count: 3,
    response_delivery_status: "publication_uncertain",
    response_error_code: "framework.publication_uncertain",
  };
  await page.evaluate((message) => {
    window.networkConversationTest.setSnapshot({
      serverMessages: [message],
      runs: [],
    });
    window.networkConversationTest.setSurface("server");
  }, uncertain);
  await page.getByRole("button", { name: /^北辰，/ }).click();
  await page.getByText("SERVER_UNCERTAIN_PREFIX", { exact: true }).waitFor();
  await page
    .getByRole("alert")
    .filter({ hasText: "回复送达未确认。" })
    .waitFor();
  assert.equal(
    await page.locator(".conversation-module__message .spin").count(),
    0,
  );
  await page.evaluate(
    ({ messages, runs }) => {
      window.networkConversationTest.setSnapshot({
        serverMessages: messages,
        runs: [
          {
            ...runs[0],
            interaction: null,
            progress: null,
            error_code: "framework.state_projection_too_large",
          },
          runs[1],
        ],
      });
    },
    {
      messages: [...baseline.serverMessages.slice(0, 3), uncertain],
      runs: baseline.runs,
    },
  );
  await page.getByRole("button", { name: "刷新服务器对话" }).click();
  const compact = page
    .locator(".conversation-module__run")
    .filter({ hasText: "本次状态内容超出通信容量" });
  await compact.waitFor();
  assert.equal(
    await compact.getByRole("button", { name: "批准", exact: true }).count(),
    0,
  );
  assert.equal(
    await page.getByRole("textbox", { name: "本次请求的补充信息" }).isEnabled(),
    true,
  );
  await compact.getByRole("button", { name: "取消本次北辰请求" }).click();
  await page.waitForFunction(() =>
    window.networkConversationTest.calls.some(
      (call) =>
        call.action === "conversation.framework_cancel" &&
        call.arguments.run_id === "run-confirm",
    ),
  );
  console.log(
    "PASS: accepted sends release the composer during a delayed read, share one successor read; partial delivery failures show factual states; oversized state stays cancellable without enabling approval or blocking another interaction.",
  );
}

export async function verifyNetworkConversation(page) {
  const refreshPersonal = () =>
    page.getByRole("button", { name: "刷新远端对话" }).click();
  const frames = () =>
    page.evaluate(
      () =>
        new Promise((done) =>
          requestAnimationFrame(() => requestAnimationFrame(done)),
        ),
    );
  await page.getByRole("button", { name: "批准", exact: true }).waitFor();
  await page
    .getByRole("button", { name: "提交补充信息", exact: true })
    .waitFor();
  const baseline = await page.evaluate(() =>
    window.networkConversationTest.getSnapshot(),
  );
  const longMessage = page
    .locator(".conversation-module__message")
    .filter({ hasText: "LONG_HEAD:" });
  assert.equal(await longMessage.count(), 1);
  assert.ok((await longMessage.textContent()).includes(":LONG_TAIL"));
  await page.waitForFunction(() =>
    window.networkConversationTest.lastVisible?.latestMessages.some(
      (message) =>
        message.body.startsWith("LONG_HEAD:") &&
        message.body.endsWith(":LONG_TAIL"),
    ),
  );

  await page.getByRole("button", { name: "批准", exact: true }).click();
  await page
    .getByRole("button", { name: "批准", exact: true })
    .waitFor({ state: "detached" });
  await page
    .getByRole("textbox", { name: "本次请求的补充信息" })
    .fill("scoped input answer");
  await page.getByRole("button", { name: "提交补充信息", exact: true }).click();
  await page
    .getByRole("button", { name: "提交补充信息", exact: true })
    .waitFor({ state: "detached" });
  await page.getByRole("button", { name: "取消本次北辰请求" }).first().click();
  await frames();
  const mutations = await page.evaluate(() =>
    window.networkConversationTest.calls.filter(
      (call) => call.effect === "mutation",
    ),
  );
  const responses = mutations.filter(
    (call) => call.action === "framework.respond",
  );
  assert.equal(responses.length, 2);
  assert.equal(responses[0].arguments.run_id, "run-confirm");
  assert.equal(responses[0].arguments.interaction_id, "interaction-confirm");
  assert.equal(responses[0].arguments.decision, "approve");
  assert.equal(responses[1].arguments.run_id, "run-input");
  assert.equal(responses[1].arguments.text, "scoped input answer");
  assert.ok(mutations.some((call) => call.action === "framework.cancel"));
  assert.ok(!mutations.some((call) => call.action === "framework.send"));

  const gap = Array.from({ length: 40 }, (_, index) => ({
    message_id: `gap:${index + 1}`,
    request_id: `gap-request:${index + 1}`,
    role: "assistant",
    text: `GAP-${index + 1}-END`,
    created_at_unix_ms: 1_800_000_001_000 + index,
  }));
  await page.evaluate(
    (messages) =>
      window.networkConversationTest.setSnapshot({
        personalMessages: messages,
        pageSize: 2,
        runPageSize: 1,
      }),
    [...baseline.personalMessages, ...gap],
  );
  await refreshPersonal();
  await page.getByText("GAP-40-END", { exact: true }).waitFor();
  assert.equal(
    await page
      .locator(".conversation-module__message")
      .filter({ hasText: "GAP-" })
      .count(),
    40,
  );
  await page.waitForFunction(() =>
    window.networkConversationTest.calls.some(
      (call) =>
        call.action === "framework.messages" &&
        call.arguments.run_cursor !== undefined,
    ),
  );
  await page.evaluate(() =>
    window.networkConversationTest.failNextRead(
      "framework.profile",
      "beichen.conversation_history_busy",
    ),
  );
  await refreshPersonal();
  assert.equal(await page.getByText("GAP-40-END", { exact: true }).count(), 1);
  assert.equal(await page.locator('[role="alert"]').count(), 0);
  assert.equal(
    await page.getByRole("textbox", { name: "发送给远端北辰" }).isEnabled(),
    true,
  );

  await page.evaluate(() =>
    window.networkConversationTest.deferNextRead("framework.messages"),
  );
  await refreshPersonal();
  await page.waitForFunction(
    () => window.networkConversationTest.pendingReads() === 1,
  );
  await page.evaluate(() => {
    window.networkConversationTest.setSnapshot({
      personalMessages: [
        {
          message_id: "fresh-scope",
          role: "assistant",
          text: "FRESH_RUNTIME_ONLY",
          created_at_unix_ms: 1_800_000_002_000,
        },
      ],
      runs: [],
    });
    window.networkConversationTest.replaceRuntime();
  });
  await page.getByText("FRESH_RUNTIME_ONLY", { exact: true }).waitFor();
  await page.evaluate(() => window.networkConversationTest.releaseReads());
  await frames();
  assert.equal(await page.getByText("GAP-40-END", { exact: true }).count(), 0);

  await page.evaluate((snapshot) => {
    window.networkConversationTest.setSnapshot({
      ...snapshot,
      pageSize: 30,
      runPageSize: 1,
    });
    window.networkConversationTest.resetCalls();
    window.networkConversationTest.setSurface("server");
  }, baseline);
  await page.getByRole("button", { name: /^北辰，/ }).click();
  await page.getByRole("button", { name: "批准", exact: true }).waitFor();
  const serverLong = page
    .locator(".conversation-module__message")
    .filter({ hasText: "LONG_HEAD:" });
  assert.equal(await serverLong.count(), 1);
  assert.ok((await serverLong.textContent()).includes(":LONG_TAIL"));
  await page.getByRole("button", { name: "拒绝", exact: true }).click();
  await page
    .getByRole("button", { name: "拒绝", exact: true })
    .waitFor({ state: "detached" });
  await page
    .getByRole("textbox", { name: "本次请求的补充信息" })
    .fill("server scoped answer");
  await page.getByRole("button", { name: "提交补充信息", exact: true }).click();
  await page
    .getByRole("button", { name: "提交补充信息", exact: true })
    .waitFor({ state: "detached" });
  const serverCalls = await page.evaluate(
    () => window.networkConversationTest.calls,
  );
  const serverResponses = serverCalls.filter(
    (call) => call.action === "conversation.framework_respond",
  );
  assert.equal(serverResponses.length, 2);
  assert.equal(serverResponses[0].arguments.decision, "reject");
  assert.equal(serverResponses[1].arguments.text, "server scoped answer");
  assert.ok(
    serverResponses.every(
      (call) => call.arguments.thread_id === "c".repeat(32),
    ),
  );
  assert.ok(
    !serverCalls.some((call) => call.action === "conversation.message_send"),
  );

  const serverGap = Array.from({ length: 40 }, (_, index) => ({
    ...baseline.serverMessages[2],
    message_id: (index + 7).toString(16).padStart(32, "0"),
    body_text: `SERVER-GAP-${index + 1}-END`,
    thread_sequence: index + 7,
    workspace_event_sequence: index + 7,
    created_at_unix_ms: 1_800_000_003_000 + index,
  }));
  await page.evaluate(
    (messages) =>
      window.networkConversationTest.setSnapshot({
        serverMessages: messages,
        pageSize: 2,
      }),
    [...baseline.serverMessages, ...serverGap],
  );
  await page.getByRole("button", { name: "刷新服务器对话" }).click();
  await page.getByText("SERVER-GAP-40-END", { exact: true }).waitFor();
  assert.equal(
    await page
      .locator(".conversation-module__message")
      .filter({ hasText: "SERVER-GAP-" })
      .count(),
    40,
  );
  await page.waitForFunction(() =>
    window.networkConversationTest.calls.some(
      (call) =>
        call.action === "conversation.read_update" &&
        call.arguments.last_read_thread_sequence === 46,
    ),
  );
  await page.evaluate(() => window.networkConversationTest.setActive(false));
  await frames();
  assert.equal(
    await page.evaluate(() => window.networkConversationTest.lastVisible),
    null,
  );
  console.log(
    "PASS: personal/server scoped controls, full output and pixel projection, run pagination, reconnect catch-up, deferred reads, read cursor and late-runtime fencing in a real browser.",
  );
}
