import type { LlmWorkbenchControlSnapshot, LlmWorkbenchProviderCatalogSnapshot } from "../../src/platform/llm-workbench-runtime.js";

export const snapshot: LlmWorkbenchControlSnapshot = {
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

export const providerSnapshot: LlmWorkbenchProviderCatalogSnapshot = {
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

