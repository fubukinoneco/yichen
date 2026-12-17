import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { act, createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  createSourceFile,
  forEachChild,
  isFunctionDeclaration,
  isIdentifier,
  isTryStatement,
  isVariableStatement,
  ModuleKind,
  ScriptTarget,
  transpileModule,
} from "typescript";

import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import type { AiConversationAttachment } from "../src/ai/ai-floating-state.js";
import { DESKTOP_CONVERSATION_SESSION_ID } from "../src/ai/conversation-history-scope.js";
import {
  createVisionControlPollLifecycle,
  isVisionControlSentinelRequest,
  isVisionControlSentinelSession,
  VISION_CONTROL_SENTINEL_REQUEST_PREFIX,
} from "../src/modules/vision-control/active-poll.js";
import {
  acceptVisionInputStatus,
  clearVisionInputStatus,
  readVisionInputStatus,
  updateVisionInputAuthorization,
  visionInputScope,
  visionInputStatusRevision,
} from "../src/modules/vision-control/input-authorization.js";
import {
  buildVisionControlActivePrompt,
  buildVisionControlActiveRequest,
  buildVisionControlUserPrefix,
} from "../src/modules/vision-control/prompt-contract.js";
import {
  defaultVisionControlSettings,
  loadVisionControlSettings,
  normalizeVisionControlSettings,
  saveVisionControlSettings,
  type VisionControlSettings,
  visionControlStorageKey,
} from "../src/modules/vision-control/settings.js";
import { VisionControlPage, VisionControlSidebar } from "../src/modules/vision-control/VisionControl.js";
import { beichenRuntime, type VisionInputScope, type VisionSessionResult } from "../src/platform/beichen-runtime.js";
import { VOICE_MAX_PARTS } from "../src/speech/voice-buffer.js";

class MemoryStorage implements Storage {
  readonly #values = new Map<string, string>();

  get length(): number {
    return this.#values.size;
  }

  clear(): void {
    this.#values.clear();
  }

  getItem(key: string): string | null {
    return this.#values.get(key) ?? null;
  }

  key(index: number): string | null {
    return [...this.#values.keys()][index] ?? null;
  }

  removeItem(key: string): void {
    this.#values.delete(key);
  }

  setItem(key: string, value: string): void {
    this.#values.set(key, value);
  }
}

function withMemoryStorage<T>(callback: (storage: MemoryStorage) => T): T {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const storage = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: storage,
  });
  try {
    return callback(storage);
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(globalThis, "localStorage");
    } else {
      Object.defineProperty(globalThis, "localStorage", previous);
    }
  }
}

function withMemoryStorages<T>(
  callback: (local: MemoryStorage, session: MemoryStorage) => T,
): T {
  const previousLocal = Object.getOwnPropertyDescriptor(
    globalThis,
    "localStorage",
  );
  const previousSession = Object.getOwnPropertyDescriptor(
    globalThis,
    "sessionStorage",
  );
  const local = new MemoryStorage();
  const session = new MemoryStorage();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: local,
  });
  Object.defineProperty(globalThis, "sessionStorage", {
    configurable: true,
    value: session,
  });
  try {
    return callback(local, session);
  } finally {
    restoreGlobalStorage("localStorage", previousLocal);
    restoreGlobalStorage("sessionStorage", previousSession);
  }
}

function restoreGlobalStorage(
  name: "localStorage" | "sessionStorage",
  descriptor: PropertyDescriptor | undefined,
): void {
  if (descriptor === undefined) {
    Reflect.deleteProperty(globalThis, name);
  } else {
    Object.defineProperty(globalThis, name, descriptor);
  }
}

function visionSource(fileName: string): string {
  return readFileSync(
    resolve(
      process.cwd(),
      "apps/yichen-desktop-ui/src/modules/vision-control",
      fileName,
    ),
    "utf8",
  );
}

function appControllerSource(): string {
  return readFileSync(
    resolve(
      process.cwd(),
      "apps/yichen-desktop-ui/src/app/use-app-controller.ts",
    ),
    "utf8",
  );
}

function controllerFunction(name: string) {
  const source = createSourceFile(
    "use-app-controller.ts", appControllerSource(), ScriptTarget.Latest, true,
  );
  const functions: import("typescript").FunctionDeclaration[] = [];
  const visit = (node: import("typescript").Node): void => {
    if (isFunctionDeclaration(node) && node.name?.text === name) functions.push(node);
    forEachChild(node, visit);
  };
  visit(source);
  const [fn] = functions;
  assert.ok(functions.length === 1 && fn?.body !== undefined, `Missing unique controller function: ${name}`);
  return fn.body;
}

type VisionPrivacyRuntime = {
  handleRuntimeEvent(
    event: {
      type: string;
      delivery?: { session_id: string; [key: string]: unknown };
    },
    dispatch: (action: unknown) => void,
    prepareExit: () => Promise<void>,
    openClosePrompt: () => void,
  ): void;
};

function loadVisionPrivacyRuntime(): VisionPrivacyRuntime {
  const output = transpileModule(
    `${controllerFunction("handleRuntimeEvent").parent.getText()}\nexport { handleRuntimeEvent };`,
    {
      compilerOptions: {
        module: ModuleKind.CommonJS,
        target: ScriptTarget.ES2022,
      },
    },
  ).outputText;
  const moduleExports: Record<string, unknown> = {};
  runInNewContext(output, { exports: moduleExports, isVisionControlSentinelSession });
  return moduleExports as VisionPrivacyRuntime;
}

test("vision settings keep the capture cache bounded to ten files", () => {
  const normalized = normalizeVisionControlSettings({
    cacheMaxFiles: 999,
    cacheCleanupCount: 999,
    captureObject: "window",
    captureWindowId: "window:0000000000000001",
    captureWindowTitle: "  Calculator  ",
    captureDisplayId: "window:not-a-display",
    captureDisplayTitle: "  ",
  });

  assert.equal(normalized.cacheMaxFiles, 10);
  assert.equal(normalized.cacheCleanupCount, 10);
  assert.equal(normalized.captureWindowId, "window:0000000000000001");
  assert.equal(normalized.captureWindowTitle, "Calculator");
  assert.equal(normalized.captureDisplayId, null);
  assert.equal(normalized.captureDisplayTitle, null);
  assert.equal(normalized.showCaptureInConversation, false);
  assert.equal(
    normalizeVisionControlSettings({ showCaptureInConversation: true })
      .showCaptureInConversation,
    true,
  );
  assert.equal(
    normalizeVisionControlSettings({
      showCaptureInConversation: "true" as unknown as boolean,
    }).showCaptureInConversation,
    false,
  );
});

test("persisted vision settings are normalized when they are read back", () => {
  withMemoryStorage((storage) => {
    storage.setItem(
      "yichen.vision_control.settings.v1",
      JSON.stringify({
        ...defaultVisionControlSettings,
        cacheMaxFiles: 50,
        cacheCleanupCount: 50,
        captureObject: "display",
        captureDisplayId: "display:\\\\.\\DISPLAY9",
        activePrompt:
          "【主动视觉巡检】本次请求由视觉控制模块定时触发，不是用户发言。请检查所附实时画面并自行判断是否需要处理；只有确有异常、风险或需要用户介入时才通过通知能力告知用户，否则无需生成面向用户的消息。若快照缺失请记录该事实，不要臆测画面。",
      }),
    );

    const loaded = loadVisionControlSettings();
    assert.equal(loaded.cacheMaxFiles, 10);
    assert.equal(loaded.cacheCleanupCount, 10);
    assert.equal(loaded.captureDisplayId, "display:\\\\.\\DISPLAY9");
    assert.equal(loaded.showCaptureInConversation, false);
    assert.equal(
      loaded.activePrompt,
      defaultVisionControlSettings.activePrompt,
    );
  });
});

test("runtime observation activation expires across desktop processes and must be started again", () => {
  withMemoryStorages((local) => {
    const active = {
      ...defaultVisionControlSettings,
      enabled: true,
      captureDisplayId: "display:\\\\.\\DISPLAY9",
      showCaptureInConversation: true,
      sentinelEnabled: true,
    };
    local.setItem("yichen.vision_control.settings.v1", JSON.stringify(active));

    const expired = loadVisionControlSettings();
    assert.equal(expired.enabled, false);
    assert.equal(expired.sentinelEnabled, false);
    assert.equal(expired.lastExitReason, "runtime_scope_changed");

    saveVisionControlSettings(active);
    const restarted = loadVisionControlSettings();
    assert.deepEqual(restarted, active);
  });
});

test("legacy control mode cannot carry input authorization into observation", () => {
  withMemoryStorages((local, session) => {
    const targetId = "window:0000000000000001";
    local.setItem(visionControlStorageKey, JSON.stringify({
      ...defaultVisionControlSettings,
      enabled: true,
      modeName: "full_control",
      input_authorized: true,
      captureObject: "window",
      captureWindowId: targetId,
      sentinelEnabled: true,
      showCaptureInConversation: true,
    }));
    session.setItem("yichen.vision_control.runtime_activation.v1", JSON.stringify({
      modeName: "full_control",
      captureObject: "window",
      targetId,
    }));

    const migrated = loadVisionControlSettings();
    assert.equal(migrated.enabled, false);
    assert.equal(migrated.modeName, "vision_only");
    assert.equal(migrated.captureWindowId, targetId);
    assert.equal(migrated.showCaptureInConversation, true);
    assert.equal(migrated.lastExitReason, "runtime_scope_changed");
    assert.equal(Object.hasOwn(migrated, "input_authorized"), false);

    saveVisionControlSettings({ ...migrated, enabled: true, lastExitReason: null });
    const promptSettings = { ...loadVisionControlSettings(), hasSnapshot: true };
    assert.doesNotMatch(buildVisionControlUserPrefix(promptSettings), /vision_control\.capture/u);
    assert.doesNotMatch(buildVisionControlUserPrefix(promptSettings), /pointer_click/u);
    assert.doesNotMatch(buildVisionControlActivePrompt(promptSettings), /pointer_click/u);
  });
});

const availableVisionInput: VisionSessionResult = {
  enabled: true,
  mode_name: "vision_only",
  resolution: "720p",
  target_kind: "window",
  target_id: "window:0000000000000001",
  observation_id: "observation-a",
  input_grant_supported: true,
  input_supported: false,
  input_authorized: false,
  input_active: false,
};

test("execution readiness alone does not allow a grant, including an older host", async (t) => {
  clearVisionInputStatus();
  t.after(clearVisionInputStatus);
  const set = t.mock.method(beichenRuntime, "setVisionInputAuthorized", async () => availableVisionInput);
  const unavailable = { ...availableVisionInput, input_grant_supported: false, input_supported: true };
  const scope = visionInputScope(unavailable);
  assert.ok(scope);
  acceptVisionInputStatus(visionInputStatusRevision(), unavailable);
  assert.equal(await updateVisionInputAuthorization(scope, true), "superseded");
  const legacy = { ...availableVisionInput, input_supported: true };
  delete legacy.input_grant_supported;
  acceptVisionInputStatus(visionInputStatusRevision(), legacy);
  assert.equal(visionInputScope(legacy), null);
  assert.equal(await updateVisionInputAuthorization(scope, true), "superseded");
  assert.equal(set.mock.callCount(), 0);
  assert.equal(readVisionInputStatus().session?.input_authorized, false);
  assert.equal(visionInputScope({ ...unavailable, observation_id: null }), null);
});

test("grant works without input readiness, waits for scoped confirmation and does not restart observation", async (t) => {
  clearVisionInputStatus();
  t.after(clearVisionInputStatus);
  const staleRead = visionInputStatusRevision();
  const scope = visionInputScope(availableVisionInput);
  assert.ok(scope);
  acceptVisionInputStatus(staleRead, availableVisionInput);

  let finish!: (receipt: VisionSessionResult) => void;
  const receipt = new Promise<VisionSessionResult>((resolve) => { finish = resolve; });
  const set = t.mock.method(beichenRuntime, "setVisionInputAuthorized", () => receipt);
  const apply = t.mock.method(beichenRuntime, "applyVisionSession");
  const stop = t.mock.method(beichenRuntime, "stopVisionSession");
  const grant = updateVisionInputAuthorization(scope, true);
  assert.equal(readVisionInputStatus().pending, true);
  assert.equal(readVisionInputStatus().session?.input_authorized, false);
  assert.deepEqual(set.mock.calls[0]?.arguments, [scope, true]);
  assert.equal(set.mock.callCount(), 1);

  finish({ ...availableVisionInput, input_authorized: true });
  assert.equal(await grant, "confirmed");
  acceptVisionInputStatus(staleRead, availableVisionInput);
  assert.equal(readVisionInputStatus().session?.input_authorized, true);
  assert.equal(readVisionInputStatus().session?.input_supported, false);
  assert.equal(readVisionInputStatus().session?.input_active, false);
  assert.deepEqual([apply.mock.callCount(), stop.mock.callCount()], [0, 0]);
});

test("late grant receipt cannot follow a replacement observation of the same target", async (t) => {
  clearVisionInputStatus();
  t.after(clearVisionInputStatus);
  acceptVisionInputStatus(visionInputStatusRevision(), availableVisionInput);
  const scope = visionInputScope(availableVisionInput);
  assert.ok(scope);
  let finish!: (receipt: VisionSessionResult) => void;
  const receipt = new Promise<VisionSessionResult>((resolve) => { finish = resolve; });
  t.mock.method(beichenRuntime, "setVisionInputAuthorized", () => receipt);

  const grant = updateVisionInputAuthorization(scope, true);
  clearVisionInputStatus();
  const replacement = { ...availableVisionInput, observation_id: "observation-b" };
  acceptVisionInputStatus(visionInputStatusRevision(), replacement);
  finish({ ...availableVisionInput, input_authorized: true });
  assert.equal(await grant, "superseded");
  assert.equal(readVisionInputStatus().session, replacement);
});

test("uncertain revoke reads back the native result and does not pretend permission changed", async (t) => {
  clearVisionInputStatus();
  t.after(clearVisionInputStatus);
  const authorized = { ...availableVisionInput, input_supported: true, input_authorized: true, input_active: true };
  const scope = visionInputScope(authorized);
  assert.ok(scope);
  acceptVisionInputStatus(visionInputStatusRevision(), authorized);
  const set = t.mock.method(beichenRuntime, "setVisionInputAuthorized", async () => { throw new Error("lost receipt"); });
  const read = t.mock.method(beichenRuntime, "readVisionSession", async () => { throw new Error("no readback"); });

  assert.equal(await updateVisionInputAuthorization(scope, false), "uncertain");
  assert.deepEqual(set.mock.calls[0]?.arguments, [scope, false]);
  assert.equal(read.mock.callCount(), 1);
  assert.equal(readVisionInputStatus().session?.input_authorized, true);
  assert.equal(readVisionInputStatus().uncertain, true);

  acceptVisionInputStatus(visionInputStatusRevision(), availableVisionInput);
  assert.equal(readVisionInputStatus().session?.input_authorized, false);
  assert.equal(readVisionInputStatus().uncertain, false);
});

test("desktop IPC distinguishes observation from an exact scoped grant", async (t) => {
  const scope = visionInputScope(availableVisionInput);
  assert.ok(scope);
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });
  const calls: unknown[] = [];
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (name: string, { request }: { request: { command: string; payload: unknown } }) => {
          calls.push({ name, command: request.command, payload: request.payload });
          return { ...request, outcome: { status: "succeeded", data: availableVisionInput } };
        },
      },
    },
  });

  await beichenRuntime.applyVisionSession(scope.target_kind, scope.target_id, "720p");
  await beichenRuntime.setVisionInputAuthorized(scope, true);
  assert.deepEqual(calls, [
    {
      name: "beichen_vision_session_apply", command: "beichen.vision_session_apply",
      payload: { target_kind: scope.target_kind, target_id: scope.target_id, mode_name: "vision_only", resolution: "720p" },
    },
    {
      name: "beichen_vision_session_set_input_authorized", command: "beichen.vision_session_set_input_authorized",
      payload: { ...scope, enabled: true },
    },
  ]);
});

test("both vision surfaces start with one disabled Computer Use checkbox until native status is known", () => {
  withMemoryStorages(() => {
    saveVisionControlSettings({
      ...defaultVisionControlSettings,
      enabled: true,
      captureDisplayId: "display:fixture",
    });
    const surfaces = [
      renderToStaticMarkup(createElement(VisionControlPage)),
      renderToStaticMarkup(createElement(VisionControlSidebar, { onOpenFullPage() {} })),
    ];
    for (const markup of surfaces) {
      const controls = [...markup.matchAll(/<label class="vision-control-permission">([\s\S]*?)<\/label>/gu)];
      assert.equal(controls.length, 1);
      const [control] = controls[0] ?? [];
      assert.ok(control);
      assert.match(control, /允许北辰通过 Computer Use 操作此目标/u);
      assert.match(control, /当前无法安全授权操作，仍可观察/u);
      assert.match(control, /<input[^>]*\bdisabled=""/u);
      assert.doesNotMatch(control, /<input[^>]*\schecked=""/u);
      assert.doesNotMatch(markup, /运行模式|纯视觉模式|控制模式/u);
      assert.match(markup, /主动轮询/u);
      assert.match(markup, /在对话中显示视觉截图/u);
    }
  });
});

test("the visible permission can be granted and revoked before native input is ready", async (t) => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://fixture.invalid/" });
  clearVisionInputStatus();
  const scope = visionInputScope(availableVisionInput);
  assert.ok(scope);
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({
    window: dom.window,
    document: dom.window.document,
    localStorage: dom.window.localStorage,
    sessionStorage: dom.window.sessionStorage,
    IS_REACT_ACT_ENVIRONMENT: true,
  })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  t.after(() => {
    clearVisionInputStatus();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });

  saveVisionControlSettings({
    ...defaultVisionControlSettings,
    enabled: true,
    captureObject: "window",
    captureWindowId: scope.target_id,
  });
  acceptVisionInputStatus(visionInputStatusRevision(), availableVisionInput);
  let approve!: (receipt: VisionSessionResult) => void;
  const approval = new Promise<VisionSessionResult>((resolve) => { approve = resolve; });
  const set = t.mock.method(beichenRuntime, "setVisionInputAuthorized", (_scope: VisionInputScope, enabled: boolean) =>
    enabled ? approval : Promise.resolve(availableVisionInput));
  const { createRoot } = await import("react-dom/client");
  const host = document.getElementById("root");
  assert.ok(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(createElement(VisionControlPage)));
    const permission = host.querySelector<HTMLInputElement>(".vision-control-permission input");
    assert.ok(permission);
    assert.equal(permission.disabled, false);
    assert.equal(permission.checked, false);

    await act(async () => permission.click());
    assert.deepEqual(set.mock.calls[0]?.arguments, [scope, true]);
    assert.equal(permission.checked, false);
    assert.equal(permission.disabled, true);
    await act(async () => approve({ ...availableVisionInput, input_authorized: true }));
    assert.equal(permission.checked, true);
    assert.equal(permission.disabled, false);
    assert.match(host.textContent ?? "", /此目标已批准，电脑操作尚未就绪/u);
    assert.doesNotMatch(host.textContent ?? "", /正在操作此目标/u);

    await act(async () => permission.click());
    assert.deepEqual(set.mock.calls[1]?.arguments, [scope, false]);
    assert.equal(permission.checked, false);
    assert.match(host.textContent ?? "", /未授权，电脑操作尚未就绪/u);
  } finally {
    await act(async () => root.unmount());
  }
});

test("disabled vision control contributes no dynamic prompt", () => {
  assert.equal(
    buildVisionControlUserPrefix({
      enabled: false,
      passivePrompt: "passive",
      hasSnapshot: true,
    }),
    "",
  );
  assert.equal(
    buildVisionControlActivePrompt({
      enabled: false,
      activePrompt: "active",
      hasSnapshot: true,
    }),
    "",
  );
});

test("passive and active vision prompts describe different origins", () => {
  const passive = buildVisionControlUserPrefix({
    enabled: true,
    passivePrompt: "PASSIVE_PROMPT",
    hasSnapshot: true,
  });
  const active = buildVisionControlActivePrompt({
    enabled: true,
    activePrompt: "ACTIVE_PROMPT",
    hasSnapshot: true,
  });

  assert.match(passive, /用户对话触发/u);
  assert.match(passive, /PASSIVE_PROMPT/u);
  assert.doesNotMatch(passive, /主动轮询触发/u);
  assert.match(active, /主动轮询触发/u);
  assert.match(active, /ACTIVE_PROMPT/u);
  assert.match(active, /(?:不是用户发言|没有用户发言)/u);
  assert.doesNotMatch(active, /PASSIVE_PROMPT/u);
  for (const prompt of [passive, active]) {
    assert.match(prompt, /快照已暂存.*不表示视觉转述成功/u);
    assert.match(prompt, /实际可读取的原图或成功转述/u);
    assert.doesNotMatch(prompt, /控制模式快捷工具|pointer_click/u);
  }
});

test("active turn publishes only its configured observation goal to captioning", () => {
  const settings = {
    enabled: true,
    activePrompt: "检查状态\u{1F9EA}\n注意画面异常",
    hasSnapshot: true,
  } as const;
  const { text, observationFields } = buildVisionControlActiveRequest(settings);
  const start = observationFields.find((field) => field.key === "vision_control.observation_start")?.value.value;
  const end = observationFields.find((field) => field.key === "vision_control.observation_end")?.value.value;
  assert.ok(start !== undefined && end !== undefined);
  assert.equal(Array.from(text).slice(start, end).join(""), settings.activePrompt);
  assert.match(text, /本次没有用户发言/u);
  assert.doesNotMatch(text, /yichen\.vision_control\.pointer_click/u);
  assert.deepEqual(buildVisionControlActiveRequest({ ...settings, hasSnapshot: false }).observationFields, []);
  const poll = controllerFunction("runVisionControlActivePoll").getText();
  assert.match(poll, /buildVisionControlActiveRequest\(/u);
  assert.match(poll, /\.\.\.prompt\.observationFields/u);
  assert.match(poll, /beichenRuntime\.sendVisionControlPoll\(\s*requestId,\s*observationId,\s*snapshot,/u);
});

test("legacy control mode can never advertise input permission in either vision prompt", () => {
  const legacySettings = {
    enabled: true,
    modeName: "full_control",
    passivePrompt: "PASSIVE_PROMPT",
    activePrompt: "ACTIVE_PROMPT",
    hasSnapshot: true,
  };
  for (const prompt of [
    buildVisionControlUserPrefix(legacySettings),
    buildVisionControlActivePrompt(legacySettings),
  ]) {
    assert.doesNotMatch(prompt, /yichen\.(vision_control|computer_use)\./u);
    assert.doesNotMatch(prompt, /已授权|键鼠|无需逐次确认/u);
  }
});

test("target picker reads live displays and windows, validates, and stores id plus label", () => {
  const source = readFileSync(
    resolve(
      process.cwd(),
      "apps/yichen-desktop-ui/src/modules/vision-control/VisionControl.tsx",
    ),
    "utf8",
  );

  assert.match(source, /beichenRuntime\.listVisionControlTargets\(\)/u);
  assert.match(
    source,
    /beichenRuntime\.validateVisionControlTarget\(\s*captureObject,\s*selectedTargetId,?\s*\)/su,
  );
  assert.match(source, /catalog\?\.displays\.map/u);
  assert.match(source, /catalog\?\.windows\.map/u);
  assert.match(source, /captureDisplayId:.*captureDisplayId/su);
  assert.match(source, /captureWindowId:.*captureWindowId/su);
  assert.match(source, /captureDisplayTitle:.*selectedDisplay\?\.label/su);
  assert.match(source, /captureWindowTitle:.*selectedWindow\?\.label/su);
  assert.doesNotMatch(
    source,
    /display:primary|currentActiveWindow|默认显示器/u,
  );
  assert.equal(
    (source.match(/<VisionCaptureTargetDialog\b/gu) ?? []).length,
    2,
  );
  assert.match(source, /dialogOpen \? \(\s*<VisionCaptureTargetDialog/su);
  assert.match(
    source,
    /configurationOpen \? \(\s*<VisionCaptureTargetDialog/su,
  );
  assert.doesNotMatch(source, /VisionControlMode|vision-mode|modeName|控制模式/u);
  assert.match(
    source,
    /useState<\s*"display"\s*\|\s*"window"\s*\|\s*null\s*>\(\s*null\s*\)/su,
  );
  assert.match(
    source,
    /disabled=\{\s*captureObject === null\s*\|\|\s*selectedTargetId === null/su,
  );
  assert.doesNotMatch(source, /checked=\{editing\.enabled\}/u);
});

test("sentinel performs active polling and disables the module when its target disappears", () => {
  const source = visionSource("sentinel.ts");

  assert.match(
    source,
    /onActivePollRef\s*\.current\(\s*current,\s*targetId,\s*observationId\s*\)/su,
  );
  assert.match(source, /disableVisionControlForUnavailableTarget\(\)/u);
  assert.match(source, /disableVisionControlForRuntimeScopeChange\(\)/u);
  assert.match(source, /readVisionSession\(\)/u);
  assert.match(source, /session\.mode_name !== settings\.modeName/u);
  assert.match(source, /validateVisionControlTarget\(/u);
  assert.doesNotMatch(source, /cacheVisionControlCapture\(/u);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((accept, fail) => { resolve = accept; reject = fail; });
  return { promise, resolve, reject };
}

const pollUpdate = (requestId: string, kind: BeichenConversationUpdate["kind"]): BeichenConversationUpdate => ({
  request_id: requestId, kind, sidecar_sequence: null, text: null, code: null, attachment: null, progress: null,
});

function pollSnapshot(id: string): AiConversationAttachment {
  return {
    attachmentId: id, transferId: id, displayName: "synthetic.png", mediaKind: "image",
    mimeType: "image/png", sizeBytes: 24, temporary: true, capabilities: [],
  };
}

const pollSessionId = (requestId: string) => `vision-control-sentinel-0123456789abcdef-${requestId}`;
const pollUnavailable = { code: "beichen.vision_control_target_unavailable" };
const settlePoll = () => new Promise<void>((resolve) => setImmediate(resolve));

function startVisionPollFixture() {
  let settings: VisionControlSettings = {
    ...defaultVisionControlSettings,
    enabled: true,
    captureDisplayId: "display:old",
    sentinelEnabled: true,
    sentinelIntervalSeconds: 5,
  };
  let nativeTarget: string | null = settings.captureDisplayId;
  let observationNumber = 1;
  const observation = () => `observation-${observationNumber}`;
  const sessionStatus = (): VisionSessionResult => ({
    enabled: nativeTarget !== null, mode_name: settings.modeName, resolution: settings.conversationResolution,
    target_kind: settings.captureObject, target_id: nativeTarget, observation_id: observation(),
  });
  const timers = new Map<number, { run: () => void; interval: number }>();
  type CaptureBinding = { observationId: string; requestId: string };
  const captures: Array<{ targetId: string; binding: CaptureBinding } & ReturnType<typeof deferred<AiConversationAttachment>>> = [];
  type SendResult = Awaited<ReturnType<typeof beichenRuntime.sendVisionControlPoll>>;
  type ReadResult = Awaited<ReturnType<typeof beichenRuntime.readVisionControlPollAdmission>>;
  const sends: Array<{
    requestId: string; observationId: string; snapshot: AiConversationAttachment;
    contextText: string; activity: Parameters<typeof beichenRuntime.sendVisionControlPoll>[3];
  } & ReturnType<typeof deferred<SendResult>>> = [];
  const lookups: string[] = [];
  const readReceipts = new Map<string, ReadResult>();
  const cancellations: string[] = [];
  const stops: string[] = [];
  const discards: string[] = [];
  const notifications: string[] = [];
  let nextTimer = 0;
  let nextRequest = 0;
  const pollGeneration = { current: 0 };
  let cleanup: (() => void) | undefined;
  const window = Object.assign(new EventTarget(), {
    setInterval(run: () => void, interval: number) {
      timers.set(++nextTimer, { run, interval });
      return nextTimer;
    },
    clearInterval(id: number) {
      timers.delete(id);
    },
  });
  const notify = (notification: { message: string }) => { notifications.push(notification.message); };
  const runtime = {
    validateVisionControlTarget: async () => undefined,
    readVisionSession: async () => sessionStatus(),
    stopVisionSession: async (id: string) => {
      stops.push(id);
      if (id === observation()) nativeTarget = null;
      return sessionStatus();
    },
    stageScreenCapture: (_resolution: string, _kind: string, targetId: string, binding: CaptureBinding) => {
      const capture = deferred<AiConversationAttachment>();
      captures.push({ targetId, binding, ...capture });
      return capture.promise;
    },
    sendVisionControlPoll: (
      requestId: string,
      observationId: string,
      snapshot: AiConversationAttachment,
      activity: Parameters<typeof beichenRuntime.sendVisionControlPoll>[3],
      contextText: string,
    ) => {
      const send = deferred<SendResult>();
      sends.push({ requestId, observationId, snapshot, activity, contextText, ...send });
      return send.promise;
    },
  };
  const poll = createVisionControlPollLifecycle({
    readAdmission: async (requestId) => {
      lookups.push(requestId);
      return readReceipts.get(requestId) ?? { status: "unknown", request_id: requestId };
    },
    cancel: async (requestId) => {
      cancellations.push(requestId);
      return { accepted: cancellations.filter((id) => id === requestId).length > 1 };
    },
    discard: async (attachmentId) => { discards.push(attachmentId); },
    notify,
  });
  const invalidate = () => {
    pollGeneration.current += 1;
    poll.invalidate();
  };
  window.addEventListener("vision-control:changed", invalidate);
  const moduleExports = {} as {
    useVisionControlSentinel(ready: boolean, onPoll: (current: VisionControlSettings, targetId: string, observationId: string) => void): void;
    stopUnavailableVisionObservation(observationId: string, isCurrent: () => boolean): Promise<void>;
  };
  const disable = () => {
    settings = { ...settings, enabled: false, sentinelEnabled: false };
    window.dispatchEvent(new Event("vision-control:changed"));
    return true;
  };
  const dependencies = new Map<string, unknown>([
    ["react", {
      useEffect: (effect: () => () => void) => { cleanup = effect(); },
      useRef: (current: unknown) => ({ current }),
    }],
    ["../../notifications/notification-center.js", { publishNotification: notify }],
    ["../../platform/beichen-runtime.js", {
      stableBeichenErrorCode: (error: unknown, fallback: string) => error === pollUnavailable ? pollUnavailable.code : fallback,
      beichenRuntime: runtime,
    }],
    ["./input-authorization.js", {
      acceptVisionInputStatus: () => undefined,
      clearVisionInputStatus: () => undefined,
      visionInputStatusRevision: () => 0,
    }],
    ["./settings.js", {
      loadVisionControlSettings: () => settings,
      disableVisionControlForUnavailableTarget: disable,
      disableVisionControlForLostControlSession: disable,
      visionControlStorageKey,
    }],
  ]);
  const source = transpileModule(visionSource("sentinel.ts"), {
    compilerOptions: { module: ModuleKind.CommonJS, target: ScriptTarget.ES2022 },
  }).outputText;
  runInNewContext(source, {
    exports: moduleExports,
    window,
    require: (name: string) => {
      assert.ok(dependencies.has(name), `unexpected fixture dependency: ${name}`);
      return dependencies.get(name);
    },
  });
  const state = {
    events: { status: "ready" },
    auth: { status: "ready", value: { person_id: "local-person" } },
    privateSystems: {
      status: "ready",
      value: {
        mode: { capability_policy: { personal_beichen: true } },
        workspacePage: { kind: "local_personal", workspace_id: "local-workspace", display_name: "Local" },
      },
    },
  };
  const controller = transpileModule(
    `${controllerFunction("runVisionControlActivePoll").parent.getText()}\nrunVisionControlActivePoll;`,
    { compilerOptions: { module: ModuleKind.None, target: ScriptTarget.ES2022 } },
  ).outputText;
  const run = runInNewContext(controller, {
    latestState: { current: state },
    aiSubmissionInFlight: { current: new Set() },
    isAuthenticated: () => true,
    beichenConversationModeFor: () => "normal",
    loadVisionControlSettings: () => settings,
    defaultVisionControlSettings,
    buildVisionControlActiveRequest,
    buildActivityContextEnvelope: () => ({ projection: { fields: [] } }),
    visionControlPollGeneration: pollGeneration,
    visionControlPoll: poll,
    VISION_CONTROL_SENTINEL_REQUEST_PREFIX,
    conversationRandomHex: () => String(++nextRequest).padStart(16, "0"),
    stopUnavailableVisionObservation: moduleExports.stopUnavailableVisionObservation,
    beichenRuntime: runtime,
  }) as Parameters<typeof moduleExports.useVisionControlSentinel>[1];
  moduleExports.useVisionControlSentinel(true, run);
  const tick = () => {
    const pollTimer = [...timers.values()].find(({ interval }) => interval === 5_000);
    pollTimer?.run();
  };
  function switchNativeTarget(target: string | null) {
    nativeTarget = target;
    observationNumber += 1;
  }
  function switchSettings(target: string | null, activePrompt = settings.activePrompt) {
    settings = { ...settings, captureDisplayId: target, enabled: target !== null, sentinelEnabled: target !== null, activePrompt };
    window.dispatchEvent(new Event("vision-control:changed"));
  }
  const terminal = (requestId: string, kind: BeichenConversationUpdate["kind"] = "cancelled", sessionId = pollSessionId(requestId)) => poll.acceptTerminalDelivery({
    delivery_id: requestId, session_id: sessionId, user_text: "", attachments: [],
    updates: [pollUpdate(requestId, kind)], created_at_unix_ms: 0,
  });
  return { settings: () => settings, captures, sends, lookups, readReceipts, cancellations, stops, discards, notifications, poll,
    tick, switchNativeTarget, switchSettings, terminal, dispose: () => { cleanup?.(); poll.invalidate(); } };
}

test("real active poll discards stale staging and definite rejects, and cannot stop a replacement observation", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000 });
  const fixture = startVisionPollFixture();
  try {
    await settlePoll();
    fixture.tick();
    fixture.tick();
    const [old] = fixture.captures;
    assert.ok(old);
    fixture.switchNativeTarget("display:new");
    fixture.switchSettings("display:new");
    await settlePoll();
    fixture.tick();
    assert.equal(fixture.captures.length, 1);
    old.resolve(pollSnapshot("old"));
    await settlePoll();
    assert.deepEqual(fixture.discards, ["old"]);
    assert.equal(fixture.sends.length, 0);

    fixture.tick();
    const current = fixture.captures[1];
    assert.ok(current);
    assert.equal(current.targetId, "display:new");
    fixture.switchNativeTarget("display:replacement");
    current.reject(pollUnavailable);
    await settlePoll();
    assert.deepEqual(fixture.stops, ["observation-2"], "only the failed native observation may be stopped");
    assert.equal(fixture.settings().enabled, true, "the scoped stop found a replacement and did not disable it");
    assert.equal(fixture.notifications.length, 0);

    fixture.switchSettings("display:replacement", "  ");
    await settlePoll();
    for (const id of ["definite", "reconciled"]) {
      fixture.tick();
      const capture = fixture.captures.at(-1);
      assert.ok(capture);
      capture.resolve(pollSnapshot(id));
      await settlePoll();
      const operation = fixture.sends.at(-1);
      assert.ok(operation);
      assert.equal(operation.observationId, "observation-3");
      assert.equal(capture.binding.observationId, operation.observationId);
      assert.equal(capture.binding.requestId, operation.requestId);
      assert.equal(operation.snapshot.attachmentId, id);
      assert.match(operation.contextText, /本次没有用户发言/u);
      assert.ok(operation.contextText.includes(defaultVisionControlSettings.activePrompt));
      assert.equal(operation.activity.projection.fields.length, 2);
      const rejected = { status: "rejected", request_id: operation.requestId, code: "beichen.conversation_busy" } as const;
      if (id === "definite") operation.resolve(rejected);
      else {
        fixture.readReceipts.set(operation.requestId, rejected);
        operation.reject(new Error("lost response"));
      }
      await settlePoll();
    }
    assert.deepEqual(fixture.discards, ["old", "definite", "reconciled"]);
    assert.equal(fixture.lookups.length, 1, "authoritative readback only after response loss");
    assert.equal(fixture.notifications.length, 1, "repeated failures do not flood notifications");
    fixture.tick();
    assert.equal(fixture.captures.length, 5, "a certain rejection releases the slot for the next configured tick");
  } finally {
    fixture.dispose();
  }
});

test("real active poll holds unknown/late sends across stop and timeout until exact terminal evidence", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000 });
  const fixture = startVisionPollFixture();
  try {
    await settlePoll();
    fixture.tick();
    fixture.captures[0]?.resolve(pollSnapshot("dispatching"));
    await settlePoll();
    const first = fixture.sends[0];
    assert.ok(first);
    fixture.switchNativeTarget(null);
    fixture.switchSettings(null);
    await settlePoll();
    assert.deepEqual(fixture.cancellations, [first.requestId]);
    fixture.switchNativeTarget("display:next");
    fixture.switchSettings("display:next");
    await settlePoll();
    t.mock.timers.tick(10 * 60_000);
    fixture.tick();
    await settlePoll();
    assert.equal(fixture.captures.length, 1, "a timeout is not terminal evidence");
    assert.match(fixture.notifications[0] ?? "", /尚未确认结束.*暂不发起/u);
    first.resolve({ status: "accepted", request_id: first.requestId, session_id: pollSessionId(first.requestId) });
    await settlePoll();
    assert.deepEqual(fixture.cancellations, [first.requestId, first.requestId], "retry exact cancellation after admission races an earlier miss");
    fixture.poll.acceptOutbound({ session_id: pollSessionId(first.requestId), delivery_id: "late", text: "stale alert" });
    assert.equal(fixture.notifications.length, 1, "invalidated requests cannot publish model alerts");
    fixture.terminal(first.requestId);

    fixture.tick();
    fixture.captures[1]?.resolve(pollSnapshot("unknown"));
    await settlePoll();
    const second = fixture.sends[1];
    assert.ok(second);
    second.reject(new Error("lost response"));
    await settlePoll();
    fixture.terminal(first.requestId, "failed");
    fixture.poll.acceptUpdate(pollUpdate("vision-poll-foreign", "completed"));
    fixture.terminal(second.requestId, "completed", `vision-control-sentinel-legacy-${second.requestId}`);
    fixture.tick();
    assert.equal(fixture.captures.length, 2);
    assert.equal(fixture.discards.length, 0, "never discard from a send that may have reached the worker");
    assert.equal(fixture.lookups.filter((id) => id === second.requestId).length, 1);
    assert.match(fixture.notifications[1] ?? "", /未能确认.*暂不发起/u);
    fixture.terminal(second.requestId, "completed");

    fixture.tick();
    fixture.captures[2]?.resolve(pollSnapshot("terminal-before-ack"));
    await settlePoll();
    const third = fixture.sends[2];
    assert.ok(third);
    fixture.poll.acceptOutbound({ session_id: pollSessionId(third.requestId), delivery_id: "early", text: "current alert" });
    assert.equal(fixture.notifications.length, 2, "prefix alone is not authority to show an alert");
    fixture.terminal(third.requestId, "completed");
    assert.equal(fixture.notifications.at(-1), "current alert", "exact terminal delivery resolves an early alert before the send reply");

    fixture.tick();
    const fourth = fixture.captures[3];
    assert.ok(fourth);
    third.resolve({ status: "accepted", request_id: third.requestId, session_id: pollSessionId(third.requestId) });
    await settlePoll();
    fixture.tick();
    assert.equal(fixture.captures.length, 4, "an old reply cannot release a newer capture slot");
    assert.equal(fixture.discards.length, 0);
    fourth.reject(new Error("capture failed"));
    await settlePoll();
  } finally {
    fixture.dispose();
  }
});

test("passive vision clears the context without closing a newer target", () => {
  const source = createSourceFile("controller.ts", appControllerSource(), ScriptTarget.Latest, true);
  let captureCatch: string | undefined;
  const visit = (node: import("typescript").Node): void => {
    if (isTryStatement(node) && node.catchClause) {
      const first = node.tryBlock.statements[0];
      if (first && isVariableStatement(first) && first.declarationList.declarations.some(declaration =>
        isIdentifier(declaration.name) && declaration.name.text === "snapshotAttachment" &&
        declaration.initializer?.getText(source).startsWith("await beichenRuntime.stageScreenCapture("))) {
        assert.equal(captureCatch, undefined);
        captureCatch = node.catchClause.block.getText(source);
      }
    }
    forEachChild(node, visit);
  };
  visit(source);
  assert.ok(captureCatch, "the original passive capture catch must be exercised");
  const unavailable = "beichen.vision_control_target_unavailable";
  for (const [code, currentGeneration, expectedText, expectedExits] of [
    [unavailable, 2, "", 0],
    [unavailable, 1, "", 1],
    ["beichen.capture_failed", 1, "context without attachment", 0],
  ] as const) {
    let exits = 0;
    const context = {
      error: { code },
      visionGeneration: 1,
      visionControlPollGeneration: { current: currentGeneration },
      contextText: "context without attachment",
      stableBeichenErrorCode: (error: { code: string }) => error.code,
      exitVisionControlForUnavailableTarget: () => { exits += 1; },
    };
    runInNewContext(captureCatch, context);
    assert.equal(context.contextText, expectedText);
    assert.equal(exits, expectedExits);
  }
});

test("manual observation without a snapshot does not advertise model tools", () => {
  const prompt = buildVisionControlUserPrefix({
    enabled: true,
    passivePrompt: defaultVisionControlSettings.passivePrompt,
    hasSnapshot: false,
  });
  assert.match(prompt, /本次未附带视觉快照/u);
  assert.doesNotMatch(prompt, /yichen\.(vision_control|computer_use)\./u);
  assert.doesNotMatch(prompt, /已自动附带|pointer_click|text_input|screen_capture/u);
});

test("legacy passive default is migrated without rewriting custom instructions", () => {
  const oldDefault = "【视觉上下文】当前对话已自动附带你当前屏幕的视觉快照。请以当前视觉内容为准，结合用户文字回答问题；若快照缺失请明确指出。";
  assert.equal(normalizeVisionControlSettings({ passivePrompt: oldDefault }).passivePrompt,
    defaultVisionControlSettings.passivePrompt);
  assert.equal(normalizeVisionControlSettings({ passivePrompt: "custom" }).passivePrompt, "custom");
});

test("passive vision gate is independent of the current-page checkbox", () => {
  const body = controllerFunction("submitAiMessage");
  const expression = body.statements
    .filter(isVariableStatement)
    .flatMap((statement) => [...statement.declarationList.declarations])
    .find((declaration) => isIdentifier(declaration.name) && declaration.name.text === "visionEnabled")
    ?.initializer?.getText();
  assert.ok(expression);
  for (const includeCurrentPageInfo of [false, true]) {
    for (const [intent, enabled, pendingInteraction, speechInput, length, expected] of [
      ["conversation", true, null, false, 0, true],
      ["conversation", false, null, false, 0, false],
      ["conversation", true, {}, false, 0, false],
      ["planning_analysis", true, null, false, 0, false],
      ["conversation", true, null, true, VOICE_MAX_PARTS - 1, true],
      ["conversation", true, null, true, VOICE_MAX_PARTS, false],
      ["conversation", true, null, false, VOICE_MAX_PARTS, true],
    ] as const) {
      const actual = runInNewContext(expression, {
        includeCurrentPageInfo, intent, visionSettings: { enabled },
        pendingInteraction, speechInput, attachments: new Array(length), VOICE_MAX_PARTS,
      });
      assert.equal(actual, expected);
    }
  }
});

test("conversation send claims its session while visual capture is pending", async () => {
  const output = transpileModule(
    `${controllerFunction("submitAiMessage").parent.getText()}\n${controllerFunction("sendAiMessage").parent.getText()}\nsendAiMessage;`,
    { compilerOptions: { module: ModuleKind.None, target: ScriptTarget.ES2022 } },
  ).outputText;
  const personId = "local-person";
  const workspaceId = "local-workspace";
  const state = {
    privateSystems: {
      status: "ready",
      value: {
        mode: { capability_policy: { personal_beichen: true } },
        workspacePage: { kind: "local_personal", workspace_id: workspaceId },
      },
    },
    auth: { status: "ready", value: { person_id: personId } },
    aiFloating: { activeSessionId: "session-a", pendingInteraction: null },
  };
  const claims = new Set<string>();
  const visionSettings = {
    ...defaultVisionControlSettings, enabled: true, captureDisplayId: "display-a",
  };
  let finishCapture!: (value: { attachmentId: string }) => void;
  const capture = new Promise<{ attachmentId: string }>((resolve) => {
    finishCapture = resolve;
  });
  let captures = 0;
  const sent: string[] = [];
  const passthrough = (value: unknown) => value;
  const send = runInNewContext(output, {
    state, latestState: { current: state }, authenticatedStatus: state.auth.value,
    activeAiHistoryScope: { current: personId }, activeAiHistoryWorkspaceId: { current: workspaceId },
    aiSubmissionInFlight: { current: claims }, projectionGeneration: 1, projectionGenerationRef: { current: 1 },
    visionControlPollGeneration: { current: 1 }, loadVisionControlSettings: () => visionSettings,
    beichenConversationModeFor: () => "normal", isAuthenticated: () => true,
    prepareAiConversationActivityContext: passthrough, buildVisionControlUserPrefix, VOICE_MAX_PARTS,
    withAiAvatarControlContext: passthrough, gateAiAvatarSettingsByRuntime: () => null,
    loadAiAvatarSettings: () => null, conversationRandomHex: () => "fixture",
    dispatch: () => {}, stableBeichenErrorCode: () => "beichen.request_failed",
    beichenRuntime: {
      stageScreenCapture: () => { captures += 1; return capture; },
      send: async (requestId: string, sessionId: string) => {
        sent.push(sessionId);
        return { request_id: requestId };
      },
    },
  }) as (text: string, attachments: [], context: object) => Promise<boolean>;
  const first = send("first", [], {});
  const duplicate = send("same session", [], {});
  const capturesInFirstSession = captures;
  state.aiFloating.activeSessionId = "session-b";
  const other = send("other session", [], {});
  const capturesWhilePending = captures;
  const pendingClaims = [...claims];
  finishCapture({ attachmentId: "snapshot" });
  assert.deepEqual(await Promise.all([first, duplicate, other]), [true, false, true]);
  assert.equal(capturesInFirstSession, 1);
  assert.equal(capturesWhilePending, 2);
  assert.deepEqual(pendingClaims, [
    JSON.stringify([personId, workspaceId, "session-a"]),
    JSON.stringify([personId, workspaceId, "session-b"]),
  ]);
  assert.deepEqual(sent, ["session-a", "session-b"]);
  assert.equal(claims.size, 0);
});

test("private vision sessions are excluded from visible conversation state", () => {
  const runtime = loadVisionPrivacyRuntime();
  const privateSession = "vision-control-sentinel-person-vision-poll-1234";
  assert.equal(isVisionControlSentinelSession(privateSession), true);
  assert.equal(
    isVisionControlSentinelSession(`ordinary-${privateSession}`),
    false,
  );
  assert.equal(
    isVisionControlSentinelRequest("vision-poll-1234"),
    true,
  );
  assert.equal(
    isVisionControlSentinelRequest("ordinary-vision-poll-1234"),
    false,
  );

  const actions: unknown[] = [];
  const dispatch = (action: unknown) => actions.push(action);
  const prepareExit = async () => undefined;
  const openClosePrompt = () => undefined;
  runtime.handleRuntimeEvent(
    {
      type: "beichen.conversation_terminal_delivery",
      delivery: { session_id: privateSession, delivery_id: "private-delivery" },
    },
    dispatch,
    prepareExit,
    openClosePrompt,
  );
  assert.deepEqual(actions, []);

  const visibleDelivery = {
    session_id: DESKTOP_CONVERSATION_SESSION_ID,
    delivery_id: "visible-delivery",
  };
  runtime.handleRuntimeEvent(
    {
      type: "beichen.conversation_terminal_delivery",
      delivery: visibleDelivery,
    },
    dispatch,
    prepareExit,
    openClosePrompt,
  );
  assert.equal(actions.length, 1);
  const [visibleAction] = actions as Array<{
    type: string;
    action: { type: string; delivery: unknown };
  }>;
  assert.equal(visibleAction?.type, "desktop.ai");
  assert.equal(visibleAction?.action.type, "ai.terminal_delivery_received");
  assert.equal(visibleAction?.action.delivery, visibleDelivery);
});

test("passive vision sends prompt and hidden capture only as model context by default", () => {
  const source = appControllerSource();
  const sendStart = source.indexOf("async function sendAiMessage");
  assert.ok(sendStart >= 0);
  const sendSource = source.slice(sendStart);

  assert.match(sendSource, /let visibleAttachments[^=]*=\s*attachments/su);
  assert.match(sendSource, /let contextAttachments:[^=]*= \[\];/u);
  assert.match(
    sendSource,
    /if \(visionSettings\.showCaptureInConversation\) \{\s*visibleAttachments = \[snapshotAttachment, \.\.\.visibleAttachments\];\s*\} else \{\s*contextAttachments = \[snapshotAttachment\];/su,
  );
  assert.match(
    sendSource,
    /type: "ai\.request_started",[\s\S]*?text,[\s\S]*?attachments: visibleAttachments/u,
  );
  assert.match(
    sendSource,
    /const wireAttachments = richMediaEnabled \? visibleAttachments : \[\];[\s\S]*?const wireModelContext = richMediaEnabled[\s\S]*?\{ text: contextText, attachments: contextAttachments \}[\s\S]*?beichenRuntime\.send\([\s\S]*?requestId,[\s\S]*?sessionId,[\s\S]*?text,[\s\S]*?wireAttachments,[\s\S]*?wireActivityContext,[\s\S]*?wireSpeech,[\s\S]*?wireModelContext/u,
  );
  assert.doesNotMatch(sendSource, /effectiveText|modulePrefix/u);

  const runtime = readFileSync(
    resolve(
      process.cwd(),
      "apps/yichen-desktop-ui/src/platform/beichen-runtime.ts",
    ),
    "utf8",
  );
  assert.match(runtime, /context_text: modelContext\.text \?\? ""/u);
  assert.match(runtime, /context_attachments:/u);

  const settingsView = visionSource("VisionControl.tsx");
  assert.match(settingsView, /在对话中显示视觉截图/u);
  assert.match(settingsView, /checked=\{editing\.showCaptureInConversation\}/u);
});
