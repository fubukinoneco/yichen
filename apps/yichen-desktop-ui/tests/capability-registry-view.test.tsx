import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import type { YichenCapabilityRegistrySnapshot } from "../../../.tmp/yichen-contracts/index.js";
import { CapabilityRegistryView } from "../src/components/settings/capability-registry-view.js";
import { YichenPromptPreview } from "../src/components/settings/yichen-prompt-preview.js";

const snapshot: YichenCapabilityRegistrySnapshot = {
  schema_version: 1,
  generation: 4,
  catalog_hash: "1".repeat(64),
  refreshed_at_unix_ms: 100,
  sources: [
    { kind: "module", state: "fresh", status_code: null },
    { kind: "component", state: "fresh", status_code: null },
  ],
  entries: [
    {
      entry_id: "module.system_ai_floating",
      kind: "module",
      source_id: "system.ai_floating",
      display_name: "对话",
      summary: "成员对话与 LLM 对话",
      availability: "available",
      workspace_scope: "personal_and_server",
      exposed_to_beichen: false,
      exposure_configurable: false,
      provider_modules: [],
      tool_package_ids: [],
      operations: [],
    },
    {
      entry_id: "module.system_resource_manager",
      kind: "module",
      source_id: "system.resource_manager",
      display_name: "资源管理器",
      summary: "本地资源工具",
      availability: "available",
      workspace_scope: "personal",
      exposed_to_beichen: true,
      exposure_configurable: true,
      provider_modules: ["module.resource"],
      tool_package_ids: ["yichen.resource"],
      operations: [],
    },
    {
      entry_id: "component.yichen_music_player",
      kind: "component",
      source_id: "yichen.music_player",
      display_name: "音乐播放器",
      summary: "仅界面组件",
      availability: "available",
      workspace_scope: "personal",
      exposed_to_beichen: false,
      exposure_configurable: false,
      provider_modules: [],
      tool_package_ids: [],
      operations: [],
    },
  ],
};

test("registry renders manual refresh and separates runtime from exposure", () => {
  const html = renderToStaticMarkup(
    <CapabilityRegistryView initialSnapshot={snapshot} />,
  );

  assert.match(html, /能力注册表/);
  assert.match(html, /手动刷新/);
  assert.match(html, /title="允许北辰中枢发现和调用，不会启停对应能力"/u);
  assert.match(html, /资源管理器/);
  assert.match(html, />对话</);
  assert.match(html, /个人与服务器模式/);
  assert.match(html, /个人模式/);
  assert.match(html, /未提供北辰工具/);
  assert.doesNotMatch(html, /仅界面能力/);
  assert.doesNotMatch(html, /AI 对话/);
  assert.match(html, /data-availability="available">可用</u);
  assert.match(html, /type="checkbox" checked=""/);
  assert.match(html, /模块：已更新/);
  assert.doesNotMatch(html, /渠道|沿用上次结果/);
});

test("registry does not render component rows inside the module tab", () => {
  const html = renderToStaticMarkup(
    <CapabilityRegistryView initialSnapshot={snapshot} />,
  );

  assert.doesNotMatch(html, /音乐播放器/);
  assert.match(html, />组件</);
  assert.match(html, />易辰框架提示词展示</);
  assert.doesNotMatch(html, />渠道</);
});

test("unrefreshed registry shows its startup state and only enables manual recovery", () => {
  const html = renderToStaticMarkup(
    <CapabilityRegistryView
      initialSnapshot={{
        ...snapshot,
        generation: 0,
        refreshed_at_unix_ms: null,
        entries: [],
      }}
    />,
  );

  assert.match(html, /role="status" aria-label="注册表来源状态"><span>启动刷新未完成</u);
  assert.match(html, /尚未完成启动刷新/u);
  const refresh = html.match(/<button\b[^>]*\btitle="手动刷新注册表"[^>]*>/u)?.[0];
  assert.ok(refresh);
  assert.doesNotMatch(refresh, /\bdisabled/u);
  assert.match(html, /<button\b[^>]*\bdisabled=""[^>]*\btitle="保存当前注册表为固定提示词内容"/u);
  assert.doesNotMatch(html, /刷新前不会向北辰中枢暴露能力/);
});

const preview = {
  content: "当前可用能力\n动态形象：测试形象\n<正文 & 完整结尾>",
  estimated_tokens: 20,
  token_estimate_method: "utf8_bytes_div_3_ceiling",
  generation: 4,
  refreshed_at_unix_ms: 100,
};

test("prompt preview renders the full readonly host text without a separate refresh", () => {
  const html = renderToStaticMarkup(<YichenPromptPreview preview={preview} />);
  assert.match(html, /易辰框架提示词展示/);
  assert.match(html, /textarea.*readOnly/);
  assert.match(html, /动态形象：测试形象/);
  assert.match(html, /&lt;正文 &amp; 完整结尾&gt;/);
  assert.doesNotMatch(html, /<button/);
});

test("prompt preview preserves previous text with an explicit refresh error", () => {
  const html = renderToStaticMarkup(
    <YichenPromptPreview
      preview={preview}
      error="读取失败：beichen.not_ready"
    />,
  );
  assert.match(html, /beichen.not_ready/);
  assert.match(html, /以下为上次读取结果/);
  assert.match(html, /动态形象：测试形象/);
});

test("prompt preview empty and loading states do not claim content is available", () => {
  const loading = renderToStaticMarkup(
    <YichenPromptPreview preview={null} loading />,
  );
  const empty = renderToStaticMarkup(<YichenPromptPreview preview={null} />);
  assert.match(loading, /正在读取框架提示词/);
  assert.match(empty, /尚未取得提示词/);
  assert.doesNotMatch(loading + empty, /textarea/);
});
