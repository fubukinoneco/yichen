import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { LlmWorkbenchSettingsPanel } from "../src/components/settings/llm-workbench-settings.js";
import {
  llmWorkbenchRuntime,
  type LlmWorkbenchControlSnapshot,
  type LlmWorkbenchManagedCatalogSnapshot,
  type LlmWorkbenchRuntimePort,
} from "../src/platform/llm-workbench-runtime.js";

test("Skill availability means material readiness, not an executing service", async () => {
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
  const snapshot: LlmWorkbenchControlSnapshot = {
    schema_version: "2.0",
    operation: "llm.control.snapshot.result",
    settings: {
      settings_revision: 1,
      active_main_slots: 1,
      child_slots_per_main: 1,
      compression_target_tokens: 128_000,
      agent_name_display_locale: "zh-CN",
    },
    model_settings: {
      default_main_model_ref: null,
      role_default_model_refs: {
        chat: null,
        vision: null,
        embedding: null,
        rerank: null,
        image_generation: null,
        video_generation: null,
        speech_to_text: null,
        text_to_speech: null,
      },
      allowed_child_model_refs: [],
      child_model_selection_policy: "main-agent-choice",
      default_reasoning_option_ref: "reasoning.standard",
    },
    model_options: {
      schema_version: "2.0",
      settings_revision: 1,
      catalog_revision: 1,
      options: [],
    },
    name_catalog: {
      catalog_revision: "names-1",
      default_locale: "zh-CN",
      available_main_names: 1,
      available_child_names: 1,
      status: "healthy",
    },
  };
  const cases = [
    ["skill", "available", "材料已就绪"],
    ["skill", "degraded", "降级"],
    ["skill", "unavailable", "不可用"],
    ["skill", "dormant", "未激活"],
    ["tool_package", "available", "可用"],
    ["mcp", "available", "可用"],
    ["mcp", "dormant", "未激活"],
  ] as const;
  const entries = cases.map(([entry_kind], index) => ({
    entry_ref: `entry:${index}`,
    entry_kind,
    desired_enabled: true,
    display_name: `Entry ${index}`,
  }));
  const catalog: LlmWorkbenchManagedCatalogSnapshot = {
    schema_version: "2.0",
    operation: "llm.management.catalog.snapshot.result",
    catalog: {
      schema_version: "1.0",
      catalog_revision: 1,
      catalog_sha256: "a".repeat(64),
      entries,
    },
    effective_runtime: {
      schema_version: "1.0",
      catalog_revision: 1,
      catalog_sha256: "a".repeat(64),
      runtime_sha256: "b".repeat(64),
      task_authorizable_descriptor_refs: [],
      entries: cases.map(([entry_kind, runtime_state], index) => ({
        entry_ref: `entry:${index}`,
        entry_kind,
        runtime_state,
        desired_enabled: true,
        verification_state:
          entry_kind === "skill" ? "not_applicable" : "untested",
        reason_code: null,
        descriptor_refs: [],
        task_authorizable_descriptor_refs: [],
      })),
    },
    runtime_registry_sha256: "c".repeat(64),
    descriptors: [],
  };
  let reads = 0;
  const runtime: LlmWorkbenchRuntimePort = {
    ...llmWorkbenchRuntime,
    snapshot: async () => snapshot,
    managedCatalogSnapshot: async () => {
      reads += 1;
      return catalog;
    },
  };
  const { createRoot } = await import("react-dom/client");
  const doc = dom.window.document as Document;
  const container = doc.getElementById("root");
  assert.ok(container);
  const root = createRoot(container);
  try {
    await act(async () => {
      root.render(
        <LlmWorkbenchSettingsPanel
          runtime={runtime}
          initialSnapshot={snapshot}
          initialSection="tools"
        />,
      );
    });
    assert.ok(reads >= 1);
    const tabs = [...container.querySelectorAll<HTMLButtonElement>(
      'nav[aria-label="工具与扩展分类"] button',
    )];
    for (const [tabLabel, entryKind] of [
      ["工具目录", "tool_package"],
      ["技能", "skill"],
      ["MCP", "mcp"],
    ] as const) {
      const tab = tabs.find((item) => item.textContent === tabLabel);
      assert.ok(tab);
      if (tab.getAttribute("aria-current") !== "page") {
        await act(async () => tab.click());
      }
      assert.equal(tab.getAttribute("aria-current"), "page");
      const rows: HTMLElement[] = [
        ...container.querySelectorAll<HTMLElement>(".llm-settings__catalog-row"),
      ];
      const expected = cases.flatMap(([kind, state, label], index) =>
        kind === entryKind ? [{ name: `Entry ${index}`, state, label }] : [],
      );
      assert.deepEqual(rows.map((row) => {
        const status = row.querySelector("[data-state]");
        return {
          name: row.querySelector("strong")?.textContent,
          state: status?.getAttribute("data-state"),
          label: status?.textContent,
        };
      }), expected);
    }
    assert.equal(catalog.catalog.entries[0]?.desired_enabled, true);
    assert.equal(
      catalog.effective_runtime.entries[0]?.runtime_state,
      "available",
    );
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
