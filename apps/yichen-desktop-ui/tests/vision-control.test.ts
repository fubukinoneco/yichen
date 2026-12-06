import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { runInNewContext } from "node:vm";
import {
  createSourceFile,
  forEachChild,
  isFunctionDeclaration,
  isIdentifier,
  isTryStatement,
  isVariableStatement,
  ModuleKind,
  ScriptKind,
  ScriptTarget,
  transpileModule,
} from "typescript";

import { DESKTOP_CONVERSATION_SESSION_ID } from "../src/ai/conversation-history-scope.js";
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
} from "../src/modules/vision-control/settings.js";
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
  isVisionControlSentinelRequest(requestId: string): boolean;
  isVisionControlSentinelSession(sessionId: string): boolean;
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
  const source = appControllerSource();
  const sourceFile = createSourceFile(
    "use-app-controller.ts",
    source,
    ScriptTarget.Latest,
    true,
    ScriptKind.TS,
  );
  const required = new Set([
    "VISION_CONTROL_SENTINEL_SESSION_PREFIX",
    "VISION_CONTROL_SENTINEL_REQUEST_PREFIX",
    "isVisionControlSentinelSession",
    "isVisionControlSentinelRequest",
    "handleRuntimeEvent",
  ]);
  const found = new Set<string>();
  const declarations: string[] = [];

  for (const statement of sourceFile.statements) {
    if (isFunctionDeclaration(statement) && statement.name !== undefined) {
      const name = statement.name.text;
      if (required.has(name)) {
        found.add(name);
        declarations.push(statement.getText(sourceFile));
      }
      continue;
    }
    if (!isVariableStatement(statement)) continue;
    const names = statement.declarationList.declarations
      .map((declaration) => declaration.name)
      .filter(isIdentifier)
      .map((identifier) => identifier.text);
    if (!names.some((name) => required.has(name))) continue;
    for (const name of names) {
      if (required.has(name)) found.add(name);
    }
    declarations.push(statement.getText(sourceFile));
  }

  assert.deepEqual(found, required);
  const output = transpileModule(
    `${declarations.join("\n")}\nexport { ${[...required].join(", ")} };`,
    {
      compilerOptions: {
        module: ModuleKind.CommonJS,
        target: ScriptTarget.ES2022,
      },
    },
  ).outputText;
  const moduleExports: Record<string, unknown> = {};
  runInNewContext(output, { exports: moduleExports });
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

test("runtime activation expires across desktop processes and must be started again", () => {
  withMemoryStorages((local) => {
    const active = {
      ...defaultVisionControlSettings,
      enabled: true,
      modeName: "full_control" as const,
      captureDisplayId: "display:\\\\.\\DISPLAY9",
    };
    local.setItem("yichen.vision_control.settings.v1", JSON.stringify(active));

    const expired = loadVisionControlSettings();
    assert.equal(expired.enabled, false);
    assert.equal(expired.sentinelEnabled, false);
    assert.equal(expired.lastExitReason, "runtime_scope_changed");

    saveVisionControlSettings(active);
    const restarted = loadVisionControlSettings();
    assert.equal(restarted.enabled, true);
    assert.equal(restarted.modeName, "full_control");
  });
});

test("disabled vision control contributes no dynamic prompt", () => {
  assert.equal(
    buildVisionControlUserPrefix({
      enabled: false,
      modeName: "full_control",
      passivePrompt: "passive",
      hasSnapshot: true,
    }),
    "",
  );
  assert.equal(
    buildVisionControlActivePrompt({
      enabled: false,
      modeName: "full_control",
      activePrompt: "active",
      hasSnapshot: true,
    }),
    "",
  );
});

test("passive and active vision prompts describe different origins", () => {
  const passive = buildVisionControlUserPrefix({
    enabled: true,
    modeName: "vision_only",
    passivePrompt: "PASSIVE_PROMPT",
    hasSnapshot: true,
  });
  const active = buildVisionControlActivePrompt({
    enabled: true,
    modeName: "vision_only",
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
    modeName: "full_control",
    activePrompt: "检查状态\u{1F9EA}\n注意画面异常",
    hasSnapshot: true,
  } as const;
  const { text, observationFields } = buildVisionControlActiveRequest(settings);
  const start = observationFields.find((field) => field.key === "vision_control.observation_start")?.value.value;
  const end = observationFields.find((field) => field.key === "vision_control.observation_end")?.value.value;
  assert.ok(start !== undefined && end !== undefined);
  assert.equal(Array.from(text).slice(start, end).join(""), settings.activePrompt);
  assert.match(text, /本次没有用户发言/u);
  assert.match(text, /yichen\.vision_control\.pointer_click/u);
  assert.deepEqual(buildVisionControlActiveRequest({ ...settings, hasSnapshot: false }).observationFields, []);
  const poll = controllerFunction("runVisionControlActivePoll").getText();
  assert.match(poll, /buildVisionControlActiveRequest\(/u);
  assert.match(poll, /\.\.\.prompt\.observationFields/u);
  assert.match(poll, /beichenRuntime\.send\(\s*requestId,\s*sessionId,\s*"",\s*\[\]/u);
});

test("full control prompt publishes selected-target capture and five input tools", () => {
  const prompt = buildVisionControlUserPrefix({
    enabled: true,
    modeName: "full_control",
    passivePrompt: "PASSIVE_PROMPT",
    hasSnapshot: true,
  });
  const shortcuts = [
    "capture",
    "pointer_move",
    "pointer_click",
    "scroll",
    "text_input",
    "hotkey",
  ];

  assert.match(prompt, /控制模式快捷工具/u);
  for (const shortcut of shortcuts) {
    assert.match(prompt, new RegExp(`yichen\\.vision_control\\.${shortcut}`));
  }
  assert.equal((prompt.match(/yichen\.vision_control\./gu) ?? []).length, 6);
  assert.match(prompt, /每次操作开始.*置于前台一次/u);
  assert.match(prompt, /可能打断其他窗口操作/u);
  assert.match(prompt, /Windows 拒绝时停止/u);
  assert.match(prompt, /无需逐次确认/u);
  assert.match(prompt, /不要求重开模块/u);
  assert.match(prompt, /partially_executed/u);
  assert.match(prompt, /不得整次重试/u);
  assert.match(prompt, /不另选窗口或区域/u);
  assert.doesNotMatch(prompt, /已由用户手动聚焦|不要尝试聚焦窗口/u);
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
  assert.match(source, /useState<VisionControlMode \| null>\(\s*null\s*\)/su);
  assert.match(
    source,
    /useState<\s*"display"\s*\|\s*"window"\s*\|\s*null\s*>\(\s*null\s*\)/su,
  );
  assert.match(
    source,
    /disabled=\{\s*mode === null\s*\|\|\s*captureObject === null\s*\|\|\s*selectedTargetId === null/su,
  );
  assert.doesNotMatch(source, /checked=\{editing\.enabled\}/u);
  assert.doesNotMatch(source, /value=\{editing\.modeName\}/u);
});

test("sentinel performs active polling and disables the module when its target disappears", () => {
  const source = visionSource("sentinel.ts");

  assert.match(
    source,
    /onActivePollRef\s*\.current\(\s*current,\s*currentTargetId\s*\)/su,
  );
  assert.match(source, /disableVisionControlForUnavailableTarget\(\)/u);
  assert.match(source, /disableVisionControlForRuntimeScopeChange\(\)/u);
  assert.match(source, /readVisionSession\(\)/u);
  assert.match(source, /session\.mode_name !== current\.modeName/u);
  assert.match(source, /validateVisionControlTarget\(/u);
  assert.doesNotMatch(source, /cacheVisionControlCapture\(/u);
});

test("sentinel ignores a late active poll failure from the previous target", async () => {
  let settings = {
    ...defaultVisionControlSettings,
    enabled: true,
    captureDisplayId: "display:old",
    sentinelEnabled: true,
    sentinelIntervalSeconds: 5,
  };
  const timers = new Map<number, { run: () => void; interval: number }>();
  const polls: { targetId: string; reject: (error: unknown) => void }[] = [];
  let nextTimer = 0;
  let stops = 0;
  let warnings = 0;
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
  const unavailable = { code: "beichen.vision_control_target_unavailable" };
  const moduleExports = {} as {
    useVisionControlSentinel(
      ready: boolean,
      onPoll: (current: typeof settings, targetId: string) => Promise<void>,
    ): void;
  };
  const dependencies = new Map<string, unknown>([
    ["react", {
      useEffect: (effect: () => () => void) => { cleanup = effect(); },
      useRef: (current: unknown) => ({ current }),
    }],
    ["../../notifications/notification-center.js", { publishNotification: () => { warnings += 1; } }],
    ["../../platform/beichen-runtime.js", {
      stableBeichenErrorCode: (error: unknown, fallback: string) => error === unavailable ? unavailable.code : fallback,
      beichenRuntime: {
        validateVisionControlTarget: async () => undefined,
        readVisionSession: async () => ({
          enabled: settings.enabled,
          mode_name: settings.modeName,
          resolution: settings.conversationResolution,
          target_kind: settings.captureObject,
          target_id: settings.captureDisplayId,
        }),
        stopVisionSession: async () => { stops += 1; },
      },
    }],
    ["./settings.js", {
      loadVisionControlSettings: () => settings,
      disableVisionControlForUnavailableTarget: () => {
        settings = { ...settings, enabled: false, sentinelEnabled: false };
        window.dispatchEvent(new Event("vision-control:changed"));
        return true;
      },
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
  const tick = () => {
    const pollTimer = [...timers.values()].find(({ interval }) => interval === 5_000);
    assert.ok(pollTimer);
    pollTimer.run();
  };
  const settle = () => new Promise<void>(resolve => setImmediate(resolve));
  moduleExports.useVisionControlSentinel(true, (_settings, targetId) =>
    new Promise((_, reject) => polls.push({ targetId, reject })));
  try {
    tick();
    const old = polls[0];
    assert.ok(old);
    assert.equal(old.targetId, "display:old");
    settings = { ...settings, captureDisplayId: "display:new" };
    window.dispatchEvent(new Event("vision-control:changed"));
    tick();
    assert.equal(polls.length, 1, "retain the existing single in-flight poll");
    old.reject(unavailable);
    await settle();
    assert.equal(settings.enabled, true);
    assert.deepEqual([stops, warnings], [0, 0]);

    tick();
    const current = polls[1];
    assert.ok(current);
    assert.equal(current.targetId, "display:new");
    current.reject(unavailable);
    await settle();
    assert.equal(settings.enabled, false);
    assert.deepEqual([stops, warnings], [1, 1]);
  } finally {
    cleanup?.();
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

test("vision-only exposes optional recapture but no input shortcuts", () => {
  const prompt = buildVisionControlUserPrefix({
    enabled: true,
    modeName: "vision_only",
    passivePrompt: defaultVisionControlSettings.passivePrompt,
    hasSnapshot: false,
  });
  assert.match(prompt, /本次未附带视觉快照/u);
  assert.match(prompt, /按需调用 yichen\.vision_control\.capture/u);
  assert.match(prompt, /不必每轮调用/u);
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
  assert.equal(runtime.isVisionControlSentinelSession(privateSession), true);
  assert.equal(
    runtime.isVisionControlSentinelSession(`ordinary-${privateSession}`),
    false,
  );
  assert.equal(
    runtime.isVisionControlSentinelRequest("vision-poll-1234"),
    true,
  );
  assert.equal(
    runtime.isVisionControlSentinelRequest("ordinary-vision-poll-1234"),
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
