import assert from "node:assert/strict";
import test from "node:test";

import { createLlmWorkbenchRuntime } from "../src/platform/llm-workbench-runtime.js";

test("model connection test uses only saved selectors through provider management", async () => {
  const calls: unknown[] = [];
  const runtime = createLlmWorkbenchRuntime(async (tauri, protocol, payload) => {
    calls.push({ tauri, protocol, payload });
    return {} as never;
  });
  await runtime.providerManagementTest("saved-channel", "saved-model");
  assert.deepEqual(calls, [{ tauri: "llm_workbench_provider_management_test",
    protocol: "llm.management.providers.test",
    payload: { channel_id: "saved-channel", model_id: "saved-model" } }]);
});

test("DeepSeek search policy keeps the existing management envelope", async () => {
  const calls: unknown[] = [];
  const runtime = createLlmWorkbenchRuntime(
    async (tauri, protocol, payload) => {
      calls.push({ tauri, protocol, payload });
      return {} as never;
    },
  );
  const mutation = {
    mutation_kind: "replace_policy",
    backend: "deepseek_api",
    default_limit: 8,
    default_region: "cn-zh",
    default_safesearch: "moderate",
    default_time_range: null,
    request_timeout_seconds: 15,
  } as const;
  await runtime.webManagementApply(11, mutation);
  assert.deepEqual(calls, [
    {
      tauri: "llm_workbench_web_management_apply",
      protocol: "llm.management.web.apply",
      payload: { expected_revision: 11, mutation },
    },
  ]);
});

test("provider replay identity crosses the desktop payload boundary unchanged", async () => {
  const payloads: unknown[] = [];
  const runtime = createLlmWorkbenchRuntime(
    async (_tauri, _protocol, payload) => {
      payloads.push(payload);
      return {} as never;
    },
  );
  const mutation = {
    mutation_kind: "set_enabled",
    channel_id: "channel",
    enabled: true,
  } as const;
  await runtime.providerManagementApply(9, mutation, "stable-provider-command");
  await runtime.providerManagementApply(9, mutation, "stable-provider-command");
  assert.deepEqual(payloads[0], {
    expected_revision: 9,
    mutation,
    caller_idempotency_key: "stable-provider-command",
  });
  assert.deepEqual(payloads[0], payloads[1]);
});

test("LLM Workbench runtime exposes only fixed typed settings calls", async () => {
  const calls: Array<
    Readonly<{ tauri: string; protocol: string; payload: unknown }>
  > = [];
  const runtime = createLlmWorkbenchRuntime(
    async (tauri, protocol, payload) => {
      calls.push({ tauri, protocol, payload });
      return {} as never;
    },
  );

  await runtime.snapshot();
  await runtime.apply(7, {
    default_main_model_ref: "model:primary",
    active_main_slots: 2,
    compression_target_tokens: 256_000,
  });
  await runtime.apply(8, { agent_name_display_locale: "en" });
  await runtime.providerManagementSnapshot();
  await runtime.providerManagementApply(9, {
    mutation_kind: "set_enabled",
    channel_id: "volcengine-main",
    enabled: false,
  });
  await runtime.managedCatalogSnapshot();
  await runtime.webManagementSnapshot();
  await runtime.webManagementApply(4, {
    mutation_kind: "replace_policy",
    backend: "local_no_api",
    default_limit: 8,
    default_region: "cn-zh",
    default_safesearch: "moderate",
    default_time_range: null,
    request_timeout_seconds: 15,
  });
  await runtime.ocrSettings();
  await runtime.updateOcrSettings(3, false);
  await runtime.ocrCatalog();
  await runtime.updateOcrPolicy({
    model_id: "pp-ocrv5-mobile-cpu",
    expected_revision: 2,
    timeout_ms: 120_000,
    max_input_bytes: 67_108_864,
    max_output_bytes: 3_145_728,
    max_rss_bytes: 4_294_967_296,
  });

  assert.deepEqual(calls, [
    {
      tauri: "llm_workbench_control_snapshot",
      protocol: "llm.control.snapshot",
      payload: {},
    },
    {
      tauri: "llm_workbench_control_apply",
      protocol: "llm.control.apply",
      payload: {
        expected_settings_revision: 7,
        patch: {
          default_main_model_ref: "model:primary",
          active_main_slots: 2,
          compression_target_tokens: 256_000,
        },
      },
    },
    {
      tauri: "llm_workbench_control_apply",
      protocol: "llm.control.apply",
      payload: {
        expected_settings_revision: 8,
        patch: { agent_name_display_locale: "en" },
      },
    },
    {
      tauri: "llm_workbench_provider_management_snapshot",
      protocol: "llm.management.providers.snapshot",
      payload: {},
    },
    {
      tauri: "llm_workbench_provider_management_apply",
      protocol: "llm.management.providers.apply",
      payload: {
        expected_revision: 9,
        mutation: {
          mutation_kind: "set_enabled",
          channel_id: "volcengine-main",
          enabled: false,
        },
      },
    },
    {
      tauri: "llm_workbench_managed_catalog_snapshot",
      protocol: "llm.management.catalog.snapshot",
      payload: {},
    },
    {
      tauri: "llm_workbench_web_management_snapshot",
      protocol: "llm.management.web.snapshot",
      payload: {},
    },
    {
      tauri: "llm_workbench_web_management_apply",
      protocol: "llm.management.web.apply",
      payload: {
        expected_revision: 4,
        mutation: {
          mutation_kind: "replace_policy",
          backend: "local_no_api",
          default_limit: 8,
          default_region: "cn-zh",
          default_safesearch: "moderate",
          default_time_range: null,
          request_timeout_seconds: 15,
        },
      },
    },
    {
      tauri: "llm_workbench_ocr_settings_get",
      protocol: "llm.ocr.settings.get",
      payload: {},
    },
    {
      tauri: "llm_workbench_ocr_settings_update",
      protocol: "llm.ocr.settings.update",
      payload: { expected_revision: 3, enabled: false },
    },
    {
      tauri: "llm_workbench_ocr_catalog",
      protocol: "llm.ocr.catalog",
      payload: {},
    },
    {
      tauri: "llm_workbench_ocr_policy_update",
      protocol: "llm.ocr.policy.update",
      payload: {
        model_id: "pp-ocrv5-mobile-cpu",
        expected_revision: 2,
        timeout_ms: 120_000,
        max_input_bytes: 67_108_864,
        max_output_bytes: 3_145_728,
        max_rss_bytes: 4_294_967_296,
      },
    },
  ]);
});
