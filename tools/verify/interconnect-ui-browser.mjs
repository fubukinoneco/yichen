import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const output = resolve(root, ".tmp/interconnect-ui-browser");
const sidebarOnly = process.argv.includes("--sidebar-only");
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
      "apps/yichen-desktop-ui/tests/fixtures/interconnect-ui-browser.tsx",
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
      '<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
    );
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
let page;
const errors = [];
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  page = await browser.newPage({
    viewport: { width: 1180, height: 850 },
  });
  page.on("pageerror", (error) => errors.push(error.message));
  const url = `http://127.0.0.1:${server.address().port}`;
  const fit = async () => {
    assert.ok(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth + 1,
      ),
      "page must fit viewport without horizontal overflow",
    );
    const bad = await page.locator("button").evaluateAll((buttons) =>
      buttons
        .filter((button) => {
          const rect = button.getBoundingClientRect();
          return (
            rect.width > 0 &&
            rect.height > 0 &&
            button.scrollWidth > button.clientWidth + 2
          );
        })
        .map(
          (button) => button.getAttribute("aria-label") ?? button.textContent,
        ),
    );
    assert.deepEqual(bad, [], "visible button labels must fit");
  };
  if (!sidebarOnly) {
    await page.goto(`${url}/?surface=workspace`);
    await page.getByRole("heading", { name: "工作区", exact: true }).waitFor();
    const before = await page.evaluate(() => ({
      ...window.interconnectTest.counts,
    }));
    const select = page.getByRole("button", { name: /查看.*一个名称比较长/ });
    await select.click();
    assert.deepEqual(
      await page.evaluate(() => window.interconnectTest.selected),
      [],
      "selection must not activate workspace",
    );
    assert.deepEqual(
      await page.evaluate(() => window.interconnectTest.counts),
      before,
      "cached details must not request remote page",
    );
    await fit();
    await page.screenshot({
      path: resolve(output, "workspace-desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await fit();
    await page.screenshot({
      path: resolve(output, "workspace-narrow.png"),
      fullPage: true,
    });

    await page.getByRole("button", { name: "加入工作区", exact: true }).click();
    await page.getByRole("button", { name: "服务器", exact: true }).click();
    const accountGroup = page.getByRole("group", {
      name: "目标服务器账号",
      exact: true,
    });
    assert.equal(
      await accountGroup
        .getByRole("button", { name: "申请新账号", exact: true })
        .count(),
      1,
    );
    assert.equal(
      await page.locator(".workspace-join-target").getByRole("button").count(),
      2,
      "only device/server are target types",
    );
    await page
      .getByLabel("服务器邀请代码（必填）", { exact: true })
      .fill("fixture-server-invitation");
    await page
      .getByRole("button", { name: "连接并读取申请表", exact: true })
      .click();
    await page.getByLabel("昵称（必填）", { exact: true }).waitFor();
    await fit();
    await page.screenshot({
      path: resolve(output, "workspace-registration-narrow.png"),
      fullPage: true,
    });
    await page.getByLabel(/^账号（必填）/).fill("fixture.user");
    await page.getByLabel(/^账号密码（必填）/).fill("fixture-password");
    await page
      .getByLabel("确认账号密码（必填）", { exact: true })
      .fill("different-password");
    await page.getByLabel("昵称（必填）", { exact: true }).fill("测试账号");
    await page
      .getByLabel(/^服务器密码（必填）/)
      .fill("fixture-server-password");
    await page
      .getByRole("button", { name: "提交注册申请", exact: true })
      .click();
    await page.getByText(/两次.*密码.*不一致|密码.*不一致/).waitFor();
    assert.equal(
      await page.evaluate(
        () =>
          window.interconnectTest.counts["workspace.server_account.register"] ??
          0,
      ),
      0,
      "mismatched confirmation must not register",
    );
    await accountGroup
      .getByRole("button", { name: "登录已有账号", exact: true })
      .click();
    assert.equal(
      await page.getByLabel("确认账号密码（必填）", { exact: true }).count(),
      0,
      "login has no registration fields",
    );
    await page.getByLabel(/^账号密码（必填）/).fill("fixture-password");
    await page
      .getByRole("button", { name: "登录服务器账号", exact: true })
      .click();
    await page.getByText("账号已登录", { exact: true }).waitFor();
    assert.deepEqual(
      await page.evaluate(() => window.interconnectTest.selected),
      [],
      "login without active workspace must not silently activate it",
    );

    await page.goto(`${url}/?surface=workspace&slow-read=1`);
    await page.getByRole("button", { name: "加入工作区", exact: true }).click();
    await page
      .getByLabel("个人设备邀请代码（必填）", { exact: true })
      .fill("fixture-personal-invitation");
    await page
      .getByRole("button", { name: "加入个人设备", exact: true })
      .click();
    await page
      .getByRole("button", { name: "查看刚加入的个人设备的信息", exact: true })
      .waitFor();
    await page.evaluate(() => window.interconnectTest.releaseWorkspaceRead());
    await page.waitForFunction(
      () =>
        !document
          .querySelector('[aria-label="刷新工作区"]')
          ?.hasAttribute("disabled"),
    );
    assert.equal(
      await page
        .getByRole("button", {
          name: "查看刚加入的个人设备的信息",
          exact: true,
        })
        .count(),
      1,
      "late readonly snapshot cannot erase successful join",
    );

    await page.goto(
      `${url}/?surface=workspace&slow-command=workspace.interconnect.server_join_prepare`,
    );
    await page.getByRole("button", { name: "加入工作区", exact: true }).click();
    await page.getByRole("button", { name: "服务器", exact: true }).click();
    await page
      .getByLabel("服务器邀请代码（必填）", { exact: true })
      .fill("fixture-server-invitation");
    await page
      .getByRole("button", { name: "连接并读取申请表", exact: true })
      .click();
    await page
      .getByRole("button", { name: "正在读取申请表", exact: true })
      .waitFor();
    await page.evaluate(() => window.interconnectTest.switchActiveWorkspace());
    await page
      .getByRole("button", { name: "查看已切换的新工作区的信息", exact: true })
      .waitFor();
    await page.getByRole("button", { name: "加入工作区", exact: true }).click();
    await page.getByRole("button", { name: "服务器", exact: true }).click();
    await page
      .getByLabel("服务器邀请代码（必填）", { exact: true })
      .fill("new-scope-invitation");
    await page
      .getByRole("button", { name: "连接并读取申请表", exact: true })
      .click();
    await page.waitForFunction(
      () =>
        window.interconnectTest.counts[
          "workspace.interconnect.server_join_prepare"
        ] === 2,
    );
    await page.evaluate(() => window.interconnectTest.releaseScopedRequest());
    assert.equal(
      await page
        .getByRole("button", { name: "正在读取申请表", exact: true })
        .isDisabled(),
      true,
      "old finally must not unlock the new scope request",
    );
    assert.equal(
      await page.getByLabel("昵称（必填）", { exact: true }).count(),
      0,
      "preparation from old active workspace must not publish a registration form",
    );
    await page.evaluate(() => window.interconnectTest.releaseScopedRequest(1));
    await page
      .getByRole("heading", { name: "新作用域服务器", exact: true })
      .waitFor();
    await page.getByLabel("昵称（必填）", { exact: true }).waitFor();

    await page.goto(
      `${url}/?surface=workspace&slow-command=workspace.interconnect.reconnect`,
    );
    await page.getByRole("button", { name: /连接书房/ }).click();
    await page.waitForFunction(
      () =>
        window.interconnectTest.counts["workspace.interconnect.reconnect"] ===
        1,
    );
    await page.evaluate(() => window.interconnectTest.switchActiveWorkspace());
    await page
      .getByRole("button", { name: "查看已切换的新工作区的信息", exact: true })
      .waitFor();
    await page.evaluate(() => window.interconnectTest.releaseScopedRequest());
    await page.waitForFunction(
      () =>
        !document
          .querySelector('[aria-label="刷新工作区"]')
          ?.hasAttribute("disabled"),
    );
    assert.equal(
      await page
        .getByRole("button", {
          name: "查看已切换的新工作区的信息",
          exact: true,
        })
        .count(),
      1,
      "old reconnect must not overwrite new active workspace directory",
    );
    assert.deepEqual(
      await page.evaluate(() => window.interconnectTest.selected),
      [],
      "old reconnect must not navigate new scope",
    );

    await page.goto(
      `${url}/?surface=workspace&slow-command=workspace.interconnect.server_join_prepare`,
    );
    await page.getByRole("button", { name: "加入工作区", exact: true }).click();
    await page.getByRole("button", { name: "服务器", exact: true }).click();
    await page
      .getByLabel("服务器邀请代码（必填）", { exact: true })
      .fill("fixture-server-invitation");
    await page
      .getByRole("button", { name: "连接并读取申请表", exact: true })
      .click();
    await page
      .getByRole("button", { name: "正在读取申请表", exact: true })
      .waitFor();
    await page.evaluate(() => window.interconnectTest.reloadSameWorkspace());
    await page.locator('[data-page-scope="same-workspace-reloaded"]').waitFor();
    await page.evaluate(() => window.interconnectTest.releaseScopedRequest());
    assert.equal(
      await page
        .getByRole("button", { name: "加入工作区", exact: true })
        .isDisabled(),
      false,
      "new page scope must not remain blocked by old request",
    );
    assert.equal(
      await page.getByLabel("昵称（必填）", { exact: true }).count(),
      0,
      "same workspace id reload must invalidate old identity/page preparation",
    );

    await page.setViewportSize({ width: 1180, height: 850 });
    await page.goto(`${url}/?surface=server`);
    await page
      .getByRole("heading", { name: /互联.*管理|工作区.*服务器.*管理/ })
      .first()
      .waitFor();
    await fit();
    await page.screenshot({
      path: resolve(output, "server-desktop.png"),
      fullPage: true,
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await fit();
    await page.screenshot({
      path: resolve(output, "server-narrow.png"),
      fullPage: true,
    });
    await page.getByRole("button", { name: /^成员\s+1$/ }).click();
    await page
      .getByRole("button", { name: "查看测试成员的服务器资料", exact: true })
      .click();
    const dialog = page.getByRole("dialog", {
      name: "测试成员的服务器资料",
      exact: true,
    });
    await dialog.waitFor();
    assert.ok(
      await dialog.evaluate((element) => {
        const rect = element.getBoundingClientRect();
        return (
          rect.left >= 0 &&
          rect.top >= 0 &&
          rect.right <= innerWidth &&
          rect.bottom <= innerHeight
        );
      }),
      "member dialog must fit the viewport, not a containing panel",
    );
    assert.ok(
      await page
        .locator(".server-member-public-card-layer")
        .evaluate((element) => {
          const rect = element.getBoundingClientRect();
          return (
            Math.abs(rect.left) < 1 &&
            Math.abs(rect.top) < 1 &&
            Math.abs(rect.width - innerWidth) < 1 &&
            Math.abs(rect.height - innerHeight) < 1
          );
        }),
      "member overlay must retain viewport ownership",
    );
    await page.screenshot({
      path: resolve(output, "server-member-dialog-narrow.png"),
      fullPage: true,
    });
    await page
      .getByRole("button", { name: "关闭服务器资料", exact: true })
      .click();
  }

  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${url}/?surface=sidebar`);
  await page.getByText("个人设备", { exact: true }).first().waitFor();
  await fit();
  const counts = await page.evaluate(() => window.interconnectTest.counts);
  assert.equal(
    counts["interconnect.network_settings.status"] ?? 0,
    0,
    "sidebar must not read network configuration",
  );
  assert.equal(
    counts["server.initialization_readiness"] ?? 0,
    0,
    "sidebar must not start initialization readiness",
  );
  await page.screenshot({
    path: resolve(output, "sidebar.png"),
    fullPage: true,
  });
  await page.evaluate(() => window.interconnectTest.stopPersonal());
  await page.waitForFunction(() =>
    document.querySelector(".fixture-sidebar")?.textContent?.includes("未开放"),
  );
  await page.evaluate(() => window.interconnectTest.staleServer());
  await page.waitForFunction(() =>
    /上次：正在监听/.test(
      document.querySelector(".fixture-sidebar")?.textContent ?? "",
    ),
  );
  assert.ok(
    await page.getByText(/数据待更新/).isVisible(),
    "stale status must be explicitly marked",
  );
  await page.screenshot({
    path: resolve(output, "sidebar-stale.png"),
    fullPage: true,
  });
  assert.deepEqual(errors, [], "UI must render without uncaught errors");
  process.stdout.write(
    `Interconnect UI browser checks passed; screenshots: ${output}\n`,
  );
} catch (error) {
  if (page) {
    await page.screenshot({
      path: resolve(output, "failure.png"),
      fullPage: true,
    });
    process.stderr.write(
      `${JSON.stringify({ pageErrors: errors, body: (await page.locator("body").innerText()).slice(0, 2000) })}\n`,
    );
  }
  throw error;
} finally {
  if (browser) await browser.close();
  await new Promise((done) => server.close(done));
}
