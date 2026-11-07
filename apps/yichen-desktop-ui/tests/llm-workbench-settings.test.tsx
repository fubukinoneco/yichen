import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";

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
import type {
  LlmWorkbenchControlSnapshot,
  LlmWorkbenchProviderCatalogSnapshot,
  LlmWorkbenchRuntimePort,
} from "../src/platform/llm-workbench-runtime.js";
import { llmWorkbenchRuntime } from "../src/platform/llm-workbench-runtime.js";

const snapshot: LlmWorkbenchControlSnapshot = {
  schema_version: "2.0",
  operation: "llm.control.snapshot.result",
  settings: {
    settings_revision: 12,
    active_main_slots: 2,
    child_slots_per_main: 3,
    compression_target_tokens: 128_000,
    agent_name_display_locale: "zh-CN",
  },
  model_settings: {
    default_main_model_ref: "model:main",
    role_default_model_refs: {
      chat: "model:main",
      vision: "model:vision",
      embedding: "model:embedding",
      rerank: "model:rerank",
      image_generation: "model:image",
      video_generation: "model:video",
      speech_to_text: "model:stt",
      text_to_speech: "model:tts",
    },
    allowed_child_model_refs: ["model:main"],
    child_model_selection_policy: "main-agent-choice",
    default_reasoning_option_ref: "reasoning.standard",
  },
  model_options: {
    schema_version: "2.0",
    settings_revision: 12,
    catalog_revision: 4,
    options: [
      {
        model_option_ref: "model:main",
        display_name: "主模型",
        operations: ["chat"],
        capabilities: [],
        enabled: true,
        health: "healthy",
        selectable: true,
      },
      {
        model_option_ref: "model:vision",
        display_name: "视觉模型",
        operations: ["chat"],
        capabilities: ["vision_input"],
        enabled: true,
        health: "healthy",
        selectable: true,
      },
      ...(
        [
          ["embedding", "嵌入模型"],
          ["rerank", "重排模型"],
          ["image_generation", "图像模型"],
          ["video_generation", "视频模型"],
          ["speech_to_text", "语音识别模型"],
          ["text_to_speech", "语音合成模型"],
        ] as const
      ).map(([operation, display_name]) => ({
        model_option_ref: `model:${operation}`,
        display_name,
        operations: [operation],
        capabilities: [],
        enabled: true,
        health: "healthy" as const,
        selectable: true,
      })),
    ],
  },
  name_catalog: {
    catalog_revision: "names-4",
    default_locale: "zh-CN",
    available_main_names: 20,
    available_child_names: 80,
    status: "healthy",
  },
};

const providerSnapshot: LlmWorkbenchProviderCatalogSnapshot = {
  schema_version: "2.0",
  catalog_revision: 9,
  catalog_sha256: "a".repeat(64),
  channels: [
    {
      channel: {
        channel_id: "volcengine-main",
        provider_id: "volcengine",
        adapter: "volcengine",
        channel_role: "chat",
        system_managed: false,
        enabled: true,
        native_web_search_enabled: false,
        base_url: "https://ark.cn-beijing.volces.com/api/v3",
        auth_kind: "bearer",
        max_concurrent: 4,
        headers: { "X-Workspace": "yichen" },
        models: [
          {
            model_id: "doubao-seed-1-6",
            provider_model: "doubao-seed-1-6-250615",
            operations: ["chat"],
            capabilities: [],
            default_parameters: { temperature: 0.2, top_p: 0.9 },
          },
        ],
        options: { api_variant: "openai_chat_completions" },
      },
      credential: {
        credential_ref: "credential:volcengine-main",
        credential_present: true,
        masked_tail: "••••abcd",
        generation: 3,
      },
      routable: true,
      unavailable_reason: null,
    },
  ],
};

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

function providerTestPort() {
  const calls: Array<
    Parameters<LlmWorkbenchRuntimePort["providerManagementApply"]>
  > = [];
  const port: LlmWorkbenchRuntimePort = {
    ...llmWorkbenchRuntime,
    providerManagementSnapshot: async () => providerSnapshot,
    providerManagementApply: async (...args) => {
      calls.push(args);
      const [revision, mutation] = args;
      assert.equal(mutation.mutation_kind, "put_channel");
      if (mutation.mutation_kind !== "put_channel")
        throw new Error("unexpected mutation");
      const next = {
        ...providerSnapshot,
        catalog_revision: revision + 1,
        channels: [
          {
            ...required(providerSnapshot.channels[0]),
            channel: mutation.channel,
          },
        ],
      };
      return {
        catalog: { disposition: "applied", snapshot: next, receipt: {} },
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

test("default-model and execution saves have disjoint explicit scopes", () => {
  const draft = required(llmWorkbenchDraft(snapshot));
  assert.deepEqual(
    Object.keys(llmWorkbenchSectionPatch(draft, "models")).sort(),
    ["default_main_model_ref", "role_default_model_refs"],
  );
  const execution = llmWorkbenchSectionPatch(draft, "execution");
  assert.equal("default_main_model_ref" in execution, false);
  assert.equal("role_default_model_refs" in execution, false);
  assert.equal(execution.active_main_slots, 2);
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
  assert.match(html, /正在读取 LLM 工作台设置/u);
  assert.match(html, /class="[^"]*spin/u);
  assert.doesNotMatch(html, /role="alert"/u);
});

test("LLM settings restores the role-first model page", () => {
  const html = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialProviderSnapshot={providerSnapshot}
    />,
  );

  assert.match(html, /模型与渠道/u);
  assert.match(html, /对话模型默认模型/u);
  assert.match(html, /对话模型渠道/u);
  assert.match(html, /设置版本.*r12/u);
  assert.match(html, /模型类型/u);
  assert.match(html, /联网搜索/u);
  assert.match(html, /OCR/u);
  assert.doesNotMatch(html, /规划器尝试|max_tokens|通用 JSON/u);
});

test("chat requires its explicit main default while other model roles keep their own defaults and fallback hint", async () => {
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
    providerManagementSnapshot: async () => providerSnapshot,
  };
  const { createRoot } = await import("react-dom/client");
  const doc = dom.window.document as Document;
  const root = createRoot(required(doc.getElementById("root")));
  const defaultSelect = () =>
    required(
      doc.querySelector<HTMLSelectElement>(
        ".llm-settings__model-default select",
      ),
    );
  const selectRole = async (label: string) => {
    await act(async () => {
      required(
        [...doc.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(
          (tab) => tab.textContent === label,
        ),
      ).click();
    });
  };
  try {
    await act(async () => {
      root.render(
        <LlmWorkbenchSettingsPanel
          runtime={runtime}
          initialSnapshot={noChatSnapshot}
          initialProviderSnapshot={providerSnapshot}
        />,
      );
    });
    assert.equal(defaultSelect().value, "");
    assert.equal(defaultSelect().selectedOptions[0]?.textContent, "未配置");
    assert.match(
      defaultSelect().closest("label")?.textContent ?? "",
      /未配置对话默认模型。请添加渠道并选择默认模型。/u,
    );
    assert.doesNotMatch(
      doc.body.textContent ?? "",
      /未设置时由工作台选择有效路由/u,
    );

    await selectRole("视觉模型");
    assert.equal(defaultSelect().value, "");
    assert.match(
      defaultSelect().closest("label")?.textContent ?? "",
      /未设置时由工作台选择有效路由。/u,
    );
    assert.doesNotMatch(doc.body.textContent ?? "", /未配置对话默认模型/u);

    await selectRole("Embedding 模型");
    assert.equal(defaultSelect().value, "model:embedding");
    assert.doesNotMatch(doc.body.textContent ?? "", /未配置对话默认模型/u);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("leaving search settings requires confirmation without losing a rejected draft", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const doc = dom.window.document as Document;
  const root = createRoot(required(doc.getElementById("root")));
  let approved = false, confirmations = 0;
  dom.window.confirm = () => { confirmations++; return approved; };
  const runtime: LlmWorkbenchRuntimePort = { ...llmWorkbenchRuntime,
    snapshot: async () => snapshot, providerManagementSnapshot: async () => providerSnapshot,
    webManagementSnapshot: async () => ({ schema_version: "1.0", revision: 1, backend: "deepseek_api",
      default_limit: 8, default_region: "cn-zh", default_safesearch: "strict", default_time_range: "week",
      request_timeout_seconds: 15, credential_ref: null, credential_present: false, credential_generation: 0,
      credential_state: "missing", availability: "dormant", unavailable_reason: "required-credential-missing", snapshot_sha256: "fixture" }),
  };
  try {
    await act(async () => root.render(<LlmWorkbenchSettingsPanel runtime={runtime} initialSnapshot={snapshot}
      initialProviderSnapshot={providerSnapshot} initialSection="search" />));
    const input = required(doc.querySelector<HTMLInputElement>('input[type="number"]'));
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set?.call(input, "12");
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const target = required([...doc.querySelectorAll<HTMLButtonElement>(".llm-settings__nav button")]
      .find(button => button.textContent?.includes("执行设置")));
    await act(async () => target.click());
    assert.equal(confirmations, 1);
    assert.equal(input.value, "12");
    assert.ok(input.isConnected);
    approved = true;
    await act(async () => target.click());
    assert.equal(confirmations, 2);
    assert.equal(input.isConnected, false);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test("LLM settings exposes all eight V2 model type tabs", () => {
  const html = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="routes"
    />,
  );

  for (const label of [
    "对话",
    "视觉",
    "Embedding",
    "Rerank",
    "图像生成",
    "视频生成",
    "语音识别",
    "语音合成",
  ]) {
    assert.match(html, new RegExp(label, "u"));
  }
  assert.match(html, /默认模型/u);
  assert.doesNotMatch(html, /概况|服务状态/u);
});

test("LLM settings model page exposes V2 channel management without fake probes", () => {
  const html = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialProviderSnapshot={providerSnapshot}
      initialSection="models"
    />,
  );

  assert.match(html, /对话模型渠道/u);
  assert.match(html, /个渠道 · r9/u);
  assert.match(html, /volcengine-main/u);
  assert.match(html, /末尾 ••••abcd/u);
  assert.doesNotMatch(html, /更新渠道 API 密钥（key）/u);
  assert.doesNotMatch(html, /新增渠道后即可设置|当前设置已保存|>保存设置</u);
  assert.match(html, /保存默认模型/u);
  assert.match(
    html,
    /<button[^>]*disabled=""[^>]*aria-busy="false"[^>]*>.*?保存默认模型/u,
  );
  assert.equal((html.match(/>保存渠道</gu) ?? []).length, 1);
  assert.match(html, /同一渠道下的模型共用此密钥，不是单个模型的配置/u);
  assert.ok(
    html.indexOf("连接信息") < html.indexOf("渠道 API 密钥（key）"),
  );
  assert.ok(
    html.indexOf("渠道 API 密钥（key）") < html.indexOf("模型默认参数 JSON"),
  );
  assert.match(html, /新增渠道/u);
  assert.match(html, /渠道高级选项/u);
  assert.match(html, /Headers JSON/u);
  assert.match(html, /X-Workspace/u);
  assert.match(html, /渠道 options JSON/u);
  assert.match(html, /api_variant/u);
  assert.match(html, /模型默认参数 JSON/u);
  assert.match(html, /temperature/u);
  assert.match(html, /工作台不会发送输出 token 上限/u);
  assert.match(html, /测试连接/u);
  assert.match(html, /测试模型 doubao-seed-1-6 连接/u);
  assert.doesNotMatch(html, /启用渠道/u);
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

test("LLM settings service pages start their fixed desktop bridge reads", () => {
  const tools = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="tools"
    />,
  );
  const search = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="search"
    />,
  );
  const ocr = renderToStaticMarkup(
    <LlmWorkbenchSettingsPanel
      initialSnapshot={snapshot}
      initialSection="ocr"
    />,
  );

  assert.match(tools, /正在读取工具目录/u);
  assert.match(search, /正在读取搜索设置/u);
  assert.match(ocr, /正在读取 OCR 设置/u);
  assert.doesNotMatch(tools, /尚未接通/u);
  assert.doesNotMatch(search, /伪保存|尚未接通/u);
  assert.doesNotMatch(ocr, /桌面桥尚未接通/u);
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
