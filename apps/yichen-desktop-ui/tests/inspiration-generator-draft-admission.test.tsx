import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act } from "react";
import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import { DurableInspirationSession } from "../../../components/system/yichen.inspiration_generator/frontend/durable-session.js";
import type { ComponentHostPorts, WorkbenchTaskPort } from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import { InspirationGeneratorView } from "../../../components/system/yichen.inspiration_generator/frontend/inspiration-generator-view.js";
import { InspirationInstanceStateStore } from "../../../components/system/yichen.inspiration_generator/frontend/instance-state-store.js";
import { cloneTemplate, emptyRichDocument, type ComponentSnapshot, type SharedInspirationDraft } from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import { DEFAULT_INSPIRATION_TEMPLATE } from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";
import type { ComponentAuthorRuntimePort, InspirationDurableState, InspirationSessionPort } from "../src/components/component-authoring-api.js";

function gate() {
  let release!: () => void;
  const wait = new Promise<void>((resolve) => { release = resolve; });
  return { wait, release };
}

function ownerJson(value: SharedInspirationDraft): SharedInspirationDraft {
  return JSON.parse(JSON.stringify(value, (_key, node: unknown) => {
    if (node === null || typeof node !== "object" || Array.isArray(node)) return node;
    const entries = Object.entries(node as Record<string, unknown>);
    return Object.fromEntries(entries.reverse());
  })) as SharedInspirationDraft;
}

async function fixture(t: TestContext, previousGeneration = false, persistedDraft?: SharedInspirationDraft) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><main id='root'></main>");
  const doc = dom.window.document as Document;
  const globals = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    globals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const template = DEFAULT_INSPIRATION_TEMPLATE;
  const frozenTemplate = persistedDraft?.template_library[0] ?? template;
  const previousResult: ComponentSnapshot | null = previousGeneration ? {
    template: cloneTemplate(frozenTemplate), extra_prompt: emptyRichDocument(), rounds_input: 1,
    active_execution_ref: null, delivery_timing: null, reattach_required_asset_ids: [],
    session: {
      schema_version: "1", generation_session_id: "previous-generation", template: cloneTemplate(frozenTemplate),
      extra_prompt: emptyRichDocument(), target_rounds: 1, phase: "stopped", rounds: [],
      stop_requested: true, cache_limit_reached: false, created_at: "2026-11-17T00:00:00Z", updated_at: "2026-11-17T00:00:00Z",
    },
  } : null;
  let document: InspirationDurableState<SharedInspirationDraft, ComponentSnapshot> = {
    revision: previousResult ? 2 : 1, draft_revision: 1, result_revision: previousResult ? 1 : 0,
    draft: persistedDraft ?? { draft: cloneTemplate(template), extra_prompt: emptyRichDocument(), rounds_input: 5,
      template_library: [cloneTemplate(template)], selected_template_id: template.template_id },
    result: previousResult, pending: null, last_ack: null, last_unconfirmed: null,
  };
  const begins: { expected: number; actual: number; proof?: string }[] = [];
  const submits: Parameters<WorkbenchTaskPort["taskSubmit"]>[0][] = [];
  const notices: string[] = [];
  let nextDraftReply: ReturnType<typeof gate> | undefined;
  let nextProjectionProof: ReturnType<typeof gate> | undefined;
  let rejectNextDraft = false;
  let loseNextReceipt = false;
  let waitedForProof = false;
  const unused = async (): Promise<never> => { throw new Error("unused fixture operation"); };
  const port: InspirationSessionPort<SharedInspirationDraft, ComponentSnapshot> = {
    claim: async () => ({ claim: "fixture-claim", document }), read: async () => document,
    release: async () => null, recover: unused, admission: unused,
    async mutate(claim, change, proof) {
      assert.equal(claim, "fixture-claim");
      if (change.kind === "save") {
        assert.equal(change.expected_result_revision, document.result_revision);
        document = { ...document, revision: document.revision + 1, result_revision: document.result_revision + 1, result: change.result };
        return document;
      }
      if (change.kind !== "draft" && change.kind !== "begin") return unused();
      if (change.kind === "begin") begins.push({ expected: change.expected_draft_revision,
        actual: document.draft_revision, ...(proof === undefined ? {} : { proof }) });
      if (change.expected_draft_revision !== document.draft_revision) throw new Error("inspiration.revision_conflict");
      if (change.kind === "begin") {
        assert.equal(proof, "fixture-projection");
        assert.equal(change.expected_result_revision, document.result_revision);
        document = { ...document, revision: document.revision + 1, result_revision: document.result_revision + 1, result: change.result };
        return document;
      }
      if (rejectNextDraft) {
        rejectNextDraft = false;
        throw new Error("fixture.write_refused");
      }
      document = { ...document, revision: document.revision + 1, draft_revision: document.draft_revision + 1, draft: ownerJson(change.draft) };
      const receipt = document;
      if (loseNextReceipt) {
        loseNextReceipt = false;
        throw new Error("fixture.reply_lost");
      }
      const pause = nextDraftReply;
      nextDraftReply = undefined;
      await pause?.wait;
      return receipt;
    },
    async submit(_claim, request, proof) {
      assert.equal(proof, "fixture-projection");
      submits.push(request);
      // Stop at the synthetic Task port; never call a provider.
      throw new Error("fixture submission is not executed");
    },
  };
  const workbench = { taskSubmit: unused, taskGet: unused, taskCancel: unused, terminalReportPull: unused, terminalReportAck: unused };
  const host: ComponentHostPorts = {
    workbench, ImagePreview: () => null, exporter: { createXlsx: unused, saveAs: unused },
    createRequestId: () => "fixture-request", selectPromptImages: unused, wait: unused,
    notify: (message) => { notices.push(message); },
  };
  type Handoff = Parameters<ComponentAuthorRuntimePort["registerProjectionHandoff"]>[0];
  let handoff!: Handoff;
  const runtime = {
    instanceId: "instance-fixture", registerProjectionHandoff: (handler: Handoff) => {
      handoff = handler;
      return () => undefined;
    },
    getStatus: async () => ({ instance: { revision: 0 } }),
    publishStatus: async (revision: number) => ({ instance: { revision: revision + 1 } }),
  } as unknown as ComponentAuthorRuntimePort;
  const durable = new DurableInspirationSession(workbench, port);
  const store = new InspirationInstanceStateStore(runtime, host, template, durable, async (run, requireCurrent) => {
    durable.setProjectionAdmission(requireCurrent);
    try { await run(); } finally {
      await durable.saveSettled(controller.getSnapshot());
      durable.setProjectionAdmission(undefined);
    }
  });
  const controller = new InspirationGeneratorController({ template, workbench: durable.workbench,
    createRequestId: host.createRequestId, durable: { beforeSubmit: durable.prepare, beforeAck: durable.consume } });
  store.attachController(controller);
  t.after(async () => {
    await act(async () => root.unmount());
    await store.dispose();
    await durable.release();
    dom.window.close();
    for (const [key, descriptor] of globals) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });
  await store.initialize();
  const requireCurrent = async () => {
    const pause = nextProjectionProof;
    nextProjectionProof = undefined;
    if (pause) { waitedForProof = true; await pause.wait; }
    return "fixture-projection";
  };
  await act(async () => root.render(<InspirationGeneratorView host={host} controller={controller}
    statePort={store} requireProjectionCurrent={requireCurrent} />));
  return {
    controller, store, begins, submits, notices, doc,
    owner: () => document,
    handoff: async () => handoff({ reason: "desktop_switch", executionDisposition: "continue", resourceDisposition: "release" }),
    refuseDraft: () => { rejectNextDraft = true; },
    loseReceipt: () => { loseNextReceipt = true; },
    name: () => [...doc.querySelectorAll("label")].find((item) => item.firstChild?.textContent?.trim() === "模板名称")?.querySelector("input")?.value,
    holdDraftReply: () => (nextDraftReply = gate()),
    holdProjectionProof: () => (nextProjectionProof = gate()),
    waitedForProof: () => waitedForProof,
    click: (text: string) => act(async () => {
      const button = [...doc.querySelectorAll("button")].find((item) => item.textContent?.trim() === text);
      assert.ok(button && !button.disabled, text);
      button.click();
    }),
    changeTemplateName: async (value: string) => {
      const task = [...doc.querySelectorAll("button")].find((item) => item.textContent?.trim() === "任务设定");
      assert.ok(task);
      await act(async () => task.click());
      await act(async () => {
      const input = [...doc.querySelectorAll("label")].find((item) => item.firstChild?.textContent?.trim() === "模板名称")?.querySelector("input");
      assert.ok(input);
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set?.call(input, value);
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
      });
    },
    selectTemplate: (id: string) => act(async () => {
      const select = doc.querySelector<HTMLSelectElement>('select[aria-label="当前模板"]');
      assert.ok(select && !select.disabled);
      select.value = id;
      assert.equal(select.value, id);
      select.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
    }),
  };
}

test("opening the built-in table keeps an edited legacy draft and frozen result; the new template is opt-in", async (t) => {
  const legacy = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
  legacy.template_id = "builtin.novel_character";
  legacy.name = "小说角色生成模板";
  legacy.row_axis = { axis_id: "culture_archetype", label: "文化原型",
    entries: [{ row_entry_id: "tidal_port", label: "潮汐港邦", description: "旧版已有定义", order: 0 }] };
  legacy.fields[0]!.label = "角色名";
  legacy.fields = legacy.fields.slice(0, 1);
  legacy.combination_pattern = "{角色名}｜{文化原型}";
  const edited = cloneTemplate(legacy);
  edited.name = "我改过的旧小说模板";
  edited.row_axis.entries[0]!.label = "自己的行条目";
  const savedCopy = { ...cloneTemplate(edited), template_id: "template_saved", built_in: false, name: "我的另存模板" };
  const view = await fixture(t, true, {
    draft: edited, extra_prompt: emptyRichDocument(), rounds_input: 5,
    template_library: [legacy, savedCopy], selected_template_id: legacy.template_id,
  });
  const original = structuredClone(view.owner());
  await view.click("表格形式展示");
  assert.match(view.doc.querySelector("table")?.textContent ?? "", /文化原型.*角色名.*自己的行条目/u);
  assert.doesNotMatch(view.doc.querySelector("table")?.textContent ?? "", /第一次出场|潮汐港邦/u);
  assert.equal(view.doc.querySelector('select[aria-label="当前模板"] option:checked')?.getAttribute("value"), legacy.template_id);
  assert.deepEqual(view.owner(), original, "opening the view and table must not write the owner document");
  assert.deepEqual(view.submits, []);

  await view.selectTemplate(DEFAULT_INSPIRATION_TEMPLATE.template_id);
  assert.equal(view.owner().draft_revision, original.draft_revision + 1);
  assert.deepEqual(view.owner().draft?.draft, DEFAULT_INSPIRATION_TEMPLATE);
  assert.deepEqual(view.owner().draft?.template_library.slice(0, 2), [legacy, savedCopy]);
  assert.deepEqual(view.owner().result, original.result);
  assert.equal(view.owner().result_revision, original.result_revision);
  assert.deepEqual(view.submits, []);
});

test("one-round generation does not consume or overwrite the saved five-round preference", async (t) => {
  const view = await fixture(t);
  await view.click("生成 1 轮");
  assert.equal(view.controller.getSnapshot().session?.target_rounds, 1);
  assert.equal(view.submits.length, 1);
  assert.equal(view.owner().draft?.rounds_input, 5);
  assert.equal(view.owner().draft_revision, 1);
  assert.deepEqual(view.notices, []);
});

test("template success and projection release wait for the exact draft, including admission", async (t) => {
  const view = await fixture(t);
  const proof = view.holdProjectionProof();
  const reply = view.holdDraftReply();
  await view.click("保存模板");
  assert.ok(view.waitedForProof());
  let released = false;
  const closing = view.handoff().then(() => { released = true; });
  try {
    await act(async () => {});
    assert.deepEqual(view.notices, []);
    assert.equal(released, false);
    await act(async () => proof.release());
    assert.equal(view.owner().draft_revision, 2);
    assert.equal(released, false);
    assert.deepEqual(view.notices, []);
  } finally {
    await act(async () => { proof.release(); reply.release(); await closing; });
  }
  assert.deepEqual(view.notices, ["模板已保存在当前组件实例中。"]);
});

test("an old receipt cannot overwrite the edit waiting behind it or release the view early", async (t) => {
  const view = await fixture(t);
  const first = view.holdDraftReply();
  await view.changeTemplateName("A");
  let released = false;
  const closing = view.handoff().then(() => { released = true; });
  const second = view.holdDraftReply();
  await view.changeTemplateName("B");
  try {
    await act(async () => first.release());
    assert.equal(view.name(), "B");
    assert.equal(released, false);
    await view.changeTemplateName("C");
  } finally {
    await act(async () => { second.release(); await closing; });
  }
  assert.equal(view.name(), "C");
  assert.equal(view.owner().draft?.draft.name, "C");
  assert.equal(view.owner().draft_revision, 4);
});

test("a rejected draft blocks handoff and never earns a success notice; retry keeps the edit", async (t) => {
  const view = await fixture(t);
  view.refuseDraft();
  await view.click("保存模板");
  assert.deepEqual(view.notices, []);
  await assert.rejects(view.handoff());
  assert.equal(view.owner().draft_revision, 1);
  await view.click("重试保存");
  await view.handoff();
  assert.equal(view.owner().draft_revision, 2);
  assert.equal(view.owner().draft?.template_library.length, 2);
});

test("conflicting projection cannot be silently rebased over or discard the local text", async (t) => {
  const view = await fixture(t);
  const proof = view.holdProjectionProof();
  await view.changeTemplateName("local");
  const remote = view.store.getViewState();
  remote.draft.name = "other view";
  await act(async () => { await view.store.updateViewState(remote, 1, Symbol(), "remote"); });
  await act(async () => proof.release());
  assert.equal(view.name(), "local");
  await assert.rejects(view.handoff());
  await view.changeTemplateName("keep this text");
  assert.equal(view.owner().draft?.draft.name, "other view");
  await view.click("放弃本地修改并重新读取");
  await view.handoff();
  assert.equal(view.name(), "other view");
  assert.equal(view.owner().draft_revision, 2);
});

test("a lost reply is reconciled by exact owner readback, without another revision", async (t) => {
  const view = await fixture(t);
  view.loseReceipt();
  await view.click("保存模板");
  await view.handoff();
  assert.equal(view.owner().draft_revision, 2);
  assert.deepEqual(view.notices, ["模板已保存在当前组件实例中。"]);
  assert.equal(view.doc.querySelector('[role="alert"]'), null);
});

test("batch generation waits for the edited draft and ignores native object key order", async (t) => {
  const view = await fixture(t);
  const reply = view.holdDraftReply();
  await view.changeTemplateName("edited before generating");
  assert.equal(view.owner().draft_revision, 2);
  await view.click("生成 5 轮");
  assert.equal(view.submits.length, 0);
  await act(async () => reply.release());
  assert.equal(view.submits.length, 1);
  assert.equal(view.controller.getSnapshot().session?.target_rounds, 5);
  assert.equal(view.controller.getSnapshot().session?.template.name, "edited before generating");
  assert.equal(view.owner().draft_revision, 2, "the results tab does not write the draft again");
  assert.deepEqual(view.notices, []);
});

test("a real revision change while projection admission awaits cannot start a stale Task", async (t) => {
  const view = await fixture(t, true);
  const proof = view.holdProjectionProof();
  const previousResult = view.owner().result;
  await view.click("生成 5 轮");
  assert.equal(view.waitedForProof(), true);
  const revised = view.store.getViewState();
  revised.draft.name = "different projection's committed template";
  await act(async () => { await view.store.updateViewState(revised, 1, Symbol(), "other-projection"); });
  assert.equal(view.owner().draft_revision, 2);
  await act(async () => proof.release());
  assert.deepEqual(view.begins, [{ expected: 1, actual: 2, proof: "fixture-projection" }]);
  assert.equal(view.owner().result_revision, 1);
  assert.deepEqual(view.owner().result, previousResult);
  assert.equal(view.submits.length, 0);
});

test("an intervening change to ordered draft content still requires review before starting", async (t) => {
  const view = await fixture(t);
  const reply = view.holdDraftReply();
  await view.changeTemplateName("edited before generating");
  await view.click("生成 5 轮");
  const saved = view.owner().draft;
  assert.ok(saved && saved.draft.row_axis.entries.length > 1);
  const different = { ...structuredClone(saved), stage: "setup" as const };
  different.draft.row_axis.entries.reverse();
  await act(async () => { await view.store.updateViewState(different, 2, Symbol(), "other-projection"); });
  await act(async () => reply.release());
  assert.deepEqual(view.begins, []);
  assert.deepEqual(view.submits, []);
  assert.deepEqual(view.notices, ["草稿已变化，请核对后再生成。"]);
});

test("a delayed receipt cannot attach another projection's revision to the original writer", async (t) => {
  const view = await fixture(t);
  const firstWriter = Symbol();
  const first = view.store.getViewState();
  first.draft.name = "first projection";
  const reply = view.holdDraftReply();
  const receipt = view.store.updateViewState(first, 1, firstWriter, "first-projection");
  assert.equal(view.owner().draft_revision, 2);
  const second = view.store.getViewState();
  second.draft.name = "second projection";
  await act(async () => { await view.store.updateViewState(second, 2, Symbol(), "second-projection"); });
  await act(async () => {
    reply.release();
    assert.equal(await receipt, 2);
  });
  first.draft.name = "first projection's queued edit";
  await act(async () => {
    await assert.rejects(Promise.resolve(view.store.updateViewState(first, 1, firstWriter, "first-projection")), /inspiration.revision_conflict/u);
  });
  assert.equal(view.owner().draft_revision, 3);
  assert.equal(view.owner().draft?.draft.name, "second projection");
  assert.equal(view.store.getDraftRevision(), 3);
});
