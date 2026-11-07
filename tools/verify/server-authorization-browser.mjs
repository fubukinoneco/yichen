import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";
import {
  diagnoseServerSettingsDraftFixture,
  verifyServerSettingsDrafts,
} from "./server-settings-drafts-browser-case.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const output = resolve(root, ".tmp/server-authorization-browser");
await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      "apps/yichen-desktop-ui/tests/fixtures/server-authorization-browser.tsx",
    ),
  ],
  outdir: undefined,
  outfile: resolve(output, "fixture.js"),
  splitting: false,
  write: false,
  minify: false,
});
const files = new Map(
  result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1), file]),
);
const server = createServer((request, response) => {
  const file = files.get(request.url?.slice(1));
  if (file) {
    response.setHeader(
      "Content-Type",
      file.path.endsWith(".css") ? "text/css" : "text/javascript",
    );
    response.end(file.contents);
  } else {
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end(
      '<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"><style>body{margin:0;background:#eef1f3}</style></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
    );
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  const page = await browser.newPage({
    viewport: { width: 1180, height: 850 },
  });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  if (process.argv.includes("--draft-fixture-diagnostic-only")) {
    await diagnoseServerSettingsDraftFixture(page, `http://127.0.0.1:${server.address().port}`);
    assert.deepEqual(errors, [], "settings draft diagnostic has no browser exceptions");
    process.stdout.write("Server settings draft fixture DOM diagnostic completed; no behavior regression result is claimed.\n");
  } else if (process.argv.includes("--draft-preservation-only")) {
    await verifyServerSettingsDrafts(page, `http://127.0.0.1:${server.address().port}`);
    assert.deepEqual(errors, [], "settings draft fixture has no browser exceptions");
    process.stdout.write("Server settings draft browser regressions passed: independent password/template/name saves, real revision confirmation, stale success, latest-policy preservation, source-fenced late responses.\n");
  } else if (process.argv.includes("--receipt-eligibility-only")) {
    await page.evaluate(() =>
      window.authorizationTest.switchSource(true, "receipt-eligibility"),
    );
    await page.getByRole("button", { name: /普通用户.*模板/ }).click();
    await page.getByLabel("资源管理与共享作业", { exact: true }).check();
    await page.evaluate(() => {
      window.authorizationTest.failNext = "uncertain";
    });
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page.getByText("原操作效果未确认", { exact: true }).waitFor();
    const original = await page.evaluate(() => {
      const writes = window.authorizationTest.requests.filter(
        (request) => request.kind === "write",
      );
      return {
        count: writes.length,
        operationId: writes.at(-1).request.operation_id,
      };
    });
    await page.evaluate(() => {
      window.authorizationTest.managerDenied = true;
    });
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page.getByRole("alert").filter({ hasText: "操作被拒绝" }).waitFor();
    assert.equal(
      await page.locator(".authorization-pending code").textContent(),
      original.operationId,
    );
    assert.equal(
      await page.getByRole("button", { name: /普通用户.*模板/ }).count(),
      0,
      "revocation removes sensitive management content",
    );
    assert.equal(
      await page
        .getByRole("button", { name: "重发原请求", exact: true })
        .count(),
      0,
      "revoked tracking retains no request body",
    );
    await page
      .getByRole("button", { name: "刷新授权状态", exact: true })
      .click();
    await page.getByRole("alert").filter({ hasText: "操作被拒绝" }).waitFor();
    assert.equal(
      await page.locator(".authorization-pending code").textContent(),
      original.operationId,
      "denied refresh cannot erase an uncertain original operation",
    );
    await page.evaluate(() => {
      window.authorizationTest.managerDenied = false;
    });
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page.getByRole("button", { name: /普通用户.*模板/ }).waitFor();
    assert.equal(await page.locator(".authorization-pending").count(), 0);
    assert.deepEqual(
      await page.evaluate(() => ({
        count: window.authorizationTest.requests.filter(
          (request) => request.kind === "write",
        ).length,
        queried: window.authorizationTest.requests
          .filter((request) => request.kind === "operation_receipt")
          .map((request) => request.operation_id),
      })),
      {
        count: original.count,
        queried: [original.operationId, original.operationId],
      },
      "restored authority queries the exact original operation without creating a new effect",
    );
    assert.deepEqual(
      errors,
      [],
      "receipt eligibility fixture has no browser exceptions",
    );
    process.stdout.write(
      "Authorization receipt eligibility browser regression passed: revoked query/refresh clear sensitive data, retain only original op id, restored query creates no new mutation.\n",
    );
  } else {
    await page.getByRole("button", { name: /普通用户.*模板/ }).click();
    const memberBefore = await page.evaluate(() =>
      structuredClone(
        window.authorizationTest.snapshot.members[0].authorization,
      ),
    );
    await page.getByLabel("资源管理与共享作业", { exact: true }).check();
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page.getByRole("status").filter({ hasText: "模板已保存" }).waitFor();
    assert.deepEqual(
      await page.evaluate(
        () => window.authorizationTest.snapshot.members[0].authorization,
      ),
      memberBefore,
      "save template must not issue a member write or overwrite personal rules",
    );
    assert.equal(await page.getByLabel("未接适配器的组件").isDisabled(), true);
    await page.getByRole("button", { name: "用户", exact: true }).click();
    await page
      .getByRole("button", { name: /有个人例外的成员甲.*正常/ })
      .click();
    assert.equal(
      await page.getByLabel("论坛管理", { exact: true }).isChecked(),
      true,
    );
    assert.equal(
      await page.getByLabel("删除规则 1", { exact: true }).inputValue(),
      "deny",
    );
    assert.equal(
      await page.getByLabel("下载规则 1", { exact: true }).inputValue(),
      "allow",
    );
    assert.equal(
      await page
        .getByRole("button", { name: "选择已发布目录", exact: true })
        .isDisabled(),
      true,
    );
    await page.screenshot({
      path: resolve(output, "personal-desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 844 });
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth + 1,
      ),
      "mobile document fits",
    );
    const overflowing = await page
      .locator("button")
      .evaluateAll((buttons) =>
        buttons
          .filter(
            (button) =>
              button.getBoundingClientRect().width > 0 &&
              button.scrollWidth > button.clientWidth + 2,
          )
          .map((button) => button.textContent),
      );
    assert.deepEqual(overflowing, [], "mobile button labels fit");
    await page.screenshot({
      path: resolve(output, "personal-mobile.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 1180, height: 850 });
    await page.getByRole("button", { name: "分组", exact: true }).click();
    await page.getByRole("button", { name: /普通用户.*模板/ }).click();
    await page.getByLabel("论坛管理", { exact: true }).check();
    await page.evaluate(() => {
      window.authorizationTest.failNext = "conflict";
      window.authorizationTest.bumpTemplate();
    });
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page.getByRole("alert").filter({ hasText: "版本冲突" }).waitFor();
    assert.equal(
      await page.getByLabel("论坛管理", { exact: true }).isChecked(),
      true,
      "CAS failure keeps the edit",
    );
    await page
      .getByRole("button", { name: "刷新授权状态", exact: true })
      .click();
    await page
      .getByRole("button", { name: "以当前版本继续保存", exact: true })
      .waitFor();
    assert.equal(
      await page
        .getByRole("button", { name: "保存模板", exact: true })
        .isDisabled(),
      true,
    );
    await page
      .getByRole("button", { name: "以当前版本继续保存", exact: true })
      .click();
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page.getByRole("status").filter({ hasText: "模板已保存" }).waitFor();
    await page
      .getByRole("button", { name: "预览覆盖组员", exact: true })
      .click();
    const preview = page.getByRole("region", {
      name: "覆盖组员确认",
      exact: true,
    });
    await preview.waitFor();
    assert.equal(
      await preview
        .getByRole("button", { name: "确认覆盖", exact: true })
        .isDisabled(),
      true,
    );
    await page.evaluate(() => window.authorizationTest.driftPreview());
    await preview.getByLabel("确认完整覆盖上述用户", { exact: true }).check();
    await preview
      .getByRole("button", { name: "确认覆盖", exact: true })
      .click();
    await page.getByRole("alert").filter({ hasText: "版本冲突" }).waitFor();
    assert.equal(
      await preview.count(),
      1,
      "drifting preview stays visible and is never a success",
    );
    await preview
      .getByRole("button", { name: "关闭覆盖预览", exact: true })
      .click();
    await page.getByLabel("查看传输成员归属", { exact: true }).check();
    await page.evaluate(() => {
      window.authorizationTest.failNext = "uncertain";
      window.authorizationTest.receiptMissing = true;
    });
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page
      .getByRole("alert")
      .filter({ hasText: "操作效果未确认" })
      .waitFor();
    const writeCount = await page.evaluate(
      () =>
        window.authorizationTest.requests.filter(
          (request) => request.kind === "write",
        ).length,
    );
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page
      .getByRole("status")
      .filter({ hasText: "尚未找到原操作回执" })
      .waitFor();
    assert.equal(
      await page
        .getByRole("button", { name: "保存模板", exact: true })
        .isDisabled(),
      true,
    );
    assert.equal(
      await page.evaluate(
        () =>
          window.authorizationTest.requests.filter(
            (request) => request.kind === "write",
          ).length,
      ),
      writeCount,
      "uncertain and missing receipt never create a new write",
    );
    await page.evaluate(() => {
      window.authorizationTest.receiptMissing = false;
    });
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page
      .getByRole("status")
      .filter({ hasText: "原操作回执已确认" })
      .waitFor();
    assert.equal(
      await page
        .getByRole("button", { name: "保存模板", exact: true })
        .isDisabled(),
      false,
    );
    await page.evaluate(() =>
      window.authorizationTest.switchSource(true, "fixture-b"),
    );
    await page.getByText("授权管理者", { exact: true }).waitFor();
    await page.getByRole("button", { name: "用户", exact: true }).click();
    await page
      .getByRole("button", { name: /受保护的授权管理者乙.*正常/ })
      .click();
    assert.equal(
      await page.getByLabel("权限修改", { exact: true }).isChecked(),
      true,
    );
    assert.equal(
      await page.getByLabel("权限修改", { exact: true }).isDisabled(),
      true,
    );
    assert.equal(
      await page
        .getByRole("button", { name: "暂停用户", exact: true })
        .isDisabled(),
      true,
    );
    assert.equal(
      await page
        .getByRole("button", { name: "撤销设备 管理者乙的设备", exact: true })
        .isDisabled(),
      true,
    );
    assert.equal(
      await page
        .getByRole("button", { name: "移除用户", exact: true })
        .isDisabled(),
      true,
    );
    await page
      .getByRole("button", { name: /有个人例外的成员甲.*正常/ })
      .click();
    await page.getByRole("button", { name: "移除用户", exact: true }).click();
    const removal = page.getByRole("alertdialog", {
      name: "确认移除用户",
      exact: true,
    });
    await removal.waitFor();
    assert.equal(
      await page.evaluate(
        () => window.authorizationTest.snapshot.members[0].status,
      ),
      "active",
      "opening confirmation does not remove a member",
    );
    await removal
      .getByRole("button", { name: "取消移除", exact: true })
      .click();
    assert.equal(await removal.count(), 0);
    await page
      .getByRole("button", { name: /受保护的授权管理者乙.*正常/ })
      .click();
    assert.equal(
      await page
        .getByRole("button", { name: "激活分组授权", exact: true })
        .count(),
      0,
    );
    assert.equal(await page.getByLabel("历史论坛范围扩大").count(), 0);
    await page.screenshot({
      path: resolve(output, "remote-protected-desktop.png"),
      fullPage: true,
    });
    await page.getByRole("button", { name: "分组", exact: true }).click();
    await page.getByRole("button", { name: /普通用户.*模板/ }).click();
    await page.getByLabel("资源管理与共享作业", { exact: true }).check();
    await page.evaluate(() => {
      window.authorizationTest.failNext = "pause";
      window.authorizationTest.receiptMissing = true;
    });
    await page.getByRole("button", { name: "保存模板", exact: true }).click();
    await page.getByText("原操作效果未确认", { exact: true }).waitFor();
    const pausedTrace = await page.evaluate(() => {
      const writes = window.authorizationTest.requests.filter(
        (request) => request.kind === "write",
      );
      return {
        operationId: writes.at(-1).request.operation_id,
        count: writes.length,
      };
    });
    assert.equal(
      await page.locator(".authorization-pending code").textContent(),
      pausedTrace.operationId,
    );
    assert.equal(
      await page.getByText("授权管理者", { exact: true }).count(),
      0,
      "pause clears sensitive snapshot",
    );
    assert.equal(
      await page
        .getByRole("button", { name: "重发原请求", exact: true })
        .count(),
      0,
      "paused tracking retains no request body",
    );
    await page.evaluate(() => window.authorizationTest.resumeConnection());
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page
      .getByRole("status")
      .filter({ hasText: "尚未找到原操作回执" })
      .waitFor();
    assert.equal(
      await page.locator(".authorization-pending code").textContent(),
      pausedTrace.operationId,
    );
    await page.evaluate(() => {
      window.authorizationTest.receiptMissing = false;
    });
    await page.getByRole("button", { name: "查询原操作", exact: true }).click();
    await page.getByText("授权管理者", { exact: true }).waitFor();
    assert.equal(await page.locator(".authorization-pending").count(), 0);
    assert.deepEqual(
      await page.evaluate(() => {
        const requests = window.authorizationTest.requests;
        return {
          count: requests.filter((request) => request.kind === "write").length,
          queried: requests
            .filter((request) => request.kind === "operation_receipt")
            .map((request) => request.operation_id),
        };
      }),
      {
        count: pausedTrace.count,
        queried: [pausedTrace.operationId, pausedTrace.operationId],
      },
      "same-scope recovery queries only the original operation and never resends",
    );
    await page.evaluate(() => window.authorizationTest.pauseConnection());
    await page.getByRole("alert").filter({ hasText: "服务暂不可用" }).waitFor();
    assert.equal(
      await page.getByText("授权管理者", { exact: true }).count(),
      0,
      "repeated pause still invalidates after generation advances",
    );
    await page.evaluate(() =>
      window.authorizationTest.switchSource(true, "fixture-c"),
    );
    await page.getByText("授权管理者", { exact: true }).waitFor();
    assert.equal(
      await page.locator(".authorization-pending").count(),
      0,
      "actual source switch drops original scope tracking",
    );
    assert.deepEqual(errors, [], "fixture has no browser exceptions");
    process.stdout.write(
      "Authorization browser contract batch passed: template isolation, personal/file exceptions, unavailable component, CAS draft retention, frozen overwrite drift, original-op uncertainty, pause/recovery receipt tracking, remote protection, desktop/mobile layout.\n",
    );
  }
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
