import assert from "node:assert/strict";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const modulePath = process.argv[2];
if (!modulePath)
  throw new Error("Supply the installed Playwright module entry path");
const { chromium } = await import(pathToFileURL(resolve(modulePath)).href);
const browser = await chromium.launch({ channel: "chrome", headless: true });
const output = resolve("artifacts/server-account-ui-visual");
try {
  for (const width of [1366, 390]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto("http://127.0.0.1:18764");
    await page.getByRole("button", { name: "服务器", exact: true }).click();
    await page
      .getByLabel("邀请代码", { exact: true })
      .fill("isolated-visual-invitation");
    await page.locator(".workspace-join-form button[type=submit]").click();
    await page.getByLabel(/^账号（必填）/).waitFor();
    await page.getByLabel(/^账号（必填）/).fill("test_user");
    await page.getByLabel(/^账号密码（必填）/).fill("isolated-password-1");
    await page.getByLabel(/^确认账号密码（必填）/).fill("isolated-password-2");
    await page.getByLabel("昵称（必填）", { exact: true }).fill("界面测试用户");
    await page.getByLabel(/^服务器密码/).fill("entry-gate-password");
    await page.screenshot({
      path: resolve(output, `register-${width}.png`),
      fullPage: true,
    });
    await page.locator(".workspace-join-form button[type=submit]").click();
    await page.getByText("两次输入的账号密码不一致", { exact: true }).waitFor();
    assert.equal(
      await page
        .locator(".workspace-join-form button[type=submit]")
        .isEnabled(),
      true,
    );
    await page
      .getByRole("button", { name: "登录已有账号", exact: true })
      .click();
    assert.equal(await page.getByLabel(/^账号密码（必填）/).inputValue(), "");
    assert.equal(await page.getByLabel(/^确认账号密码（必填）/).count(), 0);
    assert.equal(await page.getByLabel(/^服务器密码/).count(), 0);
    await page.getByLabel(/^账号密码（必填）/).fill("isolated-password-1");
    await page.screenshot({
      path: resolve(output, `login-${width}.png`),
      fullPage: true,
    });
    await page.locator(".workspace-join-form button[type=submit]").click();
    await page.getByText("账号已登录", { exact: true }).waitFor();
    assert.equal(
      await page.evaluate(() => document.body.dataset.accountRefresh),
      "remote:true",
    );
    assert.equal(await page.getByLabel(/^账号密码（必填）/).inputValue(), "");
    const capacity = page.locator("#server-listener-capacity");
    await capacity.fill("129");
    assert.equal(
      await page
        .getByRole("button", { name: "保存容量", exact: true })
        .isEnabled(),
      false,
    );
    await capacity.fill("2");
    await page.getByRole("button", { name: "保存容量", exact: true }).click();
    await page.waitForFunction(
      () => document.querySelector("#server-listener-capacity")?.value === "2",
    );
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth > innerWidth,
    );
    assert.equal(overflow, false, `${width}px horizontal overflow`);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log(
    "Account registration/login and capacity UI: desktop and 390px checks passed; fixture only, not native authentication evidence.",
  );
} finally {
  await browser.close();
}
