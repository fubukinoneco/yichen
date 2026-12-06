import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { runInNewContext } from "node:vm";
import * as ts from "typescript";

import {
  type BeichenRuntimeStatus,
  loadBeichenSettingsFrontendUrl,
  readScopedBeichenRuntimeMode,
  stableBeichenErrorCode,
  waitForBeichenNormalReady,
} from "../src/platform/beichen-runtime.js";

const personId = "person-01";

type AppearanceInfo = Readonly<{
  url: string;
  assistant_name?: string;
  assistant_avatar?: string;
}>;
type AppearanceRefresh = (
  force?: boolean,
  isCurrent?: () => boolean,
) => Promise<void>;
type AppearanceEffect = () => (() => void) | undefined;
type AppearanceAction = Readonly<{
  type: "desktop.ai";
  action: Readonly<{
    type: "ai.appearance_loaded";
    name: string;
    avatar: string | null;
  }>;
}>;

function callsAppearanceRefresh(node: ts.Node): boolean {
  if (
    ts.isCallExpression(node) &&
    ts.isIdentifier(node.expression) &&
    node.expression.text === "refreshAiAppearance"
  ) return true;
  return ts.forEachChild(node, callsAppearanceRefresh) ?? false;
}

function appearanceController(options: {
  load: (force?: boolean) => Promise<AppearanceInfo>;
  person?: string | null;
}) {
  const source = readFileSync(resolve(
    "apps/yichen-desktop-ui/src/app/use-app-controller.ts",
  ), "utf8");
  const file = ts.createSourceFile(
    "use-app-controller.ts", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS,
  );
  const controller = file.statements.find((statement) =>
    ts.isFunctionDeclaration(statement) && statement.name?.text === "useAppController",
  );
  assert.ok(controller !== undefined && ts.isFunctionDeclaration(controller));
  assert.ok(controller.body !== undefined);
  const refresh = controller.body.statements.find((statement) =>
    ts.isVariableStatement(statement) && statement.declarationList.declarations.some(
      (declaration) => ts.isIdentifier(declaration.name) && declaration.name.text === "refreshAiAppearance",
    ),
  );
  assert.ok(refresh !== undefined && ts.isVariableStatement(refresh));
  const declaration = refresh.declarationList.declarations.find((item) =>
    ts.isIdentifier(item.name) && item.name.text === "refreshAiAppearance",
  );
  assert.ok(declaration?.initializer !== undefined && ts.isCallExpression(declaration.initializer));
  const refreshDependencies = declaration.initializer.arguments[1];
  assert.ok(refreshDependencies !== undefined && ts.isArrayLiteralExpression(refreshDependencies));
  assert.deepEqual(refreshDependencies.elements.map((item) => item.getText(file)), ["aiPersonId"]);
  const effects = controller.body.statements.flatMap((statement) => {
    if (!ts.isExpressionStatement(statement) || !ts.isCallExpression(statement.expression)) return [];
    const call = statement.expression;
    if (!ts.isIdentifier(call.expression) || call.expression.text !== "useEffect") return [];
    const callback = call.arguments[0];
    if (callback === undefined || !ts.isArrowFunction(callback) || !callsAppearanceRefresh(callback)) return [];
    const dependencies = call.arguments[1];
    assert.ok(dependencies !== undefined && ts.isArrayLiteralExpression(dependencies));
    return [{ callback, dependencies: dependencies.elements.map((item) => item.getText(file)) }];
  });
  assert.equal(effects.length, 2);
  const initial = effects.find((effect) => effect.dependencies.length === 1);
  const ready = effects.find((effect) => effect.dependencies.length === 2);
  assert.ok(initial !== undefined && ready !== undefined);
  assert.deepEqual(initial.dependencies, ["refreshAiAppearance"]);
  assert.deepEqual(ready.dependencies, ["beichenConversationRichMediaEnabled", "refreshAiAppearance"]);
  const output = ts.transpileModule([
    refresh.getText(file),
    `const initialEffect = ${initial.callback.getText(file)};`,
    `const readyEffect = ${ready.callback.getText(file)};`,
    "export { refreshAiAppearance, initialEffect, readyEffect };",
  ].join("\n"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const owner = { current: options.person === undefined ? personId : options.person };
  const actions: AppearanceAction[] = [];
  const unexpectedRuntimeCalls: string[] = [];
  const moduleExports: Record<string, unknown> = {};
  const context = {
    exports: moduleExports,
    aiPersonId: owner.current,
    aiAvatarPersonId: owner,
    beichenConversationRichMediaEnabled: false,
    useCallback: (callback: AppearanceRefresh) => callback,
    beichenRuntime: new Proxy({}, {
      get: (_target, property) => {
        if (property === "frontendEmbedInfo") return options.load;
        return () => {
          unexpectedRuntimeCalls.push(String(property));
          throw new Error("appearance must not acquire readiness or restart authority");
        };
      },
    }),
    dispatch: (action: AppearanceAction) => {
      actions.push(JSON.parse(JSON.stringify(action)) as AppearanceAction);
    },
  };
  runInNewContext(output, context);
  const runtime = moduleExports as {
    refreshAiAppearance: AppearanceRefresh;
    initialEffect: AppearanceEffect;
    readyEffect: AppearanceEffect;
  };
  return {
    ...runtime,
    owner,
    actions,
    setNormal: (normal: boolean) => { context.beichenConversationRichMediaEnabled = normal; },
    flush: async () => {
      await new Promise<void>((done) => setImmediate(done));
      assert.deepEqual(unexpectedRuntimeCalls, []);
    },
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

test("a stale runtime status success or rejection cannot replace the current owner projection", async () => {
  const ready = { person_id: personId, phase: "normal_ready", worker_mode: "normal" } as const;
  const value = deferred<typeof ready>();
  let owner = personId;
  const isCurrent = () => owner === personId;
  const success = readScopedBeichenRuntimeMode(personId, isCurrent, () => value.promise);
  const failure = readScopedBeichenRuntimeMode(personId, isCurrent, () => value.promise.then(() => { throw new Error("fixture"); }));
  owner = "new-owner";
  value.resolve(ready);
  assert.equal(await success, null);
  assert.equal(await failure, null);
  assert.equal(await readScopedBeichenRuntimeMode(personId, isCurrent, () => assert.fail("stale read not admitted")), null);
  assert.equal(await readScopedBeichenRuntimeMode(owner, () => true, async () => { throw new Error("current failure"); }), "unknown");
  assert.equal(await readScopedBeichenRuntimeMode(owner, () => true, async () => ({
    person_id: owner, phase: "repair_ready", worker_mode: "repair",
  })), "repair");
});

const appearance: AppearanceInfo = {
  url: "http://127.0.0.1:8765/settings#access_token=test",
  assistant_name: "synthetic-assistant",
  assistant_avatar: "synthetic-avatar",
};

test("startup appearance keeps its non-force read without a normal-ready signal", async () => {
  const calls: Array<boolean | undefined> = [];
  const controller = appearanceController({ load: async (force) => {
    calls.push(force);
    return appearance;
  } });
  const stop = controller.initialEffect();
  assert.equal(controller.readyEffect(), undefined);
  await controller.flush();
  assert.deepEqual(calls, [false]);
  assert.deepEqual(controller.actions, [{ type: "desktop.ai", action: {
    type: "ai.appearance_loaded", name: "synthetic-assistant", avatar: "synthetic-avatar",
  } }]);
  assert.ok(stop !== undefined);
  stop();
});

test("normal-ready appearance recovers a failed startup read without a readiness loop", async () => {
  const calls: Array<boolean | undefined> = [];
  const controller = appearanceController({ load: async (force) => {
    calls.push(force);
    if (calls.length === 1) throw new Error("beichen.not_ready");
    return appearance;
  } });
  const stopInitial = controller.initialEffect();
  await controller.flush();
  assert.equal(controller.actions.length, 0);
  assert.equal(controller.readyEffect(), undefined);
  controller.setNormal(true);
  const stopReady = controller.readyEffect();
  await controller.flush();
  assert.deepEqual(calls, [false, false]);
  assert.equal(controller.actions.length, 1);
  assert.ok(stopReady !== undefined);
  stopReady();
  controller.setNormal(false);
  assert.equal(controller.readyEffect(), undefined);
  assert.equal(controller.readyEffect(), undefined);
  assert.deepEqual(calls, [false, false]);
  controller.setNormal(true);
  const stopRecovered = controller.readyEffect();
  await controller.flush();
  assert.deepEqual(calls, [false, false, false]);
  assert.equal(controller.actions.length, 2);
  stopInitial?.();
  stopRecovered?.();
});

test("normal readiness does not retire a pending initial appearance request", async () => {
  const pending = deferred<AppearanceInfo>();
  let calls = 0;
  const controller = appearanceController({ load: async () => {
    calls += 1;
    if (calls === 1) return pending.promise;
    throw new Error("beichen.operation_busy");
  } });
  const stopInitial = controller.initialEffect();
  controller.setNormal(true);
  const stopReady = controller.readyEffect();
  await controller.flush();
  assert.equal(calls, 2);
  assert.equal(controller.actions.length, 0);
  pending.resolve(appearance);
  await controller.flush();
  assert.equal(controller.actions.length, 1);
  stopInitial?.();
  stopReady?.();
});

test("appearance owner and lifetime guards reject obsolete reads before IO", async () => {
  let calls = 0;
  const controller = appearanceController({ load: async () => {
    calls += 1;
    return appearance;
  } });
  await controller.refreshAiAppearance(false, () => false);
  controller.owner.current = "other-person";
  await controller.refreshAiAppearance();
  const locked = appearanceController({ person: null, load: async () => {
    calls += 1;
    return appearance;
  } });
  await locked.refreshAiAppearance();
  await controller.flush();
  await locked.flush();
  assert.equal(calls, 0);
  assert.equal(controller.actions.length, 0);
  assert.equal(locked.actions.length, 0);
});

test("both appearance effects reject an in-flight identity change before cleanup", async () => {
  for (const effect of ["initialEffect", "readyEffect"] as const) {
    const pending = deferred<AppearanceInfo>();
    const controller = appearanceController({ load: () => pending.promise });
    controller.setNormal(true);
    const stop = controller[effect]();
    controller.owner.current = "other-person";
    pending.resolve(appearance);
    await controller.flush();
    assert.equal(controller.actions.length, 0, effect);
    assert.ok(stop !== undefined);
    stop();
  }
});

test("both appearance effects reject late results after their own cleanup", async () => {
  for (const effect of ["initialEffect", "readyEffect"] as const) {
    const pending = deferred<AppearanceInfo>();
    const controller = appearanceController({ load: () => pending.promise });
    controller.setNormal(true);
    const stop = controller[effect]();
    assert.ok(stop !== undefined);
    stop();
    pending.resolve(appearance);
    await controller.flush();
    assert.equal(controller.actions.length, 0, effect);
  }
});

test("manual appearance refresh keeps force=true and the existing fallback", async () => {
  const calls: Array<boolean | undefined> = [];
  const controller = appearanceController({ load: async (force) => {
    calls.push(force);
    return { url: appearance.url };
  } });
  await controller.refreshAiAppearance();
  await controller.flush();
  assert.deepEqual(calls, [true]);
  assert.deepEqual(controller.actions, [{ type: "desktop.ai", action: {
    type: "ai.appearance_loaded", name: "\u5317\u8fb0\u4e2d\u67a2", avatar: null,
  } }]);
});

test("settings frontend loading uses the cache-safe non-force path", async () => {
  const calls: Array<boolean | undefined> = [];

  const url = await loadBeichenSettingsFrontendUrl({
    frontendEmbedInfo: async (force) => {
      calls.push(force);
      return { url: "http://127.0.0.1:8765/settings#access_token=test" };
    },
  });

  assert.equal(url, "http://127.0.0.1:8765/settings#access_token=test");
  assert.deepEqual(calls, [false]);
});

function status(phase: BeichenRuntimeStatus["phase"]): BeichenRuntimeStatus {
  return {
    phase,
    person_id: phase === "inactive" ? null : personId,
    identity_epoch: phase === "inactive" ? null : 1,
    worker_generation: phase === "inactive" ? null : 2,
    worker_mode: "normal",
    diagnostic_code: null,
    incident: null,
    retryable: phase !== "normal_ready",
  };
}

test("legacy normal-ready status without bootstrap fields remains compatible", async () => {
  const ready = status("normal_ready");

  const result = await waitForBeichenNormalReady(personId, () => true, {
    readStatus: async () => ready,
    restart: async () => undefined,
    pause: async () => undefined,
  });

  assert.equal(result, ready);
  assert.equal(result?.bootstrap_stage, undefined);
  assert.equal(result?.bootstrap_component, undefined);
  assert.equal(result?.bootstrap_progress_sequence, undefined);
});

test("readiness polling restarts inactive runtime and recovers through loading", async () => {
  const snapshots = [
    status("inactive"),
    status("loading_normal"),
    status("normal_ready"),
  ];
  const pauses: number[] = [];
  let restartCalls = 0;

  const result = await waitForBeichenNormalReady(personId, () => true, {
    readStatus: async () => {
      const next = snapshots.shift();
      assert.notEqual(next, undefined);
      return next as BeichenRuntimeStatus;
    },
    restart: async () => {
      restartCalls += 1;
    },
    pause: async (delayMs) => {
      pauses.push(delayMs);
    },
  });

  assert.equal(result?.phase, "normal_ready");
  assert.equal(restartCalls, 1);
  assert.deepEqual(pauses, [250, 500]);
});

test("readiness polling tolerates bounded transient status failures", async () => {
  let reads = 0;
  const pauses: number[] = [];

  const result = await waitForBeichenNormalReady(personId, () => true, {
    readStatus: async () => {
      reads += 1;
      if (reads < 3) throw new Error("desktop.status_temporarily_unavailable");
      return status("normal_ready");
    },
    restart: async () => undefined,
    pause: async (delayMs) => {
      pauses.push(delayMs);
    },
  });

  assert.equal(result?.phase, "normal_ready");
  assert.equal(reads, 3);
  assert.deepEqual(pauses, [250, 500]);
});

test("persistent inactive status does not become a permanent restart latch", async () => {
  let reads = 0;
  let restartCalls = 0;

  const result = await waitForBeichenNormalReady(personId, () => true, {
    readStatus: async () => {
      reads += 1;
      return reads <= 6 ? status("inactive") : status("normal_ready");
    },
    restart: async () => {
      restartCalls += 1;
    },
    pause: async () => undefined,
  });

  assert.equal(result?.phase, "normal_ready");
  assert.equal(restartCalls, 2);
});

test("readiness result is discarded when identity scope changes during a read", async () => {
  let current = true;

  const result = await waitForBeichenNormalReady(personId, () => current, {
    readStatus: async () => {
      current = false;
      return status("normal_ready");
    },
    restart: async () => undefined,
    pause: async () => undefined,
  });

  assert.equal(result, null);
});

test("stable Beichen error codes accept public domains and reject identifier-shaped secrets", () => {
  assert.equal(
    stableBeichenErrorCode({ code: "beichen.model_invocation_timed_out" }),
    "beichen.model_invocation_timed_out",
  );
  assert.equal(
    stableBeichenErrorCode({ code: "speech.inference_timed_out" }),
    "speech.inference_timed_out",
  );
  assert.equal(
    stableBeichenErrorCode({ code: "beichen.conversation_queue_full" }),
    "beichen.conversation_queue_full",
  );
  assert.equal(
    stableBeichenErrorCode({ code: "beichen.agent_tool_loop_stalled" }),
    "beichen.agent_tool_loop_stalled",
  );
  assert.equal(
    stableBeichenErrorCode(
      { code: "private.api_key_abc123" },
      "beichen.request_failed",
    ),
    "beichen.request_failed",
  );
  assert.equal(
    stableBeichenErrorCode(
      { code: "llm.provider_secret_abc123" },
      "beichen.request_failed",
    ),
    "beichen.request_failed",
  );
  assert.equal(
    stableBeichenErrorCode(
      { code: "beichen.request_api_key_abc123" },
      "beichen.request_failed",
    ),
    "beichen.request_failed",
  );
});
