import assert from "node:assert/strict";

export async function diagnoseServerSettingsDraftFixture(page, origin) {
  await page.goto(`${origin}?scene=registration`);
  await page.locator(".server-registration-field").getByLabel("标题", { exact: true }).waitFor();
  const form = page.locator(".server-entry-secret-form");
  const registration = await page.evaluate(() => {
    const panel = document.querySelector(".server-authentication-panel");
    const fixture = window.registrationDraftTest;
    const policy = fixture.snapshot.registration_policy;
    return {
      stage: "registration-initialized-before-any-password-input",
      route_scene: new URLSearchParams(location.search).get("scene"),
      heading: panel?.querySelector("h2")?.textContent ?? null,
      management_page: document.querySelector(".server-management-page")?.getAttribute("data-page") ?? null,
      snapshot: {
        initialized: fixture.snapshot.initialized,
        server_supported: fixture.snapshot.server_supported,
        workspace_id: fixture.snapshot.workspace_id,
        join_password_configured: fixture.snapshot.join_password_configured,
        policy_workspace_id: policy?.workspace_id,
        policy_revision: policy?.revision,
        password_required: policy?.password_required,
        field_count: policy?.fields.length,
      },
      forms: [...(panel?.querySelectorAll("form") ?? [])].map((element) => ({ class_name: element.className })),
      inputs: [...(panel?.querySelectorAll("input") ?? [])].map((element) => ({
        type: element.type,
        aria_label: element.getAttribute("aria-label"),
        disabled: element.disabled,
        labels: [...(element.labels ?? [])].map((label) => label.textContent),
      })),
      buttons: [...(panel?.querySelectorAll("button") ?? [])].map((element) => ({
        text: element.textContent,
        aria_label: element.getAttribute("aria-label"),
        disabled: element.disabled,
      })),
      request_protocols: fixture.requests.map((request) => request.protocol),
    };
  });
  process.stdout.write(`${JSON.stringify({
    ...registration,
    locator_counts: {
      password_form: await form.count(),
      password_input_by_type: await form.locator('input[type="password"]').count(),
      exact_password_label: await form.getByLabel("服务器密码", { exact: true }).count(),
      password_label_with_space_boundary: await form.getByLabel(/^服务器密码(?:\s|$)/u).count(),
      password_label_prefix: await form.getByLabel(/^服务器密码/u).count(),
    },
  })}\n`);

  await page.goto(origin);
  await page.getByRole("button", { name: /普通用户.*模板/ }).click();
  const authorization = await page.evaluate(() => {
    const panel = document.querySelector(".server-authorization-panel");
    const fixture = window.authorizationTest;
    const group = fixture.snapshot.groups.find((value) => value.group_id === "member");
    return {
      stage: "groups-selected-before-any-write",
      snapshot: {
        initialized: fixture.snapshot.initialized,
        local_owner: fixture.snapshot.local_owner,
        workspace_id: fixture.snapshot.workspace_id,
        group_revision: group?.revision,
        template_revision: group?.template_revision,
      },
      heading: panel?.querySelector("h2")?.textContent ?? null,
      inputs: [...(panel?.querySelectorAll("input") ?? [])].map((element) => ({
        type: element.type,
        aria_label: element.getAttribute("aria-label"),
        disabled: element.disabled,
        labels: [...(element.labels ?? [])].map((label) => label.textContent),
      })),
      buttons: [...(panel?.querySelectorAll("button") ?? [])].map((element) => ({
        text: element.textContent,
        aria_label: element.getAttribute("aria-label"),
        disabled: element.disabled,
      })),
      request_kinds: fixture.requests.map((request) => request.kind),
    };
  });
  process.stdout.write(`${JSON.stringify(authorization)}\n`);
}

export async function verifyServerSettingsDrafts(page, origin) {
  await page.goto(`${origin}?scene=registration`);
  const title = page.locator(".server-registration-field").getByLabel("标题", { exact: true });
  const saveRegistration = page.getByRole("button", { name: "保存认证设置", exact: true });
  const requirePassword = page.getByLabel("注册时必须提供服务器密码", { exact: true });
  const continueRegistration = page.getByRole("button", { name: "以当前版本继续保存", exact: true });
  const joinPassword = page.locator(".server-entry-secret-form").getByLabel(/^服务器密码/u);
  await title.fill("Unsaved registration title");
  assert.equal(await joinPassword.count(), 1, "the actual registration scene exposes one join-password field");
  assert.equal(await joinPassword.getAttribute("type"), "password");
  await joinPassword.fill("fixture-password-not-a-secret");
  await page.getByRole("button", { name: "更换密码", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "加入密码已更新" }).waitFor();
  assert.equal(await title.inputValue(), "Unsaved registration title");
  const readsBeforeRecovery = await page.evaluate(() => window.registrationDraftTest.requests.filter((request) => request.protocol === "server.control.snapshot").length);
  assert.equal(await page.evaluate(() => window.registrationDraftTest.recoverySubscriberCount()), 1, "the actual native recovery observer is subscribed");
  await page.evaluate(() => window.registrationDraftTest.publish());
  assert.equal(await page.evaluate(() => window.registrationDraftTest.requests.filter((request) => request.protocol === "server.control.snapshot").length), readsBeforeRecovery + 1, "equivalent recovery notification reads through the active observer");
  assert.equal(await title.inputValue(), "Unsaved registration title", "equivalent recovery data keeps the draft");
  assert.equal(await page.evaluate(() => window.registrationDraftTest.requests.filter((request) => request.protocol === "server.control.registration_policy_set").length), 0);
  process.stdout.write("Settings draft stage passed: independent password and equivalent snapshot.\n");

  await page.evaluate(async () => {
    window.registrationDraftTest.bumpPolicy();
    await window.registrationDraftTest.publish();
  });
  process.stdout.write(`${JSON.stringify(await page.evaluate(() => ({
    stage: "registration-external-recovery-injected",
    injected_revision: window.registrationDraftTest.snapshot.registration_policy.revision,
    rendered_version: document.querySelector(".server-service-heading > span")?.textContent ?? null,
    unsaved_title_retained: document.querySelector('.server-registration-field input[type="text"]')?.value === "Unsaved registration title",
    password_requirement_checked: document.querySelector('.server-auth-mode-row input[type="checkbox"]')?.checked,
    recovery_subscribers: window.registrationDraftTest.recoverySubscriberCount(),
    recovery_notifications: window.registrationDraftTest.recoveryNotifications,
    request_protocols: window.registrationDraftTest.requests.map((request) => request.protocol),
  })))}\n`);
  await page.getByRole("status").filter({ hasText: "服务端注册设置已变更" }).waitFor();
  assert.equal(await page.locator(".server-service-heading > span").textContent(), "版本 4", "the real recovery event renders the injected policy revision");
  assert.equal(await title.inputValue(), "Unsaved registration title");
  assert.equal(await saveRegistration.isDisabled(), true);
  await continueRegistration.click();
  await saveRegistration.click();
  await page.getByRole("status").filter({ hasText: "服务器认证模式和注册申请表已保存" }).waitFor();
  assert.equal(await page.evaluate(() => window.registrationDraftTest.requests.find((request) => request.protocol === "server.control.registration_policy_set").payload.expected_revision), 4, "only explicit confirmation uses the newer CAS revision");
  process.stdout.write("Settings draft stage passed: explicit external-revision CAS confirmation.\n");

  await title.fill("Draft kept when password closes");
  await page.getByRole("button", { name: "关闭密码", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "加入密码已关闭" }).waitFor();
  assert.equal(await title.inputValue(), "Draft kept when password closes");
  assert.equal(await saveRegistration.isDisabled(), true, "a dirty password-required draft is not an active server constraint");
  await requirePassword.uncheck();
  assert.equal(await requirePassword.isDisabled(), true, "password requirement cannot be enabled without a configured password");
  process.stdout.write("Settings draft stage passed: password closure preserves draft and current constraints.\n");
  await continueRegistration.click();
  await page.evaluate(() => { window.registrationDraftTest.nextResponse = "stale"; });
  await saveRegistration.click();
  await page.getByRole("status").filter({ hasText: "最新版本尚未核对" }).waitFor();
  assert.equal(await title.inputValue(), "Draft kept when password closes");
  const writesAfterStale = await page.evaluate(() => window.registrationDraftTest.requests.filter((request) => request.protocol === "server.control.registration_policy_set").length);
  await page.getByRole("button", { name: "刷新互联状态", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "服务端注册设置已变更" }).waitFor();
  assert.equal(await title.inputValue(), "Draft kept when password closes");
  assert.equal(await page.evaluate(() => window.registrationDraftTest.requests.filter((request) => request.protocol === "server.control.registration_policy_set").length), writesAfterStale, "stale success and refresh never resend a mutation");
  process.stdout.write("Settings draft stage passed: stale save and refresh retain draft without resubmission.\n");

  await continueRegistration.click();
  await title.fill("Unsaved title while password request is held");
  await joinPassword.fill("held-password-not-a-secret");
  await page.evaluate(() => { window.registrationDraftTest.nextResponse = "hold"; });
  await page.getByRole("button", { name: "设置密码", exact: true }).click();
  await page.waitForFunction(() => window.registrationDraftTest.nextResponse === null);
  await page.evaluate(async () => {
    window.registrationDraftTest.bumpPolicy();
    await window.registrationDraftTest.publish();
  });
  await page.getByRole("status").filter({ hasText: "服务端注册设置已变更" }).waitFor();
  const latestRevision = await page.evaluate(() => window.registrationDraftTest.snapshot.registration_policy.revision);
  await page.evaluate(() => window.registrationDraftTest.releaseResponse());
  await page.getByRole("status").filter({ hasText: "加入密码已更新" }).waitFor();
  assert.equal(await title.inputValue(), "Unsaved title while password request is held");
  assert.equal(await page.locator(".server-service-heading > span").textContent(), `版本 ${latestRevision}`, "late published password data cannot rewind the latest policy revision");
  assert.equal(await saveRegistration.isDisabled(), true);

  process.stdout.write("Settings draft stage passed: held password response preserves dirty input and latest policy.\n");

  await joinPassword.fill("old-source-password");
  await page.evaluate(() => { window.registrationDraftTest.nextResponse = "hold"; });
  await page.getByRole("button", { name: "更换密码", exact: true }).click();
  await page.waitForFunction(() => window.registrationDraftTest.nextResponse === null);
  await page.evaluate(() => window.registrationDraftTest.switchSource("workspace-b"));
  await title.fill("New source registration draft");
  await page.evaluate(() => window.registrationDraftTest.releaseResponse());
  assert.equal(await title.inputValue(), "New source registration draft");
  assert.equal(await page.getByRole("status").filter({ hasText: "加入密码已更新" }).count(), 0, "old control completion cannot publish success into the new source");
  assert.equal(await saveRegistration.isDisabled(), false);
  process.stdout.write("Settings draft stage passed: old password source cannot mutate the new source.\n");

  await page.goto(origin);
  await page.getByRole("button", { name: /普通用户.*模板/ }).click();
  const groupName = page.getByLabel("分组显示名称", { exact: true });
  const saveTemplate = page.getByRole("button", { name: "保存模板", exact: true });
  await groupName.fill("Unsaved group name");
  await page.getByLabel("资源管理与共享作业", { exact: true }).check();
  await saveTemplate.click();
  await page.getByText("模板 v2", { exact: true }).waitFor();
  assert.equal(await groupName.inputValue(), "Unsaved group name", "template save does not save or erase the name draft");
  assert.equal(await page.evaluate(() => window.authorizationTest.snapshot.groups.find((group) => group.group_id === "member").display_name), "普通用户");
  process.stdout.write("Settings draft stage passed: template save preserves unsaved group name.\n");

  await page.getByLabel("论坛管理", { exact: true }).check();
  await page.getByRole("button", { name: "保存显示名称", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "分组更名已完成" }).waitFor();
  assert.equal(await page.getByLabel("论坛管理", { exact: true }).isChecked(), true, "rename cannot erase unsaved permission input");
  assert.equal(await page.evaluate(() => window.authorizationTest.snapshot.groups.find((group) => group.group_id === "member").template.grants.some((grant) => grant.permission_id === "module:server.forum:manage")), false);
  process.stdout.write("Settings draft stage passed: rename preserves unsaved permission draft.\n");

  await groupName.fill("Name remains after later external version");
  await page.evaluate(() => { window.authorizationTest.bumpNextSnapshot = true; });
  await saveTemplate.click();
  await page.getByText("服务端已变更，当前编辑仍保留", { exact: true }).waitFor();
  assert.equal(await groupName.inputValue(), "Name remains after later external version");
  assert.equal(await saveTemplate.isDisabled(), true, "later snapshot revision is not accepted as the save receipt baseline");
  process.stdout.write("Settings draft stage passed: later snapshot cannot replace the receipt baseline.\n");
  await page.getByRole("button", { name: "以当前版本继续保存", exact: true }).click();

  await page.evaluate(() => { window.authorizationTest.holdNextResponse = true; });
  await saveTemplate.click();
  await page.waitForFunction(() => window.authorizationTest.holdNextResponse === false);
  await page.evaluate(() => window.authorizationTest.switchSource(false, "fixture-b"));
  await page.getByRole("button", { name: /普通用户.*模板/ }).click();
  await groupName.fill("New selected source group name");
  await page.evaluate(() => window.authorizationTest.releaseResponse());
  assert.equal(await groupName.inputValue(), "New selected source group name");
  assert.equal(await page.getByText("模板 v1", { exact: true }).count(), 1);
  assert.equal(await saveTemplate.isDisabled(), false);
  process.stdout.write("Settings draft stage passed: old group source cannot mutate the new selection.\n");
}
