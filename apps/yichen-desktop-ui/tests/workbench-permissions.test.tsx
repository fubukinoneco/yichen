import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { PermissionSettings } from "../src/components/settings/llm-workbench/permissions.js";
import {
  createWorkbenchPermissionRuntime, defaultReviewRisk, type PermissionSnapshot, type PermissionUpdate, type WorkbenchPermissionRuntime,
  type PermissionTarget, type ScopedDirectories,
} from "../src/platform/workbench-permissions.js";
import type { InteractiveProject, InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";

const member = "server:workspace:member";
const initial: PermissionSnapshot = {
  revision: 0, default_mode: "user_approval", custom_rules: {}, server_status: "ready",
  features: ["session.read", "session.send"], models: [
    { ref: "model:a", channel_id: "channel-one", display_name: "Model A" },
  ], tool_refs: ["tool:a"], subjects: [
    { subject_id: "owner", kind: "local_owner", display_name: "Owner", status: "active", core_admin: true },
    { subject_id: member, kind: "member", display_name: "Member", status: "active", core_admin: false },
  ], subject: null, grant: null,
};

test("permission runtime uses the private commands and rejects a different subject receipt", async () => {
  let response: unknown = initial;
  const calls: unknown[][] = [];
  const runtime = createWorkbenchPermissionRuntime(async (name, operation, payload) => {
    calls.push([name, operation, payload]);
    return response;
  });
  assert.equal((await runtime.read()).subjects[1]?.subject_id, member);
  assert.deepEqual(calls[0], ["conversation_framework_permissions_get", "conversation.framework.permissions.get", {}]);
  const ceiling = { features: ["session.read"], model_refs: [], tool_refs: [], allowed_modes: ["user_approval"] as const };
  const request = { kind: "subject", expected_revision: 0, subject_id: member, ceiling } as const;
  response = { kind: "subject", subject_id: "another", revision: 1, ceiling };
  await assert.rejects(runtime.write(request), { code: "conversation.framework.permission_result_unconfirmed" });
  assert.deepEqual(calls[1], ["conversation_framework_permissions_set", "conversation.framework.permissions.set", request]);
  response = { kind: "subject", subject_id: member, revision: 1, ceiling };
  assert.equal((await runtime.write(request)).revision, 1);
  response = { default_mode: "full", allowed_modes: ["user_approval"] };
  await assert.rejects(runtime.defaults(), { code: "conversation.framework.permission_result_unconfirmed" });
});

test("review-risk settings are exact and unknown cannot become a bypass", async () => {
  let response: unknown = initial;
  const runtime = createWorkbenchPermissionRuntime(async () => response);
  assert.deepEqual((await runtime.read()).review_risk_rules, defaultReviewRisk);
  response = { ...initial, review_risk_rules: { ...defaultReviewRisk, unknown: "allow" } };
  await assert.rejects(runtime.read(), { code: "conversation.framework.permission_result_unconfirmed" });
  const rules = { ...defaultReviewRisk, high: "user_approval" } as const;
  const request = { kind: "defaults", expected_revision: 0, default_mode: "auto_review",
    custom_rules: {}, review_risk_rules: rules } as const;
  response = { ...request, revision: 1, review_risk_rules: defaultReviewRisk };
  await assert.rejects(runtime.write(request), { code: "conversation.framework.permission_result_unconfirmed" });
  response = { ...request, revision: 1 };
  const saved = await runtime.write(request);
  assert.equal(saved.kind, "defaults");
  assert.deepEqual(saved.review_risk_rules, rules);
});

test("folder permission receipts are isolated to the exact project or session", async () => {
  const project = { project_id: "1".repeat(32), conversation_id: null };
  const session = { ...project, conversation_id: "2".repeat(32) };
  const ref = "3".repeat(32);
  const grant = { grant_ref: ref, access: "read", version: 1, display_path: "I:\\资料" };
  const calls: unknown[][] = [];
  let response: unknown = { ...project, revision: 5, grants: [grant] };
  const runtime = createWorkbenchPermissionRuntime(async (name, operation, payload) => {
    calls.push([name, operation, payload]);
    return response;
  });
  assert.deepEqual(await runtime.directories(project), response);
  assert.deepEqual(calls[0], ["conversation_framework_session_directories_list", "conversation.framework.session.directories.list",
    { project_id: project.project_id }]);
  await assert.rejects(runtime.directories(session), { code: "conversation.framework.permission_result_unconfirmed" });
  response = { ...session, revision: 5, grants: [{ ...grant, access: "write" }] };
  await assert.rejects(runtime.directories(session), { code: "conversation.framework.permission_result_unconfirmed" });
  response = { ...project, revision: 6, grants: [] };
  assert.deepEqual(await runtime.revokeDirectory(project, ref, 5), response);
  assert.deepEqual(calls.at(-1), ["conversation_framework_session_directories_revoke", "conversation.framework.session.directories.revoke",
    { project_id: project.project_id, grant_ref: ref, expected_revision: 5 }]);
  const requestId = "4".repeat(32);
  response = { request_id: requestId, status: "cancelled" };
  assert.equal(await runtime.grantReadDirectory(session, 5, requestId), null);
  assert.deepEqual(calls.at(-1), ["conversation_framework_project_directory_select", "conversation.framework.project.directory.select",
    { ...session, scope_access: "read", expected_revision: 5, request_id: requestId }]);
  response = { request_id: requestId, status: "granted", grant_ref: ref, ...session, revision: 6, grants: [grant] };
  assert.deepEqual(await runtime.grantReadDirectory(session, 5, requestId), { ...session, revision: 6, grants: [grant] });
  await assert.rejects(runtime.grantReadDirectory(project, 5, requestId), { code: "conversation.framework.permission_result_unconfirmed" });
  await assert.rejects(runtime.grantReadDirectory(session, 5, "5".repeat(32)), { code: "conversation.framework.permission_result_unconfirmed" });
});

test("local folder grants need a click, show the selected scope, and reconcile a lost reply without retrying it", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>");
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const project: InteractiveProject = { project_id: "a".repeat(32), title: "资料项目", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    parent_project_id: null, has_directory: false, capabilities: { create_project: true, create_session: true, rename: true, delete: true } };
  const session: InteractiveSession = { project_id: project.project_id, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: "b".repeat(32) }, target: { kind: "workbench" },
    title: "资料整理", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, capabilities: { send: true, rename: true, close: true } };
  const projectScope: PermissionTarget = { project_id: project.project_id, conversation_id: null };
  const sessionScope: PermissionTarget = { project_id: project.project_id, conversation_id: session.session.conversation_id };
  const rows = new Map<string | null, ScopedDirectories>([[null, { ...projectScope, revision: 1, grants: [] }],
    [sessionScope.conversation_id, { ...sessionScope, revision: 1, grants: [] }]]);
  const grants: PermissionTarget[] = [];
  const revocations: Array<readonly [PermissionTarget, string, number]> = [];
  const runtime: WorkbenchPermissionRuntime = {
    defaults: async () => ({ default_mode: "user_approval", allowed_modes: ["user_approval"] }),
    read: async () => initial,
    write: async () => { throw new Error("unexpected permission write"); },
    directories: async (scope) => rows.get(scope.conversation_id)!,
    grantReadDirectory: async (scope, expectedRevision, requestId) => {
      assert.match(requestId, /^[a-f0-9]{32}$/u);
      assert.equal(expectedRevision, 1);
      grants.push(scope);
      const state: ScopedDirectories = { ...scope, revision: 2, grants: [{
        grant_ref: (scope.conversation_id === null ? "c" : "d").repeat(32), access: "read", version: 1,
        display_path: scope.conversation_id === null ? "I:\\项目资料" : "I:\\会话资料",
      }] };
      rows.set(scope.conversation_id, state);
      if (scope.conversation_id === null) throw new Error("lost reply after commit");
      return state;
    },
    revokeDirectory: async (scope, ref, expectedRevision) => {
      revocations.push([scope, ref, expectedRevision]);
      const state = { ...scope, revision: expectedRevision + 1, grants: [] };
      rows.set(scope.conversation_id, state);
      return state;
    },
  };
  const button = (name: string) => Array.from(doc.querySelectorAll("button")).find((item) => item.textContent === name)!;
  try {
    await act(async () => root.render(<PermissionSettings runtime={runtime} refreshToken={0} directoryRuntime={{
      listProjects: async () => ({ projects: [project], nextCursor: null }),
      listSessions: async () => ({ sessions: [session], nextCursor: null }),
    }} />));
    const select = Array.from(doc.querySelectorAll("select")).find((item) => item.options[0]?.textContent === "选择项目或会话")!;
    const choose = (value: string) => act(async () => {
      select.value = value;
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    });
    await choose(`project:${project.project_id}`);
    assert.match(doc.body.textContent ?? "", /项目只读文件夹.*新授权仅允许此项目查看.*ZIP 包内的文本.*不授予修改文件、运行命令、联网或对外发布的权限/u);
    assert.deepEqual(grants, []);
    await act(async () => button("授权只读文件夹").click());
    assert.equal(button("授权只读文件夹").disabled, true);
    assert.equal(select.disabled, true);
    await act(async () => button("重新核对权限").click());
    assert.deepEqual(grants, [projectScope]);
    assert.match(doc.body.textContent ?? "", /I:\\项目资料（只读）/u);
    await act(async () => button("撤销").click());
    assert.deepEqual(revocations, [[projectScope, "c".repeat(32), 2]]);
    await choose(`session:${session.session.conversation_id}`);
    assert.match(doc.body.textContent ?? "", /会话额外文件夹.*新授权仅允许此会话查看/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /I:\\项目资料（只读）/u);
    await act(async () => button("授权只读文件夹").click());
    assert.deepEqual(grants, [projectScope, sessionScope]);
    assert.match(doc.body.textContent ?? "", /I:\\会话资料（只读）/u);
    await act(async () => button("撤销").click());
    assert.deepEqual(revocations.at(-1), [sessionScope, "d".repeat(32), 2]);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});

test("member settings save an exact channel choice; a lost reply cannot repeat the write", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<div id='root'></div>");
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(dom.window.document.getElementById("root")!);
  let reads = 0;
  const writes: PermissionUpdate[] = [];
  let subject = { subject_id: member, revision: 0, ceiling: {
    features: [] as readonly string[], allowed_modes: ["user_approval"] as const,
    model_refs: [] as readonly string[], tool_refs: [] as readonly string[],
  } };
  const runtime: WorkbenchPermissionRuntime = {
    defaults: async () => ({ default_mode: "user_approval", allowed_modes: ["user_approval"] }),
    read: async (request) => { reads += 1; return { ...initial, subject: request?.subject_id === member ? subject : null }; },
    write: async (request) => {
      writes.push(request);
      assert.equal(request.kind, "subject");
      if (request.kind !== "subject") throw new Error("unexpected subject");
      subject = { subject_id: member, revision: 1, ceiling: { ...request.ceiling, allowed_modes: ["user_approval"] } };
      throw new Error("lost reply");
    },
    directories: async () => { throw new Error("no selected session"); },
    grantReadDirectory: async () => { throw new Error("no selected session"); },
    revokeDirectory: async () => { throw new Error("no selected session"); },
  };
  const query = <T extends Element>(selector: string) => (dom.window.document as Document).querySelector<T>(selector)!;
  const button = (name: string) => Array.from((dom.window.document as Document).querySelectorAll("button"))
    .find((item) => item.textContent === name)!;
  try {
    await act(async () => root.render(<PermissionSettings runtime={runtime} refreshToken={0} directoryRuntime={{
      listProjects: async () => ({ projects: [], nextCursor: null }),
      listSessions: async () => ({ sessions: [], nextCursor: null }),
    }} />));
    const select = Array.from((dom.window.document as Document).querySelectorAll("select"))
      .find((item) => item.options[0]?.textContent === "选择注册主体")!;
    await act(async () => {
      select.value = member;
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    });
    const choice = Array.from((dom.window.document as Document).querySelectorAll("label"))
      .find((label) => label.textContent === "选择此渠道当前模型")!.querySelector("input")!;
    await act(async () => choice.click());
    assert.equal(query(".llm-permission-settings").getAttribute("data-settings-dirty"), "true");
    await act(async () => button("保存主体权限").click());
    assert.equal(writes.length, 1);
    assert.deepEqual(writes[0], { kind: "subject", subject_id: member, expected_revision: 0,
      ceiling: { ...subject.ceiling, model_refs: ["model:a"] } });
    assert.equal(query(".llm-permission-settings").getAttribute("data-settings-pending"), "true");
    await act(async () => button("保存主体权限").click());
    assert.equal(writes.length, 1);
    assert.equal(reads, 2);
    await act(async () => button("重新核对权限").click());
    assert.equal(reads, 3);
    assert.equal(writes.length, 1);
    assert.equal(choice.checked, true);
    assert.equal(query(".llm-permission-settings").getAttribute("data-settings-pending"), "false");
    assert.equal(query(".llm-permission-settings").getAttribute("data-settings-dirty"), "false");
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});
