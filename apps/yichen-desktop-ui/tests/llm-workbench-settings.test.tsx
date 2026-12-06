import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { BeichenChannelSettings } from "../src/components/settings/beichen/channel-settings.js";

import {
  LlmWorkbenchSettingsPanel,
  llmWorkbenchDraft,
  llmWorkbenchPatch,
  llmWorkbenchSectionPatch,
  OcrModelPolicy,
  ProviderChannelEditSession,
  parseProviderJsonObject,
  parseProviderModelDefaultParameters,
} from "../src/components/settings/llm-workbench-settings.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { createBeichenChannelsRuntime, type BeichenSearchChannels, type BeichenSearchMutation } from "../src/platform/beichen-channels-runtime.js";
import { createWorkbenchChannelCacheRuntime, type WorkbenchChannelCacheStatus } from "../src/platform/llm-workbench-channel-cache.js";
import { createChildModelNotesRuntime } from "../src/platform/workbench-child-model-notes.js";
import type {
  LlmWorkbenchControlApplyResult,
  LlmWorkbenchControlSettingsPatch,
  LlmWorkbenchControlSnapshot,
  LlmWorkbenchProviderCatalogSnapshot,
  LlmWorkbenchProviderChannel,
  LlmWorkbenchProviderChannelProjection,
  LlmWorkbenchRuntimePort,
} from "../src/platform/llm-workbench-runtime.js";
import { llmWorkbenchRuntime } from "../src/platform/llm-workbench-runtime.js";

import { snapshot, providerSnapshot } from "./fixtures/workbench-settings-data.js";

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

function applied(revision: number, patch: LlmWorkbenchControlSettingsPatch): LlmWorkbenchControlApplyResult {
  return { schema_version: "2.0", operation: "llm.control.apply.result", disposition: "applied", error: null,
    expected_settings_revision: revision, previous_settings_revision: revision, settings_revision: revision + 1,
    changes: Object.keys(patch).map((field_name) => ({ field_name, effect_boundary: "next-task" })),
    receipt: { command_id: "fixture-command", request_sha256: "a".repeat(64), replayed: false,
      domain_receipt_ref: "fixture-receipt", recorded_at_unix_ms: 1, committed_sequence: null, resulting_generation: null } };
}

function projectChannel(channel: LlmWorkbenchProviderChannel): LlmWorkbenchProviderChannelProjection {
  const routable = channel.channel_role === "chat";
  return {
    channel,
    credential: channel.auth_kind === "none" ? null : {
      ...required(required(providerSnapshot.channels[0]).credential),
      credential_ref: `credential:${channel.channel_id}`,
    },
    routable,
    unavailable_reason: routable ? null : "non-chat-channel-not-supported",
  };
}

function providerTestPort(
  initialCatalog = providerSnapshot,
  canonicalize: (channel: LlmWorkbenchProviderChannel) => LlmWorkbenchProviderChannel = (channel) => channel,
) {
  let catalog = initialCatalog;
  const calls: Array<
    Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
  > = [];
  const port: LlmWorkbenchRuntimePort = {
    ...llmWorkbenchRuntime,
    providerManagementSnapshot: async () => catalog,
    providerManagementApply: async (...args) => {
      calls.push(args);
      const [revision, mutation] = args;
      assert.equal(mutation.mutation_kind, "put_channel");
      if (mutation.mutation_kind !== "put_channel")
        throw new Error("unexpected mutation");
      const otherChannels = catalog.channels.filter(
        (item) => item.channel.channel_id !== mutation.channel.channel_id,
      );
      const reply = {
        ...catalog,
        catalog_revision: revision + 1,
        channels: [...otherChannels, projectChannel(mutation.channel)],
      };
      catalog = {
        ...reply,
        channels: [...otherChannels, projectChannel(canonicalize(mutation.channel))],
      };
      return {
        catalog: { disposition: "applied", snapshot: reply, receipt: {
          mutation_kind: mutation.mutation_kind, channel_id: mutation.channel.channel_id,
          expected_revision: revision, catalog_revision: revision + 1,
        } },
        runtime: { state: "applied", catalog_revision: revision + 1 },
      };
    },
  };
  return { port, calls };
}

test("one channel save includes edited model, enabled state and new key", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  const draft = required(editor.getSnapshot().draft);
  editor.edit({
    ...draft,
    enabled: true,
    models: [{ ...required(draft.models[0]), model_id: "edited-model" }],
  });
  editor.editCredential("test-placeholder-key");
  assert.equal(await editor.save(port), true);
  assert.equal(calls.length, 1);
  const [revision, mutation, key] = required(calls[0]);
  assert.equal(revision, 9);
  assert.ok(key);
  assert.equal(mutation.mutation_kind, "put_channel");
  if (mutation.mutation_kind !== "put_channel")
    throw new Error("wrong mutation");
  assert.equal(mutation.channel.enabled, true);
  assert.equal(mutation.channel.models[0]?.model_id, "edited-model");
  assert.equal(mutation.credential_action, "set");
  assert.equal(mutation.expected_credential_generation, 3);
  assert.equal(mutation.credential_value, "test-placeholder-key");
  assert.equal(editor.getSnapshot().credentialValue, "");
  assert.equal(editor.getSnapshot().draft?.enabled, true);
  assert.equal(editor.getSnapshot().dirty, false);
  assert.equal(editor.getSnapshot().busy, false);
});

test("new channel accepts key and enablement before its first save", async () => {
  const editor = new ProviderChannelEditSession({
    ...providerSnapshot,
    channels: [],
  });
  const { port, calls } = providerTestPort();
  editor.create();
  editor.edit({
    ...required(editor.getSnapshot().draft),
    channel_id: "new",
    provider_id: "openai",
    base_url: "https://example.test/v1",
    enabled: true,
    models: [
      required(
        required(
          new ProviderChannelEditSession(providerSnapshot).getSnapshot().draft,
        ).models[0],
      ),
    ],
  });
  editor.editCredential("new-test-key");
  assert.equal(await editor.save(port), true);
  const mutation = required(calls[0])[1];
  assert.equal(mutation.mutation_kind, "put_channel");
  if (mutation.mutation_kind !== "put_channel")
    throw new Error("wrong mutation");
  assert.equal(mutation.expected_credential_generation, 0);
  assert.equal(mutation.credential_action, "set");
  assert.equal(mutation.channel.enabled, true);
});

test("the first OpenAI channel write uses the durable protocol options", async () => {
  for (const [adapter, baseUrl, apiVariant, expected] of [
    ["openai", " HTTPS://API.OPENAI.COM/V1/// ", undefined, "responses"],
    ["openai", "https://example.test/v1", null, "openai_chat_completions"],
    ["openai", "https://example.test/v1", "responses", "responses"],
    ["openai", "https://ark.cn-beijing.volces.com/api/coding/v3/", "responses", "openai_chat_completions"],
    ["openai", "https://api.openai.com/v1", "openai_chat_completions", "openai_chat_completions"],
    ["volcengine", "https://example.test/v1", undefined, undefined],
  ] as const) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    const { port, calls } = providerTestPort();
    editor.create();
    editor.edit({
      ...required(editor.getSnapshot().draft),
      channel_id: "protocol-test",
      provider_id: adapter,
      adapter,
      base_url: baseUrl,
      optionsText: JSON.stringify({ api_variant: apiVariant, extension: true }),
    });
    assert.equal(await editor.save(port), true);
    assert.equal(calls.length, 1);
    const mutation = required(calls[0])[1];
    if (mutation.mutation_kind !== "put_channel") throw new Error("wrong mutation");
    assert.deepEqual(mutation.channel.options, {
      ...(expected === undefined ? {} : { api_variant: expected }),
      extension: true,
    });
  }
});

test("an invalid explicit OpenAI protocol still reaches the existing rejection path", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  const draft = {
    ...required(editor.getSnapshot().draft),
    adapter: "openai",
    base_url: "https://ark.cn-beijing.volces.com/api/coding/v3",
    optionsText: '{"api_variant":"invalid"}',
  };
  editor.edit(draft);
  assert.equal(await editor.save({
    ...port,
    providerManagementApply: async (...args) => {
      calls.push(args);
      throw { code: "llm.workbench.providers.channel_invalid" };
    },
  }), false);
  const mutation = required(calls[0])[1];
  if (mutation.mutation_kind !== "put_channel") throw new Error("wrong mutation");
  assert.equal(mutation.channel.options.api_variant, "invalid");
  assert.equal(editor.getSnapshot().draft, draft);
  assert.equal(editor.getSnapshot().locked, false);
});

test("new channels use the existing eight workbench roles and stay selected after save", async () => {
  for (const [role, adapter] of [
    ["chat", "openai"],
    ["vision", "volcengine"],
    ["embedding", "qwen"],
    ["rerank", "glm"],
    ["image_generation", "openai"],
    ["video_generation", "volcengine"],
    ["speech_to_text", "ollama"],
    ["text_to_speech", "deepseek"],
  ] as const) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    const { port, calls } = providerTestPort();
    editor.select(role);
    editor.create();
    const draft = required(editor.getSnapshot().draft);
    assert.equal(draft.channel_role, role);
    editor.edit({
      ...draft,
      channel_id: `fixture-${role}`,
      provider_id: adapter,
      adapter,
      auth_kind: adapter === "ollama" ? "none" : "bearer",
      base_url: "https://provider.test/v1",
    });
    assert.equal(await editor.save(port), true);
    const mutation = required(calls[0])[1];
    assert.equal(mutation.mutation_kind, "put_channel");
    if (mutation.mutation_kind !== "put_channel") throw new Error("wrong mutation");
    assert.equal(mutation.channel.channel_role, role);
    assert.equal(mutation.channel.enabled, false);
    assert.equal(editor.getSnapshot().role, role);
    assert.equal(editor.getSnapshot().projection?.channel.channel_id, `fixture-${role}`);
  }
});

test("a saved channel uses the authoritative projection and stays selected after moving between roles", async () => {
  const original = required(providerSnapshot.channels[0]).channel;
  const openai = projectChannel({
    ...original,
    channel_id: "openai-vision-capable",
    provider_id: "openai",
    adapter: "openai",
    base_url: "https://api.openai.com/v1",
    options: {},
    models: [{ ...required(original.models[0]), capabilities: ["vision_input"] }],
  });
  const unrelatedVision = projectChannel({
    ...original, channel_id: "vision-other", channel_role: "vision", enabled: false, models: [],
  });
  const initial = { ...providerSnapshot, channels: [unrelatedVision, projectChannel(original), openai] };
  const editor = new ProviderChannelEditSession(initial);
  const { port } = providerTestPort(initial, (channel) => ({
    ...channel,
    options: { ...channel.options, api_variant: "responses" },
    models: channel.models.map((model) => ({ ...model, capabilities: [...model.capabilities].sort() })),
  }));
  editor.select("vision", openai.channel.channel_id);
  const draft = required(editor.getSnapshot().draft);
  editor.edit({ ...draft, models: [{ ...required(draft.models[0]), capabilitiesText: "zeta, alpha" }] });
  assert.equal(await editor.save(port), true);
  const state = editor.getSnapshot();
  assert.equal(state.role, "chat");
  assert.equal(state.projection?.channel.channel_id, openai.channel.channel_id);
  assert.equal(state.draft?.options.api_variant, "responses");
  assert.equal(state.draft?.models[0]?.capabilitiesText, "alpha, zeta");
  assert.equal(state.notice, "渠道已保存");

  editor.edit({ ...required(state.draft), channel_role: "text_to_speech", enabled: false, models: [] });
  assert.equal(await editor.save(port), true);
  assert.equal(editor.getSnapshot().role, "text_to_speech");
  assert.equal(editor.getSnapshot().projection?.channel.channel_id, openai.channel.channel_id);
  assert.equal(editor.getSnapshot().projection?.routable, false);
  assert.equal(editor.getSnapshot().baselineRevision, 11);
});

test("the JSON output declaration saves once through the channel catalog without replacing credentials", async () => {
  const original = required(providerSnapshot.channels[0]).channel;
  const model = { ...required(original.models[0]), capabilities: ["tool_calling", "structured_output", "vision_input"] };
  const initial = { ...providerSnapshot, channels: [projectChannel({ ...original, models: [model] })] };
  const editor = new ProviderChannelEditSession(initial);
  const { port, calls } = providerTestPort(initial);
  const draft = required(editor.getSnapshot().draft);
  const editable = required(draft.models[0]);
  assert.equal(editable.structuredOutput, true);
  assert.equal(editable.capabilitiesText, "tool_calling, vision_input");
  editor.edit({ ...draft, models: [{ ...editable, structuredOutput: false }] });
  assert.equal(await editor.save(port), true);
  const removed = required(calls[0])[1];
  assert.equal(removed.mutation_kind, "put_channel");
  if (removed.mutation_kind !== "put_channel") throw new Error("wrong mutation");
  assert.deepEqual(removed.channel.models[0]?.capabilities, ["tool_calling", "vision_input"]);
  assert.equal(removed.credential_action, "keep");

  const updated = required(editor.getSnapshot().draft);
  editor.edit({ ...updated, models: [{ ...required(updated.models[0]), structuredOutput: true }] });
  assert.equal(await editor.save(port), true);
  assert.equal(calls.length, 2);
  const enabled = required(calls[1])[1];
  assert.equal(enabled.mutation_kind, "put_channel");
  if (enabled.mutation_kind !== "put_channel") throw new Error("wrong mutation");
  assert.deepEqual([...(enabled.channel.models[0]?.capabilities ?? [])].sort(), [...model.capabilities].sort());
  assert.equal(enabled.credential_action, "keep");
  assert.equal(editor.getSnapshot().draft?.models[0]?.structuredOutput, true);
});

test("enabled channels require a model while disabled empty channels remain valid", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  editor.edit({ ...required(editor.getSnapshot().draft), models: [] });
  editor.editCredential("unsaved-placeholder-key");
  assert.equal(await editor.save(port), false);
  assert.equal(calls.length, 0);
  assert.match(editor.getSnapshot().error ?? "", /没有填写模型/u);
  assert.equal(editor.getSnapshot().busy, false);
  assert.equal(editor.getSnapshot().locked, false);
  assert.equal(editor.getSnapshot().dirty, true);
  assert.equal(editor.getSnapshot().credentialValue, "unsaved-placeholder-key");
  editor.edit({ ...required(editor.getSnapshot().draft), enabled: false });
  assert.equal(await editor.save(port), true);
  assert.equal(calls.length, 1);
});

test("channel input validation identifies incomplete models and common field limits before IPC", async () => {
  const initial = required(
    new ProviderChannelEditSession(providerSnapshot).getSnapshot().draft,
  );
  const model = required(initial.models[0]);
  for (const [patch, expected] of [
    [{ models: [{ ...model, model_id: " " }] }, /模型 1没有填写模型 ID/u],
    [
      { models: [{ ...model, provider_model: " " }] },
      /模型 1没有填写提供商模型名/u,
    ],
    [{ models: [{ ...model, operations: [] }] }, /至少需要选择一种支持的操作/u],
    [
      { models: [model, { ...model, draft_key: "duplicate" }] },
      /模型 ID 重复/u,
    ],
    [{ base_url: "not-an-address" }, /基础地址不正确/u],
    [
      { base_url: "https://example.test/v1?key=private-placeholder" },
      /基础地址不正确/u,
    ],
    [{ base_url: "http://example.test/v1" }, /必须使用 HTTPS/u],
    [{ max_concurrent: 0 }, /1 到 32/u],
    [{ max_concurrent: 33 }, /1 到 32/u],
    [{ max_concurrent: 1.5 }, /1 到 32/u],
  ] as const) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    const { port, calls } = providerTestPort();
    editor.edit({ ...initial, ...patch });
    assert.equal(await editor.save(port), false);
    assert.equal(calls.length, 0);
    assert.match(editor.getSnapshot().error ?? "", expected);
    assert.doesNotMatch(
      editor.getSnapshot().error ?? "",
      /private-placeholder/u,
    );
    assert.equal(editor.getSnapshot().locked, false);
  }
  for (const base_url of [
    "http://localhost:8080/v1",
    "http://127.0.0.2:8080/v1",
    "http://[::1]:8080/v1",
  ]) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    const { port } = providerTestPort();
    editor.edit({ ...initial, base_url });
    assert.equal(await editor.save(port), true);
  }
});

test("server input and business rejections preserve drafts and permit correction with a fresh request", async () => {
  for (const suffix of [
    "models_required",
    "model_invalid",
    "models_duplicate",
    "base_url_invalid",
    "base_url_insecure",
    "adapter_unsupported",
    "authentication_invalid",
    "concurrency_invalid",
    "channel_invalid",
    "credential_invalid",
    "credential_required",
    "credential_not_supported",
    "auth_kind_immutable",
    "system_managed",
    "channel_not_found",
    "receipt_capacity_exhausted",
  ]) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    const { port } = providerTestPort();
    editor.editCredential("rejected-placeholder-key");
    const attempts: Array<
      Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
    > = [];
    const rejectingPort = {
      ...port,
      providerManagementApply: async (
        ...args: Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
      ) => {
        attempts.push(args);
        if (attempts.length === 1)
          throw new DesktopRuntimeError(
            `llm.workbench.providers.${suffix}`,
            "fixture-trace",
          );
        return port.providerManagementApply(...args);
      },
    };
    assert.equal(await editor.save(rejectingPort), false);
    assert.equal(editor.getSnapshot().busy, false);
    assert.equal(editor.getSnapshot().locked, false);
    assert.equal(editor.getSnapshot().reconciliationRequired, false);
    assert.equal(editor.getSnapshot().dirty, true);
    assert.equal(editor.getSnapshot().baselineRevision, 9);
    assert.equal(
      editor.getSnapshot().credentialValue,
      "rejected-placeholder-key",
    );
    assert.doesNotMatch(
      editor.getSnapshot().error ?? "",
      /渠道管理暂时不可用|rejected-placeholder-key/u,
    );
    editor.editCredential("corrected-placeholder-key");
    assert.equal(await editor.save(rejectingPort), true);
    assert.notEqual(required(attempts[0])[2], required(attempts[1])[2]);
  }
});

test("provider model-name length uses code points rather than UTF-16 units", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  const initial = required(editor.getSnapshot().draft);
  const model = required(initial.models[0]);
  const nonBmpCharacter = String.fromCodePoint(0x1d400);
  editor.edit({
    ...initial,
    models: [{ ...model, provider_model: nonBmpCharacter.repeat(256) }],
  });
  assert.equal(await editor.save(port), true);
  editor.edit({
    ...required(editor.getSnapshot().draft),
    models: [{ ...model, provider_model: nonBmpCharacter.repeat(257) }],
  });
  assert.equal(await editor.save(port), false);
  assert.equal(calls.length, 1);
  assert.match(editor.getSnapshot().error ?? "", /不能超过 256/u);
});

test("unclassified provider errors never show raw exception or credential text", () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  editor.fail(new Error("private-placeholder-key must not appear"));
  assert.equal(
    editor.getSnapshot().error,
    "渠道操作失败，请核对当前状态后重试。",
  );
});

test("blank key preserves existing secret; clear is staged and cannot silently disable channel", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  editor.edit({ ...required(editor.getSnapshot().draft), max_concurrent: 2 });
  await editor.save(port);
  const keep = required(calls[0])[1];
  assert.equal(keep.mutation_kind, "put_channel");
  if (keep.mutation_kind !== "put_channel") throw new Error("wrong mutation");
  assert.equal(keep.credential_action, "keep");
  assert.equal("credential_value" in keep, false);
  editor.toggleClearCredential();
  assert.equal(await editor.save(port), false);
  assert.equal(calls.length, 1);
  assert.equal(editor.getSnapshot().draft?.enabled, true);
  editor.edit({ ...required(editor.getSnapshot().draft), enabled: false });
  assert.equal(await editor.save(port), true);
  const clear = required(calls[1])[1];
  assert.equal(
    clear.mutation_kind === "put_channel" && clear.credential_action,
    "clear",
  );
});

test("catalog refresh preserves dirty model, key, enablement and original CAS baseline", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  editor.edit({ ...required(editor.getSnapshot().draft), enabled: false });
  editor.editCredential("unsaved-test-key");
  const draft = editor.getSnapshot().draft;
  editor.refresh({ ...providerSnapshot, catalog_revision: 22, channels: [] });
  assert.equal(editor.getSnapshot().draft, draft);
  assert.equal(editor.getSnapshot().credentialValue, "unsaved-test-key");
  assert.equal(editor.getSnapshot().baselineRevision, 9);
  await editor.save(port);
  assert.equal(required(calls[0])[0], 9);
});

test("refresh does not cancel a new unsaved channel", () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  editor.create();
  editor.editCredential("unsaved-test-key");
  editor.refresh({ ...providerSnapshot, catalog_revision: 10 });
  assert.equal(editor.getSnapshot().editingNew, true);
  assert.equal(editor.getSnapshot().credentialValue, "unsaved-test-key");
  assert.equal(editor.getSnapshot().baselineRevision, 9);
});

test("explicit rejection preserves inputs and unlocks editing without advancing revision", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  editor.editCredential("rejected-test-key");
  const { port } = providerTestPort();
  assert.equal(
    await editor.save({
      ...port,
      providerManagementApply: async () => {
        throw { code: "llm.workbench.providers.revision_conflict" };
      },
    }),
    false,
  );
  assert.equal(editor.getSnapshot().credentialValue, "rejected-test-key");
  assert.equal(editor.getSnapshot().locked, false);
  assert.equal(editor.getSnapshot().baselineRevision, 9);
  assert.equal(editor.getSnapshot().dirty, true);
  assert.equal(editor.getSnapshot().busy, false);
  assert.match(editor.getSnapshot().error ?? "", /渠道目录版本已变化/u);
});

test("unknown reply and publish failure retry the same immutable request and key", async () => {
  for (const failure of [
    new Error("lost response"),
    { code: "llm.workbench.providers.rebuild_failed" },
    { code: "llm.workbench.providers.active_tasks" },
  ]) {
    const editor = new ProviderChannelEditSession(providerSnapshot);
    editor.editCredential("retry-test-key");
    const { port } = providerTestPort();
    const calls: Array<
      Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
    > = [];
    const retryPort = {
      ...port,
      providerManagementApply: async (
        ...args: Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
      ) => {
        calls.push(args);
        if (calls.length === 1) throw failure;
        return port.providerManagementApply(...args);
      },
    };
    assert.equal(await editor.save(retryPort), false);
    if ("code" in failure && failure.code.endsWith(".active_tasks")) {
      assert.match(editor.getSnapshot().error ?? "", /活动任务.*同一请求/u);
    }
    if ("code" in failure && failure.code.endsWith(".rebuild_failed")) {
      assert.match(
        editor.getSnapshot().error ?? "",
        /渠道定义已写入.*运行时目录未同步.*同一请求/u,
      );
    }
    editor.editCredential("must-not-replace-pending-key");
    assert.equal(editor.getSnapshot().credentialValue, "retry-test-key");
    editor.refresh({ ...providerSnapshot, catalog_revision: 30 });
    assert.equal(await editor.save(retryPort), true);
    assert.deepEqual(calls[0], calls[1]);
  }
});

test("a replayed save does not select another channel when the current catalog no longer contains its target", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const channel = required(providerSnapshot.channels[0]).channel;
  const other = projectChannel({ ...channel, channel_id: "unrelated-chat" });
  const current = { ...providerSnapshot, catalog_revision: 12, channels: [other] };
  const calls: Array<Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>> = [];
  const { port } = providerTestPort();
  const runtime: LlmWorkbenchRuntimePort = {
    ...port,
    providerManagementApply: async (...args) => {
      calls.push(args);
      if (calls.length === 1) throw new Error("lost response");
      return {
        catalog: { disposition: "replayed", snapshot: current, receipt: { catalog_revision: 10 } },
        runtime: { state: "applied", catalog_revision: 12 },
      };
    },
  };
  editor.edit({ ...required(editor.getSnapshot().draft), max_concurrent: 3 });
  assert.equal(await editor.save(runtime), false);
  assert.equal(await editor.save(runtime), true);
  assert.deepEqual(calls[0], calls[1]);
  const state = editor.getSnapshot();
  assert.equal(state.catalog, current);
  assert.equal(state.baselineRevision, 12);
  assert.equal(state.projection, null);
  assert.equal(state.draft, null);
  assert.equal(state.locked, false);
  assert.equal(state.dirty, false);
  assert.match(state.notice ?? "", /原保存已确认，当前目录已无该渠道/u);
});

test("a failed post-save catalog read preserves the acknowledged save without repeating it", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  let reads = 0;
  editor.edit({ ...required(editor.getSnapshot().draft), max_concurrent: 3 });
  assert.equal(await editor.save({
    ...port,
    providerManagementSnapshot: async () => {
      reads++;
      throw new Error("read unavailable");
    },
  }), true);
  const state = editor.getSnapshot();
  assert.equal(reads, 1);
  assert.equal(calls.length, 1);
  assert.equal(state.draft?.max_concurrent, 3);
  assert.equal(state.error, null);
  assert.equal(state.locked, false);
  assert.equal(state.dirty, false);
  assert.match(state.notice ?? "", /渠道已保存.*暂未读取/u);
});

test("a late post-save read does not replace a new draft or advance its CAS baseline", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port } = providerTestPort();
  let finishRead!: (catalog: LlmWorkbenchProviderCatalogSnapshot) => void;
  const reading = new Promise<LlmWorkbenchProviderCatalogSnapshot>((resolve) => {
    finishRead = resolve;
  });
  editor.edit({ ...required(editor.getSnapshot().draft), max_concurrent: 3 });
  assert.equal(await editor.save({ ...port, providerManagementSnapshot: () => reading }), true);
  editor.create();
  editor.edit({ ...required(editor.getSnapshot().draft), channel_id: "new-draft" });
  const draft = editor.getSnapshot().draft;
  finishRead({ ...await port.providerManagementSnapshot(), catalog_revision: 11 });
  await reading;
  assert.equal(editor.getSnapshot().draft, draft);
  assert.equal(editor.getSnapshot().catalog?.catalog_revision, 11);
  assert.equal(editor.getSnapshot().baselineRevision, 10);
  assert.equal(editor.getSnapshot().editingNew, true);
  assert.equal(editor.getSnapshot().notice, null);
});

test("partial commit is not blindly retried and keeps the draft for reconciliation", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  editor.editCredential("partial-test-key");
  const { port } = providerTestPort();
  let calls = 0;
  const failed = {
    ...port,
    providerManagementApply: async () => {
      calls++;
      throw { code: "llm.workbench.providers.partial_commit" };
    },
  };
  await editor.save(failed);
  await editor.save(failed);
  assert.equal(calls, 1);
  assert.equal(editor.getSnapshot().credentialValue, "partial-test-key");
  assert.equal(editor.getSnapshot().reconciliationRequired, true);
  assert.equal(editor.getSnapshot().notice, null);
  assert.equal(editor.getSnapshot().busy, false);
});

test("in-flight save blocks duplicate submission and stale snapshot cannot replace its result", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port, calls } = providerTestPort();
  let finishRead!: (snapshot: LlmWorkbenchProviderCatalogSnapshot) => void;
  const reading = editor.load({
    ...port,
    providerManagementSnapshot: () =>
      new Promise((resolve) => {
        finishRead = resolve;
      }),
  });
  let finishSave!: () => void;
  editor.edit({ ...required(editor.getSnapshot().draft), enabled: false });
  const saving = editor.save({
    ...port,
    providerManagementApply: async (...args) => {
      await new Promise<void>((resolve) => {
        finishSave = resolve;
      });
      return port.providerManagementApply(...args);
    },
  });
  assert.equal(editor.getSnapshot().busy, true);
  assert.equal(await editor.save(port), false);
  editor.editCredential("blocked-test-key");
  assert.equal(editor.getSnapshot().credentialValue, "");
  finishSave();
  await saving;
  finishRead(providerSnapshot);
  await reading;
  assert.equal(calls.length, 1);
  assert.equal(editor.getSnapshot().draft?.enabled, false);
  assert.equal(editor.getSnapshot().baselineRevision, 10);
  assert.equal(editor.getSnapshot().busy, false);
});

test("default-model, execution and agent saves have disjoint explicit scopes", () => {
  const draft = required(llmWorkbenchDraft(snapshot));
  assert.deepEqual(
    Object.keys(llmWorkbenchSectionPatch(draft, "models", draft)).sort(),
    [],
  );
  const execution = llmWorkbenchSectionPatch(draft, "execution");
  assert.deepEqual(Object.keys(execution).sort(), ["active_main_slots", "child_slots_per_main", "compression_target_tokens"]);
  assert.equal(execution.active_main_slots, 2);
  assert.deepEqual(Object.keys(llmWorkbenchSectionPatch(draft, "agents")).sort(), ["agent_name_display_locale"]);
  assert.deepEqual(llmWorkbenchSectionPatch({ ...draft, allowedChildModelRefs: ["model:child"] }, "models", draft).allowed_child_model_refs, ["model:child"]);
  const review = { ...draft, defaultApprovalModelRef: "model:review" };
  assert.deepEqual(llmWorkbenchSectionPatch(review, "models", draft), { default_approval_model_ref: "model:review" });
  const roles = { ...draft.roleDefaultModelRefs, rerank: null };
  assert.deepEqual(llmWorkbenchSectionPatch({ ...draft, roleDefaultModelRefs: roles }, "models", draft), { role_default_model_refs: roles });
  assert.equal(llmWorkbenchSectionPatch({ ...review, allowedChildModelRefs: ["model:child"] }, "models", review).default_approval_model_ref, undefined);
  assert.equal(llmWorkbenchSectionPatch({ ...review, defaultApprovalModelRef: "" }, "models", review).default_approval_model_ref, null);
  assert.equal(llmWorkbenchSectionPatch(draft, "agents").default_approval_model_ref, undefined);
  assert.equal(llmWorkbenchPatch(draft).default_reasoning_option_ref, "reasoning.standard", "legacy data remains readable");
});

test("reads started while saving are skipped, and catalog revisions never go backward", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port } = providerTestPort();
  let release!: () => void;
  editor.editCredential("test-new-key");
  const saving = editor.save({
    ...port,
    providerManagementApply: async (...args) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return port.providerManagementApply(...args);
    },
  });
  let reads = 0;
  await editor.load({
    ...port,
    providerManagementSnapshot: async () => {
      reads++;
      return providerSnapshot;
    },
  });
  assert.equal(reads, 0);
  release();
  await saving;
  editor.refresh(providerSnapshot);
  assert.equal(editor.getSnapshot().catalog?.catalog_revision, 10);
});

test("explicit reload freezes input until its result and restores the current CAS baseline", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port } = providerTestPort();
  editor.editCredential("old-draft-key");
  let finish!: (snapshot: LlmWorkbenchProviderCatalogSnapshot) => void;
  const reload = editor.discardAndReload({
    ...port,
    providerManagementSnapshot: () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  });
  editor.editCredential("must-not-edit-during-reload");
  assert.equal(await editor.save(port), false);
  assert.equal(editor.getSnapshot().credentialValue, "old-draft-key");
  finish({ ...providerSnapshot, catalog_revision: 12 });
  await reload;
  assert.equal(editor.getSnapshot().credentialValue, "");
  assert.equal(editor.getSnapshot().baselineRevision, 12);
  assert.equal(editor.getSnapshot().dirty, false);
});

test("replay identity conflict requires reconciliation instead of endless retry", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot);
  const { port } = providerTestPort();
  editor.editCredential("test-conflicted-key");
  let count = 0;
  const conflicting = {
    ...port,
    providerManagementApply: async () => {
      count++;
      throw { code: "llm.workbench.providers.idempotency_conflict" };
    },
  };
  await editor.save(conflicting);
  await editor.save(conflicting);
  assert.equal(count, 1);
  assert.equal(editor.getSnapshot().reconciliationRequired, true);
  assert.match(editor.getSnapshot().error ?? "", /冲突/u);
});

test("initial LLM settings load has an accessible non-error loading status", () => {
  const html = renderToStaticMarkup(<LlmWorkbenchSettingsPanel />);
  assert.match(html, /role="status"/u);
  assert.match(html, /aria-live="polite"/u);
  assert.match(html, /正在读取对话工作台设置/u);
  assert.match(html, /class="[^"]*spin/u);
  assert.doesNotMatch(html, /role="alert"/u);
});

test("Workbench settings shows defaults and directs channel management to Beichen", () => {
  const html = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
    />,
  );

  assert.match(html, /默认模型设置/u);
  assert.doesNotMatch(html, /aria-label="模型设置分类"|>专用模型</u);
  for (const label of ["对话模型", "审批模型", "视觉模型", "Embedding 模型", "Rerank 模型", "图像生成", "视频生成", "语音识别", "语音合成", "搜索引擎", "星核熔炉目录"]) {
    assert.ok(html.includes(label), label);
  }
  assert.match(html, /默认模型<\/h3>.*搜索引擎.*子智能体模型许可.*保存本页设置.*共享渠道<\/h3>/u);
  assert.doesNotMatch(html, /保存模型与许可|保存开关与备注|保存主搜索渠道|保存 OCR 设置|保存语音设置/u);
  assert.doesNotMatch(html, /对话模型渠道|模型类型|保存渠道/u);
  assert.doesNotMatch(html, /设置版本/u);
  const diagnostics = renderToStaticMarkup(<LlmWorkbenchSettingsPanel initialSnapshot={snapshot} initialSection="diagnostics" />);
  assert.match(diagnostics, /设置版本.*12/u);
  assert.match(html, /工具与扩展/u);
  assert.match(html, /权限与审批/u);
  assert.doesNotMatch(html, /规划器尝试|max_tokens|通用 JSON/u);
});

test("bundled reviewer is offered for approvals, not default or child execution", () => {
  const original = required(snapshot.model_options);
  const reviewer = { model_option_ref: "model:local.qwen3_5_0_8b_q8_0", display_name: "Bundled review fixture",
    operations: ["chat"], capabilities: ["structured_output", "approval_review_only"], enabled: true,
    health: "healthy", selectable: true } as const;
  const configured = { ...snapshot, model_options: { ...original, options: [...original.options, reviewer] } };
  const models = renderToStaticMarkup(<LlmWorkbenchSettingsPanel initialSnapshot={configured} />);
  assert.match(models, /<option value="model:local.qwen3_5_0_8b_q8_0">内置 qwen3_5_0_8b_q8_0（审批专用）<\/option>/u);
  assert.doesNotMatch(models, /使用内置 qwen3_5_0_8b_q8_0/u);
  assert.match(models, /<label[^>]*>审批模型<\/label>.*?<select[^>]*>(?:(?!<\/select>).)*<option value="model:main">主模型<\/option>/u);
  assert.doesNotMatch(models, /代审所需的 JSON 对象输出/u);
  assert.equal((models.match(/value="model:local\.qwen3_5_0_8b_q8_0"/gu) ?? []).length, 1);
  const agents = renderToStaticMarkup(<LlmWorkbenchSettingsPanel initialSnapshot={configured} initialSection="agents" />);
  assert.doesNotMatch(agents, /Bundled review fixture|审批模型/u);
  const collision = { ...reviewer, display_name: "Legacy model", capabilities: ["structured_output"] };
  const collisionSettings = { ...snapshot, model_options: { ...original, options: [...original.options, collision] } };
  const collisionMarkup = renderToStaticMarkup(<LlmWorkbenchSettingsPanel initialSnapshot={collisionSettings} />);
  assert.match(collisionMarkup, /<option(?=[^>]*disabled="")(?=[^>]*value="model:local\.qwen3_5_0_8b_q8_0")[^>]*>Legacy model（与内置审批模型标识冲突）<\/option>/u);
  assert.doesNotMatch(collisionMarkup, /内置 qwen3_5_0_8b_q8_0（审批专用）/u);
});

test("approval settings describe the saved model using the approval gate, not general chat health", () => {
  const render = (ref: string, catalog = snapshot.model_options) => renderToStaticMarkup(<LlmWorkbenchSettingsPanel initialSnapshot={{
    ...snapshot, model_options: catalog, model_settings: { ...required(snapshot.model_settings), default_approval_model_ref: ref },
  }} />);
  const hint = (markup: string) => markup.match(/<label[^>]*>审批模型<\/label>.*?<small class="llm-settings__option-hint">(.*?)<\/small>/u)?.[1];
  assert.equal(hint(render("model:main")), "可用于审批 · model:main");
  assert.equal(hint(render("model:embedding")), "不是对话模型 · model:embedding");
  assert.equal(hint(render("model:retired")), "当前审批模型未在目录中返回");
  assert.equal(hint(render("model:retired", null)), "审批模型目录未确认");
});

async function settingsDom() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", {
    url: "https://preview.invalid/",
  });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    HTMLElement: dom.window.HTMLElement,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      configurable: true,
      writable: true,
      value,
    });
  }
  const { createRoot } = await import("react-dom/client");
  const doc = dom.window.document as Document;
  const root = createRoot(required(doc.getElementById("root")));
  return {
    doc, dom, root,
    async close() {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    },
  };
}

test("execution controls with invalid capacity never send a settings patch; valid limits use the authoritative CAS port", async () => {
  const { doc, dom, root, close } = await settingsDom();
  let owner = snapshot;
  const writes: Array<Parameters<typeof llmWorkbenchRuntime.apply>> = [];
  const runtime: typeof llmWorkbenchRuntime = {
    ...llmWorkbenchRuntime,
    snapshot: async () => owner,
    apply: async (revision, patch) => {
      writes.push([revision, patch]);
      owner = { ...owner, settings: { ...owner.settings, settings_revision: revision + 1,
        active_main_slots: patch.active_main_slots ?? owner.settings.active_main_slots,
        child_slots_per_main: patch.child_slots_per_main ?? owner.settings.child_slots_per_main,
        compression_target_tokens: patch.compression_target_tokens ?? owner.settings.compression_target_tokens } };
      return applied(revision, patch);
    },
  };
  const save = () => required([...doc.querySelectorAll("button")].find((button) => button.textContent === "保存设置"));
  const input = (index: number) => required(doc.querySelectorAll<HTMLInputElement>(".llm-settings__form-grid input[type=number]")[index]);
  const edit = (index: number, value: string) => act(async () => {
    const field = input(index);
    required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(field, value);
    field.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={snapshot} initialSection="execution" runtime={runtime} />));
    assert.deepEqual([0, 1, 2].map((index) => [input(index).min, input(index).max]), [
      ["1", "1000000"], ["0", "1000000"], ["1", "256000"],
    ]);
    for (const [index, invalid, replacement] of [
      [0, "0", "1"], [1, "1000001", "0"], [2, "256001", "256000"], [2, "1.5", "256000"], [2, "", "256000"],
    ] as const) {
      await edit(index, invalid);
      assert.equal(input(index).getAttribute("aria-invalid"), "true");
      assert.match(input(index).parentElement?.textContent ?? "", /请输入.*整数/u);
      assert.equal(save().disabled, true);
      await act(async () => save().click());
      assert.deepEqual(writes, []);
      await edit(index, replacement);
      assert.equal(input(index).hasAttribute("aria-invalid"), false);
    }
    assert.equal(save().disabled, false);
    await act(async () => save().click());
    assert.deepEqual(writes, [[snapshot.settings.settings_revision, { active_main_slots: 1, child_slots_per_main: 0, compression_target_tokens: 256_000 }]]);
    assert.equal(save().disabled, true);
  } finally { await close(); }
});

test("child model notes use only their local port and reject unconfirmed responses", async () => {
  const calls: unknown[][] = [];
  const notes = { "model:main": "适合长文" };
  const runtime = createChildModelNotesRuntime(async (...args) => {
    calls.push(args);
    return { revision: calls.length, notes };
  });
  assert.deepEqual(await runtime.read(), { revision: 1, enabled: true, notes });
  assert.deepEqual(await runtime.save(1, notes), { revision: 2, enabled: true, notes });
  assert.deepEqual(calls, [["llm_workbench_child_model_notes_get", "llm.management.child_model_notes.get", {}],
    ["llm_workbench_child_model_notes_set", "llm.management.child_model_notes.set", { expected_revision: 1, notes }]]);
  await assert.rejects(createChildModelNotesRuntime(async () => ({ revision: 2, notes: { "model:main": "测".repeat(241) } })).read(),
    (error) => error instanceof DesktopRuntimeError && error.code === "llm.workbench.child_model_notes.response_unconfirmed");
});

test("one page save confirms permissions, preserves a conflicting note and retries only the unresolved owner", async () => {
  const { doc, dom, root, close } = await settingsDom();
  let revision = 4;
  let enabled = true;
  let notes = { "model:main": "原来的备注" } as Readonly<Record<string, string>>;
  const calls: number[] = [];
  let releaseFirstRead: (() => void) | undefined;
  let reads = 0;
  const catalog = required(snapshot.model_options);
  const configured = { ...snapshot, model_options: { ...catalog, options: catalog.options.map((option) =>
    option.model_option_ref === "model:main" ? { ...option, display_name: "主模型 [deepseek]" } : option) } };
  let owner: LlmWorkbenchControlSnapshot = configured;
  const controlWrites: unknown[] = [];
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime, snapshot: async () => owner,
    apply: async (revision, patch) => {
      controlWrites.push([revision, patch]);
      owner = { ...owner, settings: { ...owner.settings, settings_revision: revision + 1 },
        model_settings: { ...required(owner.model_settings), allowed_child_model_refs: required(patch.allowed_child_model_refs) } };
      return applied(revision, patch);
    } };
  const childModelNotesRuntime = {
    read: async () => {
      if (++reads === 1) await new Promise<void>((resolve) => { releaseFirstRead = resolve; });
      return { revision, enabled, notes };
    },
    save: async (expected: number, next: Readonly<Record<string, string>>, nextEnabled?: boolean) => {
      calls.push(expected);
      if (expected !== revision) throw new DesktopRuntimeError("llm.workbench.child_model_notes.conflict", "");
      notes = next;
      enabled = nextEnabled ?? enabled;
      return { revision: ++revision, enabled, notes };
    },
  };
  const button = (label: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")].find(
    (node) => (node.getAttribute("aria-label") ?? node.textContent?.trim()) === label,
  ));
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={configured} runtime={runtime} childModelNotesRuntime={childModelNotesRuntime} />));
    assert.equal(doc.querySelector(".llm-settings")?.getAttribute("data-settings-pending"), "false", "a background note read does not block navigation");
    await act(async () => required(releaseFirstRead)());
    assert.equal(button("保存本页设置").closest("[hidden]"), null);
    assert.equal([...doc.querySelectorAll("button")].filter((item) => !item.closest("[hidden]") && item.textContent?.startsWith("保存")).length, 1);
    const table = required(doc.querySelector<HTMLTableElement>(".llm-settings__child-models"));
    assert.deepEqual([...table.querySelectorAll('th[scope="col"]')].map((column) => column.textContent), ["许可", "模型", "渠道", "模型备注"]);
    const field = required(table.querySelector<HTMLInputElement>(".llm-settings__child-model-note"));
    assert.equal(field.value, "原来的备注");
    const row = required(field.closest("tr"));
    assert.equal(row.cells[1]?.textContent, "主模型");
    assert.equal(row.cells[2]?.textContent, "deepseek");
    const allowed = required(row.querySelector<HTMLInputElement>('input[type="checkbox"]'));
    assert.equal(allowed.checked, true);
    await act(async () => allowed.click());
    assert.equal(button("保存本页设置").disabled, false);
    const toggle = required(doc.querySelector<HTMLInputElement>('.llm-settings__child-switch [role="switch"]'));
    assert.equal(toggle.checked, true);
    await act(async () => toggle.click());
    assert.equal(toggle.checked, false);
    await act(async () => {
      required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(field, "更适合代码审查");
      field.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    revision = 5;
    notes = { "model:main": "其他窗口已改" };
    await act(async () => button("运行与并发").click());
    await act(async () => button("默认模型设置").click());
    assert.equal(field.value, "更适合代码审查");
    await act(async () => button("保存本页设置").click());
    assert.equal(field.value, "更适合代码审查");
    assert.equal(button("保存本页设置").disabled, true);
    assert.deepEqual(calls, [4]);
    assert.match(doc.body.textContent ?? "", /已保存：模型与许可。未保存或未确认：子智能体开关与备注/u);
    await act(async () => button("重新读取模型备注").click());
    assert.equal(field.value, "更适合代码审查");
    await act(async () => button("保存本页设置").click());
    assert.deepEqual(calls, [4, 5]);
    assert.deepEqual(notes, { "model:main": "更适合代码审查" });
    assert.equal(enabled, false);
    assert.equal(allowed.checked, false);
    assert.deepEqual(controlWrites, [[12, { allowed_child_model_refs: [] }]]);
    assert.equal(button("保存本页设置").disabled, true);
  } finally { await close(); }
});

test("voice model inheritance and a concrete pin are distinct choices without a duplicate model label", async () => {
  const { doc, dom, root, close } = await settingsDom();
  const stt = "model:voice-stt";
  const tts = "model:voice-tts";
  const catalog = required(snapshot.model_options);
  const configured = { ...snapshot, model_options: { ...catalog, options: [
    ...catalog.options,
    { model_option_ref: stt, display_name: "STT fixture", operations: ["speech_to_text"], capabilities: [], enabled: true, selectable: true, health: "healthy" as const },
    { model_option_ref: tts, display_name: "TTS fixture", operations: ["text_to_speech"], capabilities: [], enabled: true, selectable: true, health: "healthy" as const },
  ] } };
  const enabled = { speech_to_text: true, text_to_speech: true };
  const initial = { schema_version: "1.0" as const, revision: 4, enabled, model_overrides: {},
    shared_model_refs: { speech_to_text: stt, text_to_speech: tts } };
  let current = initial;
  const writes: unknown[] = [];
  const voiceRoleSettingsRuntime = {
    read: async () => current,
    save: async (revision: number, switches: typeof enabled, model_overrides: typeof initial.model_overrides) => {
      writes.push({ revision, switches, model_overrides });
      if (revision !== current.revision) throw new DesktopRuntimeError("llm.interactive.voice.settings_conflict", "");
      current = { ...current, revision: revision + 1, enabled: switches, model_overrides };
      return current;
    },
  };
  const button = (label: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent?.trim() === label));
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={configured} voiceRoleSettingsRuntime={voiceRoleSettingsRuntime} />));
    const defaults = required([...doc.querySelectorAll<HTMLElement>(".settings-group")].find((section) => section.querySelector("h3")?.textContent === "默认模型"));
    const controlLabels = ["对话模型", "审批模型", "视觉模型", "Embedding 模型", "Rerank 模型", "图像生成", "视频生成",
      "语音识别模型", "语音合成模型", "搜索引擎"];
    for (const label of controlLabels) {
      const field = required([...defaults.querySelectorAll<HTMLLabelElement>("label[for]")].find((item) => item.textContent === label));
      assert.equal(field.closest("[hidden]"), null, label);
      assert.equal(field.control?.tagName, "SELECT", label);
    }
    assert.equal(button("保存本页设置").closest("[hidden]"), null);
    const switches = [...defaults.querySelectorAll<HTMLInputElement>('.llm-settings__voice-model [role="switch"]')];
    assert.deepEqual(switches.map((item) => item.labels?.[0]?.textContent), ["启用语音识别（STT）", "启用语音合成（TTS）"]);
    assert.deepEqual(switches.map((item) => item.checked), [true, true]);
    const selects = [...defaults.querySelectorAll<HTMLSelectElement>(".llm-settings__voice-model select")];
    for (const [ref, name] of [[stt, "STT fixture"], [tts, "TTS fixture"]] as const) {
      const select = required(selects.find((item) => [...item.options].some((option) => option.value === ref)));
      assert.equal(select.value, "inherit");
      const labels = [...select.options].map((option) => option.textContent);
      assert.deepEqual(labels.slice(0, 2), ["不使用模型", "跟随默认"]);
      assert.deepEqual(labels.filter((label) => label?.includes(name)), [name]);
    }
    await act(async () => {
      const select = required(selects[0]);
      select.value = stt;
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    });
    await act(async () => required(switches[1]).click());
    const changedSwitches = { ...enabled, text_to_speech: false };
    current = { ...initial, revision: 5, model_overrides: { text_to_speech: null } };
    await act(async () => button("运行与并发").click());
    await act(async () => button("默认模型设置").click());
    await act(async () => button("保存本页设置").click());
    assert.equal(button("保存本页设置").disabled, true);
    await act(async () => button("重新读取语音").click());
    await act(async () => button("保存本页设置").click());
    assert.deepEqual(writes, [
      { revision: 4, switches: changedSwitches, model_overrides: { speech_to_text: stt } },
      { revision: 5, switches: changedSwitches, model_overrides: { speech_to_text: stt, text_to_speech: null } },
    ]);
  } finally { await close(); }
});

test("a child enable waits for its edited grants; an explicit conflict reread does not resurrect externally removed grants", async () => {
  const { doc, root, close } = await settingsDom();
  const catalog = required(snapshot.model_options);
  const external = { ...required(catalog.options[0]), model_option_ref: "model:elsewhere", display_name: "其他模型" };
  let owner: LlmWorkbenchControlSnapshot = { ...snapshot, model_options: { ...catalog, options: [...catalog.options, external] } };
  let release!: () => void;
  const control: unknown[] = [], notes: unknown[] = [], voice: unknown[] = [];
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime, snapshot: async () => owner,
    apply: async (revision, patch) => {
      control.push([revision, patch]);
      if (control.length === 1) {
        await new Promise<void>((done) => { release = done; });
        owner = { ...owner, settings: { ...owner.settings, settings_revision: 13 },
          model_settings: { ...required(owner.model_settings), allowed_child_model_refs: [external.model_option_ref] } };
        return { ...applied(revision, patch), previous_settings_revision: null, settings_revision: 13,
          disposition: "rejected", receipt: null, changes: [], error: { code: "settings_revision_conflict", message: "", retryable: true } };
      }
      assert.equal(revision, owner.settings.settings_revision);
      owner = { ...owner, settings: { ...owner.settings, settings_revision: revision + 1 },
        model_settings: { ...required(owner.model_settings), allowed_child_model_refs: required(patch.allowed_child_model_refs) } };
      return applied(revision, patch);
    } };
  let child = { revision: 1, enabled: false, notes: {} };
  let speech = { schema_version: "1.0" as const, revision: 3, enabled: { speech_to_text: false, text_to_speech: false },
    model_overrides: {}, shared_model_refs: { speech_to_text: null, text_to_speech: null } };
  const field = (selector: string) => required(doc.querySelector<HTMLInputElement>(selector));
  const button = (label: string) => required([...doc.querySelectorAll("button")].find((node) => (node.getAttribute("aria-label") ?? node.textContent) === label));
  const click = (element: HTMLElement) => act(async () => element.click());
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={owner} runtime={runtime}
      childModelNotesRuntime={{ read: async () => child, save: async (revision, next, enabled) => {
        notes.push([revision, next, enabled]);
        return child = { revision: revision + 1, enabled: required(enabled), notes: next };
      } }}
      voiceRoleSettingsRuntime={{ read: async () => speech, save: async (revision, enabled, choices) => {
        voice.push([revision, enabled, choices]);
        return speech = { ...speech, revision: revision + 1, enabled, model_overrides: choices };
      } }} />));
    await click(field('.llm-settings__choice-fieldset input[role="switch"]'));
    await click(field('[aria-label="许可使用 视觉模型"]'));
    await click(field('.llm-settings__voice-model input[role="switch"]'));
    const save = button("保存本页设置");
    await act(async () => { save.click(); save.click(); });
    assert.equal(control.length, 1, "a double click cannot start a second batch");
    assert.equal(save.getAttribute("aria-busy"), "true");
    assert.equal(doc.querySelector(".llm-settings")?.getAttribute("data-settings-pending"), "true");
    assert.deepEqual(notes, []);
    await act(async () => release());
    assert.deepEqual(notes, [], "the enable write may not escape a failed grant change");
    assert.deepEqual(voice, [[3, { speech_to_text: true, text_to_speech: false }, {}]]);
    assert.match(doc.body.textContent ?? "", /已保存：语音设置。未保存或未确认：模型与许可、子智能体开关与备注/u);
    assert.equal(save.disabled, true);
    await click(button("刷新对话工作台设置"));
    assert.equal(field('[aria-label="许可使用 主模型"]').checked, false);
    assert.equal(field('[aria-label="许可使用 其他模型"]').checked, true);
    assert.equal(field('[aria-label="许可使用 视觉模型"]').checked, true);
    await click(save);
    assert.deepEqual(control, [
      [12, { allowed_child_model_refs: ["model:main", "model:vision"] }],
      [13, { allowed_child_model_refs: ["model:elsewhere", "model:vision"] }],
    ]);
    assert.deepEqual(notes, [[1, {}, true]]);
    assert.equal(voice.length, 1);
    assert.equal(doc.querySelector(".llm-settings")?.getAttribute("data-settings-dirty"), "false");
  } finally { release?.(); await close(); }
});

test("an absent Workbench default stays unconfigured despite an old chat role binding", async () => {
  const { doc, root, close } = await settingsDom();
  const noChatSnapshot: LlmWorkbenchControlSnapshot = {
    ...snapshot,
    model_settings: {
      ...required(snapshot.model_settings),
      default_main_model_ref: null,
      role_default_model_refs: {
        ...required(snapshot.model_settings).role_default_model_refs,
        chat: "model:main",
        vision: null,
      },
    },
  };
  const runtime: LlmWorkbenchRuntimePort = {
    ...llmWorkbenchRuntime,
    snapshot: async () => noChatSnapshot,
    providerManagementSnapshot: async () => { assert.fail("Workbench defaults must not call the channel editor"); },
  };
  const defaultSelect = () =>
    required(
      doc.querySelector<HTMLSelectElement>(
        ".llm-settings__model-default select",
      ),
    );
  try {
    await act(async () => {
      root.render(
        <LlmWorkbenchSettingsPanel
          runtime={runtime}
          initialSnapshot={noChatSnapshot}
        />,
      );
    });
    assert.equal(defaultSelect().value, "");
    assert.equal(defaultSelect().selectedOptions[0]?.textContent, "未配置");
    assert.match(
      doc.getElementById(defaultSelect().getAttribute("aria-describedby") ?? "")?.textContent ?? "",
      /未配置对话默认模型/u,
    );
    assert.doesNotMatch(
      doc.body.textContent ?? "",
      /未设置时由工作台选择有效路由/u,
    );

    assert.equal(doc.querySelectorAll(".llm-settings__model-default select").length, 2);
    assert.equal(doc.querySelectorAll(".llm-settings__role-defaults select").length, 7);
    assert.doesNotMatch(doc.body.textContent ?? "", /视觉模型渠道|视觉模型默认模型|Embedding 模型默认模型/u);
  } finally {
    await close();
  }
});

test("legacy Search and OCR locations reach default models without restoring the old settings pages", async () => {
  const { doc, root, close } = await settingsDom();
  let removedReads = 0;
  const removed = async () => { removedReads += 1; throw new Error("removed registry"); };
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime,
    snapshot: async () => snapshot, providerManagementSnapshot: removed, webManagementSnapshot: removed,
    ocrSettings: async () => ({ protocol: "fixture", revision: 1, enabled: true }),
    ocrCatalog: async () => ({ protocol: "fixture", checked_at_unix_ms: 1, models: [] }),
    ocrDefault: async () => ({ default_engine_id: "pp-ocrv5-mobile-cpu" }),
    managedCatalogSnapshot: async () => { throw new Error("offline catalog"); },
  };
  try {
    for (const initialSection of ["search", "ocr"] as const) {
      await act(async () => root.render(<LlmWorkbenchSettingsPanel key={initialSection} runtime={runtime} initialSnapshot={snapshot} initialSection={initialSection} />));
      const subtabs = doc.querySelector(".settings-subtabs");
      assert.equal(subtabs, null);
      if (initialSection === "search") {
        assert.match(doc.querySelector('[data-workbench-primary-search] label')?.textContent ?? "", /搜索引擎/u);
      } else {
        assert.ok(doc.querySelector('[aria-label="工作台 OCR"] select'));
      }
    }
    assert.equal(removedReads, 0);
  } finally {
    await close();
  }
});

test("saving a Beichen channel keeps its notice through one canonical readback without a Workbench refresh", async () => {
  const { doc, dom, root, close } = await settingsDom();
  const base = required(providerSnapshot.channels[0]);
  const original = projectChannel({
    ...base.channel,
    channel_id: "fixture-coding-api",
    provider_id: "openai",
    adapter: "openai",
    base_url: "https://ark.cn-beijing.volces.com/api/coding/v3",
  });
  const fallback = projectChannel({ ...base.channel, channel_id: "unrelated-chat" });
  const initial = { ...providerSnapshot, channels: [original, fallback] };
  const { port, calls } = providerTestPort(initial, (channel) => ({
    ...channel,
    options: { ...channel.options, fixture_canonical: true },
  }));
  let finishReadback!: () => void;
  const readback = new Promise<void>((resolve) => { finishReadback = resolve; });
  let providerReads = 0;
  let controlReads = 0;
  const runtime: LlmWorkbenchRuntimePort = {
    ...port,
    providerManagementSnapshot: async () => {
      providerReads++;
      if (providerReads === 2) await readback;
      return port.providerManagementSnapshot();
    },
    snapshot: async () => {
      controlReads++;
      return {
        ...snapshot,
        model_options: { ...required(snapshot.model_options), catalog_revision: 4 + calls.length },
      };
    },
  };
  const click = (button: HTMLButtonElement) => act(async () => button.click());
  const buttonText = (label: string) => required(
    [...doc.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === label),
  );
  const field = (labelText: string) => required(
    [...doc.querySelectorAll<HTMLLabelElement>("label")]
      .find((label) => label.firstElementChild?.textContent === labelText),
  );
  const select = (label: string, value: string) => act(async () => {
    const element = required(field(label).querySelector("select"));
    element.value = value;
    element.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
  });
  const channelOptions = () => JSON.parse(
    required(field("渠道 options JSON").querySelector("textarea")).value,
  );
  const selectedChannel = () => doc.querySelector(
    '.llm-settings__channel-item[aria-current="true"] strong',
  )?.textContent;
  const notice = () => doc.querySelector(".llm-settings__notice--success")?.textContent;
  try {
    await act(async () => root.render(
      <BeichenChannelSettings role="chat" runtime={runtime} />,
    ));
    assert.equal(providerReads, 1);
    assert.equal(controlReads, 0);
    assert.match(doc.body.textContent ?? "", /渠道高级选项|模型默认参数 JSON/u);
    assert.equal(required(field("渠道角色").querySelector("select")).disabled, true);
    await select("API 类型", "responses");
    await click(buttonText("保存渠道"));
    assert.equal(calls.length, 1);
    assert.equal(providerReads, 2, "exactly one provider readback is in flight after save");
    assert.equal(controlReads, 0, "Beichen writes do not call Workbench Control");
    assert.equal(selectedChannel(), original.channel.channel_id);
    assert.equal(notice(), "渠道已保存");
    assert.equal(channelOptions().api_variant, "responses");
    assert.equal(channelOptions().fixture_canonical, undefined, "the readback is still pending");
    await act(async () => finishReadback());
    assert.equal(channelOptions().fixture_canonical, true, "the independent readback supplies the persisted projection");
    assert.equal(selectedChannel(), original.channel.channel_id);
    assert.equal(notice(), "渠道已保存");

    await click(required(doc.querySelector<HTMLButtonElement>('button[aria-label="刷新渠道目录"]')));
    assert.equal(providerReads, 3);
    assert.equal(controlReads, 0);
    assert.equal(calls.length, 1);
  } finally {
    finishReadback();
    await close();
  }
});

test("a legacy route page opens Workbench model preferences without channel management", () => {
  const html = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="routes"
    />,
  );

  assert.match(html, /默认模型/u);
  assert.match(html, /审批模型.*视觉模型.*Embedding 模型.*语音识别/u);
  assert.doesNotMatch(html, /概况|服务状态|新增渠道/u);
});

test("Beichen channels allow clearing credentials and accept registered model defaults", async () => {
  const editor = new ProviderChannelEditSession(providerSnapshot, "beichen", "chat");
  const { port, calls } = providerTestPort();
  const draft = required(editor.getSnapshot().draft);
  editor.edit({ ...draft, models: [{ ...required(draft.models[0]), defaultParametersText: '{"max_tokens":256}' }] });
  editor.toggleClearCredential();
  assert.equal(await editor.save(port), true);
  const mutation = required(calls[0])[1];
  assert.equal(mutation.mutation_kind, "put_channel");
  if (mutation.mutation_kind !== "put_channel") return assert.fail("channel write expected");
  assert.equal(mutation.credential_action, "clear");
  assert.equal(mutation.expected_credential_generation, 3);
  assert.equal(mutation.channel.models[0]?.default_parameters.max_tokens, 256);
  assert.equal("credential_value" in mutation, false);
});

test("Beichen chat editor keeps an explicitly typed structured_output declaration and can remove it", async () => {
  const original = required(providerSnapshot.channels[0]);
  const model = { ...required(original.channel.models[0]), capabilities: ["tool_calling"] };
  const { port, calls } = providerTestPort({ ...providerSnapshot, channels: [{
    ...original, channel: { ...original.channel, models: [model] },
  }] });
  const { doc, dom, root, close } = await settingsDom();
  const field = (label: string) => required(required([...doc.querySelectorAll("label")]
    .find((node) => node.textContent?.includes(label))).querySelector("input"));
  const editTags = (text: string) => act(async () => {
    const input = field("其他能力引用");
    required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(input, text);
    input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  const save = () => act(async () => required([...doc.querySelectorAll("button")]
    .find((button) => button.textContent === "保存渠道")).click());
  const saved = (index: number) => {
    const mutation = required(calls[index])[1];
    if (mutation.mutation_kind !== "put_channel") return assert.fail("channel write expected");
    assert.equal(mutation.credential_action, "keep");
    return required(mutation.channel.models[0]).capabilities;
  };
  try {
    await act(async () => root.render(<BeichenChannelSettings role="chat" runtime={port} />));
    await editTags("tool_calling, structured_output_preview");
    assert.equal(field("支持 JSON 输出").checked, false);
    await editTags("tool_calling, structured_output, structured_output");
    assert.equal(field("支持 JSON 输出").checked, true);
    await save();
    assert.deepEqual(saved(0), ["tool_calling", "structured_output"]);
    assert.equal(field("支持 JSON 输出").checked, true);
    await editTags("tool_calling, structured_output");
    await act(async () => field("支持 JSON 输出").click());
    assert.equal(field("其他能力引用").value, "tool_calling");
    await save();
    assert.deepEqual(saved(1), ["tool_calling"]);
    assert.equal(field("支持 JSON 输出").checked, false);
  } finally { await close(); }
});

test("Beichen chat model fields round-trip local windows and can restore inheritance without sending model parameters", async () => {
  const original = required(providerSnapshot.channels[0]);
  const model = required(original.channel.models[0]);
  const options = { ...original.channel.options, context_window_tokens: 512_000, context_window: 384_000,
    model_context_window_tokens: { [model.model_id]: 256_000, unrelated: { keep: true } } };
  const initial = { ...providerSnapshot, channels: [{ ...original, channel: { ...original.channel, options } }] };
  const { port, calls } = providerTestPort(initial);
  const { doc, dom, root, close } = await settingsDom();
  const label = () => required([...doc.querySelectorAll("label")].find((field) =>
    field.firstElementChild?.textContent === "上下文窗口（token）"));
  const input = () => required(label().querySelector("input"));
  const edit = (text: string) => act(async () => {
    const field = input();
    required(Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set).call(field, text);
    field.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  const save = () => act(async () => required([...doc.querySelectorAll("button")]
    .find((button) => button.textContent === "保存渠道")).click());
  const saved = (index: number) => {
    const mutation = required(calls[index])[1];
    assert.equal(mutation.mutation_kind, "put_channel");
    if (mutation.mutation_kind !== "put_channel") return assert.fail("channel write expected");
    assert.equal(mutation.credential_action, "keep");
    assert.deepEqual(mutation.channel.models, [model]);
    return mutation.channel.options;
  };
  try {
    await act(async () => root.render(<BeichenChannelSettings role="chat" runtime={port} />));
    assert.equal(input().value, "256000");
    assert.match(label().textContent ?? "", /只限制此模型渠道，不更改对话窗口。留空继承 384,000 token/u);
    await edit("1e6");
    assert.equal(input().getAttribute("aria-invalid"), "true");
    await save();
    assert.equal(calls.length, 0, "an invalid window never reaches the management port");
    await edit("512000");
    await save();
    assert.deepEqual(saved(0), { ...options, model_context_window_tokens: { ...options.model_context_window_tokens, [model.model_id]: 512_000 } });
    assert.equal(input().value, "512000");
    await edit("");
    await save();
    assert.deepEqual(saved(1), { ...options, model_context_window_tokens: { unrelated: { keep: true } } });
    assert.equal(input().value, "");
    assert.match(label().textContent ?? "", /继承渠道配置：384,000 token/u);
  } finally { await close(); }
});

test("Beichen model ID changes move only associated windows and never add an assumed value for a new model", async () => {
  const original = required(providerSnapshot.channels[0]);
  const model = required(original.channel.models[0]);
  const removed = { ...model, model_id: "removed" };
  const raw = { [model.model_id]: 512_000, [removed.model_id]: 100_000, "keep-orphan": 900_000, "legacy-format": "128000" };
  const options = { ...original.channel.options, model_context_window_tokens: raw };
  const initial = { ...providerSnapshot, channels: [{ ...original, channel: { ...original.channel, models: [model, removed], options } }] };
  const { port, calls } = providerTestPort(initial);
  const editor = new ProviderChannelEditSession(initial, "beichen", "chat");
  const draft = required(editor.getSnapshot().draft);
  const existing = required(draft.models[0]);
  const { contextWindowSourceModelId: _previousId, ...blank } = existing;
  editor.edit({ ...draft, models: [{ ...existing, model_id: "renamed" }, { ...blank, draft_key: "new-model-test", model_id: "new" }] });
  assert.equal(await editor.save(port), true);
  const mutation = required(calls[0])[1];
  if (mutation.mutation_kind !== "put_channel") return assert.fail("channel write expected");
  assert.deepEqual(mutation.channel.options, { ...options,
    model_context_window_tokens: { "keep-orphan": 900_000, "legacy-format": "128000", renamed: 512_000 } });
});

test("provider advanced settings accept JSON objects and reject ambiguous shapes", () => {
  assert.deepEqual(
    parseProviderJsonObject('{"temperature":0.2}', "模型默认参数"),
    { temperature: 0.2 },
  );
  assert.throws(
    () => parseProviderJsonObject("[]", "模型默认参数"),
    /必须是 JSON 对象/u,
  );
  assert.throws(
    () => parseProviderJsonObject("{", "渠道 options"),
    /必须是有效的 JSON 对象/u,
  );
  assert.throws(
    () => parseProviderModelDefaultParameters('{"max_tokens":1024}'),
    /不属于工作台设置/u,
  );
});

test("Workbench tools and search and Beichen OCR show truthful loading states", () => {
  const tools = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="tools"
    />,
  );
  const search = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel initialSnapshot={snapshot} initialSection="search" />,
  );
  const ocr = renderToStaticMarkup(
    <BeichenChannelSettings role="ocr" />,
  );

  assert.match(tools, /正在读取工具目录/u);
  assert.match(search, /正在读取搜索渠道/u);
  assert.match(ocr, /正在读取北辰渠道目录/u);
  assert.doesNotMatch(tools, /尚未接通/u);
  assert.doesNotMatch(search, /伪保存|尚未接通/u);
  assert.doesNotMatch(ocr, /桌面桥尚未接通/u);
});

test("Beichen management adapters cannot fall back to Workbench writes", async () => {
  const calls: Array<[string, string, unknown]> = [];
  const runtime = createBeichenChannelsRuntime(async (native, protocol, payload) => {
    calls.push([native, protocol, payload]);
    throw new DesktopRuntimeError("validation.host_feature_unavailable", "");
  });
  const channelMutation = { mutation_kind: "remove_channel", channel_id: "example" } as const;
  const searchMutation = { mutation_kind: "replace_policy", backend: "local_no_api", default_limit: 4, request_timeout_seconds: 20 } as const;
  await assert.rejects(runtime.providerManagementSnapshot());
  await assert.rejects(runtime.providerManagementApply(3, channelMutation, "test-key"));
  await assert.rejects(required(runtime.providerManagementTest)("example", "model"));
  await assert.rejects(runtime.searchSnapshot());
  await assert.rejects(runtime.searchApply(1, searchMutation));
  assert.deepEqual(calls, [
    ["beichen_channels_snapshot", "beichen.channels.snapshot", {}],
    ["beichen_channels_apply", "beichen.channels.apply", { expected_revision: 3, mutation: channelMutation, caller_idempotency_key: "test-key" }],
    ["beichen_channels_test", "beichen.channels.test", { channel_id: "example", model_id: "model" }],
    ["beichen_search_channels_snapshot", "beichen.search.channels.snapshot", {}],
    ["beichen_search_channels_apply", "beichen.search.channels.apply", { expected_revision: 1, ...searchMutation }],
  ]);
});

test("Workbench reads cached status, refreshes source only explicitly, and never writes default selections", async () => {
  const { doc, root, close } = await settingsDom();
  const calls: string[] = [];
  let owner = snapshot;
  let value: WorkbenchChannelCacheStatus = { status: "ready", catalog_revision: 4, catalog_sha256: "a".repeat(64),
    search_revision: 1, refreshed_at_unix_ms: 1000, stale: true };
  const cache = createWorkbenchChannelCacheRuntime(async (native, protocol, payload) => {
    calls.push(protocol);
    assert.deepEqual(payload, {});
    if (protocol === "llm.management.channel_cache.refresh") {
      assert.equal(native, "llm_workbench_channel_cache_refresh");
      value = { ...value, catalog_revision: 5, search_revision: 2, refreshed_at_unix_ms: 2000, stale: false };
      const catalog = required(owner.model_options);
      owner = { ...owner, model_options: { ...catalog, catalog_revision: 5, options: catalog.options.map((option) =>
        option.model_option_ref === "model:main" ? { ...option, capabilities: ["structured_output"] } : option) } };
    } else {
      assert.equal(native, "llm_workbench_channel_cache_status");
      assert.equal(protocol, "llm.management.channel_cache.status");
    }
    return value;
  });
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime, snapshot: async () => owner,
    apply: async () => assert.fail("refresh must not persist the default model"), };
  const click = (target: HTMLButtonElement) => act(async () => target.click());
  const button = (name: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")].find(
    (item) => (item.getAttribute("aria-label") ?? item.textContent?.trim()) === name));
  const approval = () => required([...doc.querySelectorAll<HTMLLabelElement>("label")].find(
    (label) => label.textContent === "审批模型")?.control) as HTMLSelectElement;
  const reviewer = (ref: string) => required([...approval().options].find((option) => option.value === ref));
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel runtime={runtime} channelCache={cache} initialSnapshot={snapshot} />));
    const statusOp = "llm.management.channel_cache.status";
    const refreshOp = "llm.management.channel_cache.refresh";
    assert.deepEqual(calls, [statusOp]);
    assert.match(doc.body.textContent ?? "", /北辰登记已变化/u);
    assert.equal(reviewer("model:main").disabled, false, "plain chat is eligible before a capability refresh");
    assert.doesNotMatch(doc.body.textContent ?? "", /代审所需的 JSON 对象输出/u);
    assert.equal(approval().value, "");
    await click(button("刷新对话工作台设置"));
    assert.deepEqual(calls, [statusOp, statusOp]);
    await click(button("刷新北辰渠道快照"));
    assert.deepEqual(calls, [statusOp, statusOp, refreshOp]);
    assert.match(doc.body.textContent ?? "", /渠道快照已刷新/u);
    assert.equal(required(doc.querySelector<HTMLSelectElement>(".llm-settings__model-default select")).value, "model:main");
    assert.equal(reviewer("model:main").disabled, false);
    assert.equal(reviewer("model:vision").disabled, false, "another available chat model does not need the label either");
    assert.equal(approval().value, "", "refresh must not select an approval model");

    value = { ...value, status: "recovering" };
    await click(button("刷新对话工作台设置"));
    assert.equal(button("刷新北辰渠道快照").disabled, true);
    assert.match(doc.body.textContent ?? "", /北辰中枢恢复中/u);
    assert.deepEqual(calls, [statusOp, statusOp, refreshOp, statusOp]);
    value = { ...value, status: "ready" };
    await click(button("重读快照状态"));
    assert.equal(button("刷新北辰渠道快照").disabled, false);
    assert.deepEqual(calls, [statusOp, statusOp, refreshOp, statusOp, statusOp]);
  } finally {
    await close();
  }
});

test("a confirmed search save releases the page while its cache refresh is pending and never resubmits the selection", async () => {
  const { doc, dom, root, close } = await settingsDom();
  let search: BeichenSearchChannels = { schema_version: "2.0", revision: 7,
    primary: { beichen: "local_no_api", workbench: "local_no_api" },
    channels: [
      { channel_id: "local_no_api", enabled: true, default_limit: 5, request_timeout_seconds: 10, credential_present: false, availability: "available" },
      { channel_id: "deepseek_api", enabled: true, default_limit: 8, request_timeout_seconds: 24, credential_present: true, availability: "available" },
    ] };
  const searchWrites: Array<[number, BeichenSearchMutation]> = [];
  const searchRuntime = {
    searchSnapshot: async () => search,
    searchApply: async (revision: number, mutation: BeichenSearchMutation) => {
      searchWrites.push([revision, mutation]);
      assert.equal(mutation.mutation_kind, "set_primary");
      if (mutation.mutation_kind !== "set_primary") throw new Error("unexpected edit");
      search = { ...search, revision: search.revision + 1, primary: { ...search.primary, workbench: mutation.channel_id } };
      return search;
    },
  };
  let cacheStatus: WorkbenchChannelCacheStatus = { status: "ready", catalog_revision: 3, catalog_sha256: "a".repeat(64),
    search_revision: 7, refreshed_at_unix_ms: 1000, stale: false };
  let refreshes = 0;
  const unresolved: Array<() => void> = [];
  const cache = {
    status: async () => cacheStatus,
    refresh: () => new Promise<WorkbenchChannelCacheStatus>((resolve) => {
      ++refreshes;
      unresolved.push(() => {
        cacheStatus = { ...cacheStatus, search_revision: search.revision };
        resolve(cacheStatus);
      });
    }),
  };
  let owner = snapshot;
  const controlWrites: unknown[] = [];
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime, snapshot: async () => owner,
    apply: async (revision, patch) => {
      controlWrites.push([revision, patch]);
      owner = { ...owner, settings: { ...owner.settings, settings_revision: revision + 1 },
        model_settings: { ...required(owner.model_settings), allowed_child_model_refs: required(patch.allowed_child_model_refs) } };
      return applied(revision, patch);
    } };
  const button = (text: string) => required([...doc.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent?.trim() === text));
  const select = () => required(doc.querySelector<HTMLSelectElement>("[data-workbench-primary-search] select"));
  const choose = (value: string) => act(async () => {
    select().value = value;
    select().dispatchEvent(new dom.window.Event("change", { bubbles: true }));
  });
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel initialSnapshot={snapshot} initialSection="search"
      runtime={runtime} searchRuntime={searchRuntime} channelCache={cache} />));
    assert.equal(select().value, "local_no_api");
    assert.equal(select().closest("[hidden]"), null);
    assert.equal(doc.querySelector('input[type="password"]'), null);
    const permission = required(doc.querySelector<HTMLInputElement>(".llm-settings__child-models input[type=checkbox]"));
    assert.equal(permission.checked, true);
    await choose("deepseek_api");
    await act(async () => button("保存本页设置").click());
    assert.equal(refreshes, 1);
    assert.deepEqual(controlWrites, []);
    assert.equal(doc.querySelector(".llm-settings")?.getAttribute("data-settings-pending"), "false");
    assert.match(doc.body.textContent ?? "", /已保存：主搜索渠道/u);
    await act(async () => permission.click());
    assert.equal(button("保存本页设置").disabled, false, "a pending cache is not a settings write");
    await act(async () => button("保存本页设置").click());
    assert.deepEqual(controlWrites, [[12, { allowed_child_model_refs: [] }]]);
    assert.equal(button("刷新北辰渠道快照").disabled, true);
    await act(async () => button("刷新北辰渠道快照").click());
    assert.equal(refreshes, 1);
    await act(async () => required(unresolved.shift())());
    assert.match(doc.body.textContent ?? "", /搜索渠道版本r8/u);
    assert.equal(permission.checked, false);
    assert.equal(button("保存本页设置").disabled, true);

    await choose("local_no_api");
    await act(async () => button("刷新北辰渠道快照").click());
    assert.equal(refreshes, 2);
    assert.equal(button("保存本页设置").disabled, true);
    await act(async () => button("保存本页设置").click());
    assert.deepEqual(searchWrites, [[7, { mutation_kind: "set_primary", consumer: "workbench", channel_id: "deepseek_api" }]]);
    await act(async () => required(unresolved.shift())());
    assert.equal(button("保存本页设置").disabled, false, "manual refresh does not discard the search draft");
    await act(async () => button("放弃本页修改").click());
    assert.equal(select().value, "deepseek_api");
    assert.equal(searchWrites.length, 1);
  } finally {
    await act(async () => unresolved.splice(0).forEach((settle) => settle()));
    await close();
  }
});

test("V2 patch carries all eight role defaults as one authoritative object", () => {
  const draft = llmWorkbenchDraft(snapshot);
  assert.ok(draft);
  const patch = llmWorkbenchPatch(draft);

  assert.deepEqual(patch.role_default_model_refs, {
    chat: "model:main",
    vision: "model:vision",
    embedding: "model:embedding",
    rerank: "model:rerank",
    image_generation: "model:image",
    video_generation: "model:video",
    speech_to_text: "model:stt",
    text_to_speech: "model:tts",
  });
  assert.equal(patch.active_main_slots, 2);
  assert.equal(patch.compression_target_tokens, 128_000);
});

test("unchanged OCR policy still exposes an enabled explicit detection action", () => {
  const html = renderToStaticMarkup(
    <OcrModelPolicy
      runtime={llmWorkbenchRuntime}
      onUpdated={() => assert.fail("render must not probe")}
      model={{
        model_id: "pp-ocrv5-mobile-cpu",
        display_name: "PP-OCR",
        channel_id: "workbench.local_ocr",
        model_kind: "lightweight_cpu",
        availability: "unavailable",
        device: "cpu",
        engine_version: null,
        model_revision: null,
        model_digest_sha256: null,
        dependency_digest_sha256: null,
        license_spdx: "Apache-2.0",
        supports_images: true,
        supports_pdf: false,
        reason_code: "llm.workbench.ocr.probe_required",
        detail: "尚未检测",
        config: {
          config_schema_version: 1,
          offline_only: true,
          downloads_allowed: false,
          default_timeout_ms: 1000,
          max_timeout_ms: 30000,
          max_input_bytes: 1024,
          max_output_bytes: 1024,
          default_max_rss_bytes: 268435456,
        },
        policy: {
          policy_revision: 1,
          timeout_ms: 1000,
          max_input_bytes: 1024,
          max_output_bytes: 1024,
          max_rss_bytes: 268435456,
        },
        checked_at_unix_ms: 1,
      }}
    />,
  );
  assert.match(html, /重新检测/u);
  assert.match(html, /aria-busy="false"/u);
  assert.match(html, /OCR 模型尚未检测，请点击重新检测/u);
  assert.doesNotMatch(html, /disabled|正在检测/u);
});

test("OCR saves the selected engine before its switch and retries only unconfirmed changes after readback", async () => {
  const { doc, dom, root, close } = await settingsDom();
  const cpu = "pp-ocrv5-mobile-cpu", gpu = "deepseek-ocr-gpu", unavailable = "unavailable-ocr-fixture";
  const policy = { policy_revision: 1, timeout_ms: 1000, max_input_bytes: 1024, max_output_bytes: 1024, max_rss_bytes: 268435456 };
  const initialModel = {
    channel_id: "managed-ocr-fixture", model_kind: "lightweight_cpu", device: "cpu", engine_version: "1",
    model_revision: "1", model_digest_sha256: "a".repeat(64), dependency_digest_sha256: "b".repeat(64),
    license_spdx: "Apache-2.0", supports_images: true, supports_pdf: false,
    reason_code: "llm.workbench.ocr.ready", detail: "", config: { config_schema_version: 1, offline_only: true,
      downloads_allowed: false, default_timeout_ms: 1000, max_timeout_ms: 30000, max_input_bytes: 1024,
      max_output_bytes: 1024, default_max_rss_bytes: 268435456 }, policy, checked_at_unix_ms: 1,
  } as const;
  let selected = cpu;
  let prefs = { protocol: "llm.ocr.v1", revision: 1, enabled: true };
  const writes: string[] = [];
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime, snapshot: async () => snapshot,
    ocrSettings: async () => prefs,
    ocrCatalog: async () => ({ protocol: prefs.protocol, checked_at_unix_ms: 1, models: [
      { ...initialModel, model_id: cpu, display_name: "PP-OCR", availability: "available" },
      { ...initialModel, model_id: gpu, display_name: "GPU OCR", availability: "available" },
      { ...initialModel, model_id: unavailable, display_name: "不可用 OCR", availability: "unavailable" },
    ] }),
    ocrDefault: async (id) => {
      if (id !== undefined) { writes.push(id); if (writes.length !== 1) selected = id; }
      return { default_engine_id: selected };
    },
    updateOcrSettings: async (revision, enabled) => {
      assert.equal(revision, prefs.revision);
      writes.push(String(enabled));
      if (writes.length === 3) return prefs;
      return prefs = { ...prefs, enabled, revision: revision + 1 };
    },
  };
  const mount = (key: number) => act(async () => root.render(<LlmWorkbenchSettingsPanel key={key}
    initialSection="ocr" initialSnapshot={snapshot} runtime={runtime} />));
  const ocr = () => required(doc.querySelector('[aria-label="工作台 OCR"]'));
  const selector = () => required(ocr().querySelector<HTMLSelectElement>("select"));
  const button = (label: string) => required([...doc.querySelectorAll("button")].find((node) => (node.getAttribute("aria-label") ?? node.textContent) === label));
  const click = (label: string) => act(async () => button(label).click());
  try {
    await mount(0);
    assert.equal(ocr().closest("[hidden]"), null);
    assert.equal(selector().value, cpu);
    assert.equal(selector().options[2]?.disabled, true);
    await act(async () => { const field = selector(); field.value = gpu; field.dispatchEvent(new dom.window.Event("change", { bubbles: true })); });
    await act(async () => required(ocr().querySelector<HTMLInputElement>("input")).click());
    await click("保存本页设置");
    assert.deepEqual(writes, [gpu]);
    assert.equal(button("保存本页设置").disabled, true);
    assert.equal(selector().value, gpu, "a different engine in the reply is not confirmation");
    await click("刷新对话工作台设置");
    await click("保存本页设置");
    assert.match(doc.body.textContent ?? "", /已保存：OCR 模型。未保存或未确认：OCR 开关/u);
    assert.deepEqual(writes, [gpu, gpu, "false"]);
    await click("刷新对话工作台设置");
    await click("保存本页设置");
    assert.deepEqual(writes, [gpu, gpu, "false", "false"]);
    await mount(1);
    assert.equal(selector().value, gpu);
    assert.equal(selector().disabled, true);
  } finally { await close(); }
});
