import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { BeichenSettingsToolbar } from "../src/components/settings/beichen/settings-toolbar.js";

for (const [restartState, tone, label] of [
  ["idle", "positive", "运行正常"],
  ["restarting", "pending", "正在重载"],
  ["completed", "positive", "已重新加载"],
  ["failed", "negative", "重载失败"],
] as const) {
  test(`settings corner status preserves ${restartState} without a full-width row`, () => {
    const html = renderToStaticMarkup(
      <BeichenSettingsToolbar
        restartState={restartState}
        restartErrorCode="beichen.test_failure"
        busy={restartState === "restarting"}
        onRestart={() => {}}
        onRepair={async () => {}}
        onRepairCompleted={() => {}}
      />,
    );
    assert.match(html, new RegExp(`data-tone="${tone}"`));
    assert.ok(html.includes(label));
    assert.match(html, /beichen-settings-status-dot/);
    assert.match(html, /aria-label="运行控制"/);
    if (restartState === "failed") {
      assert.match(html, /beichen\.test_failure/);
      assert.match(html, /role="alert"/);
      assert.doesNotMatch(html, /data-tone="positive"/);
    }
    if (restartState === "restarting") {
      assert.match(html, /disabled=""/);
    }
  });
}
