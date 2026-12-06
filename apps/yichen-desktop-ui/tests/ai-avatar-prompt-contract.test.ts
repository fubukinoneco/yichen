import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import {
  AI_AVATAR_ACTION_UPDATE_CODE,
  AI_AVATAR_ALLOWED_ACTIONS,
  AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE,
  AI_AVATAR_CONTROL_PROMPT_REFERENCE,
  AiAvatarConversationActionGate,
  buildAiAvatarPromptReference,
  clearVerifiedVrm3dControlProfile,
  defaultAiAvatarSettings,
  dispatchAiAvatarActionCommand,
  isAiAvatarActionUpdate,
  parseAiAvatarActionCommand,
  registerVerifiedVrm3dControlProfile,
  resolveAiAvatarControlProfile,
  resolveAiAvatarPromptReference,
  routeAiAvatarConversationUpdate,
  withAiAvatarControlContext,
} from "../src/modules/ai-avatar/index.js";
import { resolveCapabilityPromptPreview } from "../src/platform/capability-registry-runtime.js";

function settings(
  mode: "live2d" | "vrm3d" | "desktopPet",
  modelId: string | null,
  enabled = true,
) {
  return {
    ...defaultAiAvatarSettings,
    enabled,
    selectedMode: mode,
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      live2d: {
        ...defaultAiAvatarSettings.modeSettings.live2d,
        useGpu: true,
        modelId:
          mode === "live2d" && typeof modelId === "string"
            ? modelId
            : defaultAiAvatarSettings.modeSettings.live2d.modelId,
      },
      vrm3d: {
        ...defaultAiAvatarSettings.modeSettings.vrm3d,
        modelId:
          mode === "vrm3d" && typeof modelId === "string"
            ? modelId
            : defaultAiAvatarSettings.modeSettings.vrm3d.modelId,
      },
      desktopPet: {
        ...defaultAiAvatarSettings.modeSettings.desktopPet,
        modelId:
          mode === "desktopPet"
            ? modelId
            : defaultAiAvatarSettings.modeSettings.desktopPet.modelId,
      },
    },
  } as const;
}

function conversationUpdate(
  requestId: string,
  sidecarSequence: number | null,
  kind: BeichenConversationUpdate["kind"],
  text: string | null = null,
  code: string | null = null,
): BeichenConversationUpdate {
  return {
    request_id: requestId,
    sidecar_sequence: sidecarSequence,
    kind,
    text,
    code,
    attachment: null,
    progress: null,
  };
}

function actionUpdate(
  requestId: string,
  sidecarSequence: number,
  action: string,
): BeichenConversationUpdate {
  return conversationUpdate(
    requestId,
    sidecarSequence,
    "status",
    JSON.stringify({ channel: "ai_avatar", action }),
    AI_AVATAR_ACTION_UPDATE_CODE,
  );
}

test("fixed YiChen prompt contains only one stable dynamic reference", () => {
  const reference = buildAiAvatarPromptReference();
  assert.equal(reference, AI_AVATAR_CONTROL_PROMPT_REFERENCE);
  assert.doesNotMatch(reference, /live2d|vrm3d|desktop_pet|allowed_actions/u);
});

test("configured on but transitioning offers close without pretending the avatar is off", () => {
  const prompt = resolveAiAvatarPromptReference(
    buildAiAvatarPromptReference(),
    settings("live2d", "hiyori", false),
    { enabled: true, runtimePhase: "transitioning" },
  );
  assert.match(prompt ?? "", /配置已开启，渲染未就绪/u);
  assert.match(prompt ?? "", /yichen.ai_avatar.disable/u);
  assert.doesNotMatch(prompt ?? "", /yichen.ai_avatar.enable|allowed_actions/u);
});

test("activity context carries only script-resolved mode and control profile", () => {
  const envelope = {
    projection: {
      schema_version: 1,
      surface: {
        kind: "desktop",
        surface_id: "desktop:personal",
        title: "个人桌面",
      },
      workspace: null,
      component: null,
      selection: null,
      available_capabilities: [],
      fields: [
        {
          key: "ai_avatar.mode",
          value: { type: "string", value: "stale" },
          source: "system",
          committed_revision: null,
        },
        {
          key: "ai_avatar.control_profile",
          value: { type: "string", value: "stale" },
          source: "system",
          committed_revision: null,
        },
      ],
    },
    authorized_objects: [],
  } as Parameters<typeof withAiAvatarControlContext>[0];

  const result = withAiAvatarControlContext(
    envelope,
    settings("desktopPet", "xiaochen"),
  );
  assert.deepEqual(
    result.projection.fields.filter((field) =>
      field.key.startsWith("ai_avatar."),
    ),
    [
      {
        key: "ai_avatar.mode",
        value: { type: "string", value: "desktop_pet" },
        source: "system",
        committed_revision: null,
      },
      {
        key: "ai_avatar.control_profile",
        value: { type: "string", value: "desktop_pet.codex_v2" },
        source: "system",
        committed_revision: null,
      },
    ],
  );
  assert.equal(JSON.stringify(result).includes("allowed_actions"), false);
});

test("unavailable renderer settings project the current model as off", () => {
  const envelope = {
    projection: {
      schema_version: 1,
      surface: {
        kind: "desktop",
        surface_id: "desktop:personal",
        title: "个人桌面",
      },
      workspace: null,
      component: null,
      selection: null,
      available_capabilities: [],
      fields: [],
    },
    authorized_objects: [],
  } as Parameters<typeof withAiAvatarControlContext>[0];
  const result = withAiAvatarControlContext(
    envelope,
    settings("vrm3d", "vrm1-constraint-twist-sample"),
  );
  assert.deepEqual(
    result.projection.fields
      .filter((field) => field.key.startsWith("ai_avatar."))
      .map((field) => field.value),
    [
      { type: "string", value: "off" },
      { type: "string", value: "off" },
    ],
  );
});

test("control profiles require a runtime-verified VRM session", () => {
  clearVerifiedVrm3dControlProfile();
  assert.equal(
    resolveAiAvatarControlProfile(settings("live2d", "hiyori")),
    "live2d.none",
  );
  assert.equal(
    resolveAiAvatarControlProfile(settings("live2d", "custom-model")),
    "live2d.none",
  );
  assert.equal(
    resolveAiAvatarControlProfile(settings("vrm3d", "sample")),
    "vrm3d.none",
  );
  registerVerifiedVrm3dControlProfile({
    sessionOwner: "vrm3d:test",
    modelId: "sample",
    fixedMouthExpression: "aa",
  });
  assert.equal(
    resolveAiAvatarControlProfile(settings("vrm3d", "sample")),
    "vrm3d.standard",
  );
  assert.equal(
    resolveAiAvatarControlProfile(settings("vrm3d", "different-model")),
    "vrm3d.none",
  );
  clearVerifiedVrm3dControlProfile("vrm3d:test");
  assert.equal(
    resolveAiAvatarControlProfile(settings("desktopPet", "xiaochen")),
    "desktop_pet.codex_v2",
  );
  assert.equal(
    resolveAiAvatarControlProfile(settings("desktopPet", null)),
    "desktop_pet.none",
  );
  assert.equal(
    resolveAiAvatarControlProfile(settings("live2d", "hiyori", false)),
    "off",
  );
});

test("script resolver exposes only the current model profile vocabulary", () => {
  const hiyoriPrompt = resolveAiAvatarPromptReference(
    buildAiAvatarPromptReference(),
    settings("live2d", "hiyori"),
  );
  assert.match(hiyoriPrompt ?? "", /目前关闭/u);
  assert.doesNotMatch(hiyoriPrompt ?? "", /allowed_actions|live2d\.hiyori_m04/u);

  const customPrompt = resolveAiAvatarPromptReference(
    buildAiAvatarPromptReference(),
    settings("live2d", "managed.hiyori"),
  );
  assert.match(customPrompt ?? "", /control_profile=live2d\.none/u);
  assert.match(customPrompt ?? "", /allowed_actions=\[\]/u);
  assert.doesNotMatch(customPrompt ?? "", /live2d\.hiyori_m04/u);

  assert.equal(
    resolveAiAvatarPromptReference(
      "unknown.reference",
      defaultAiAvatarSettings,
    ),
    null,
  );
});

test("registry preview expands the actual dynamic contract and recounts the complete text", () => {
  const preview = {
    content: `开始\n{{${AI_AVATAR_CONTROL_PROMPT_REFERENCE}}}\n结束`,
    generation: 4,
    refreshed_at_unix_ms: 100,
    estimated_tokens: 1,
    token_estimate_method: "utf8_bytes_div_3_ceiling",
  };
  const actual = resolveCapabilityPromptPreview(
    preview,
    settings("live2d", "hiyori", false),
  );
  const expected = readFileSync(
    "tests/fixtures/ai-avatar-control-off.txt",
    "utf8",
  ).trim();
  assert.equal(actual.content, `开始\n${expected}\n结束`);
  assert.equal(
    actual.estimated_tokens,
    Math.ceil(new TextEncoder().encode(actual.content).length / 3),
  );
  assert.equal(actual.generation, preview.generation);
  assert.ok(preview.content.includes("{{"));
  const live = resolveCapabilityPromptPreview(
    preview,
    settings("live2d", "managed.hiyori"),
  );
  assert.match(live.content, /allowed_actions=\[\]/u);
  assert.doesNotMatch(live.content, /\{\{|vrm3d\.wave|live2d\.hiyori_m10/u);
});

test("parser accepts only one exact action from the active profile", () => {
  assert.deepEqual(
    parseAiAvatarActionCommand(
      '{"channel":"ai_avatar","action":"desktop_pet.climb-window"}',
      "desktop_pet.codex_v2",
    ),
    { channel: "ai_avatar", action: "desktop_pet.climb-window" },
  );
  for (const value of [
    { channel: "ai_avatar", action: "vrm3d.wave" },
    {
      channel: "ai_avatar",
      action: "live2d.hiyori_m04",
      durationMs: 10,
    },
    { channel: "ai_avatar", action: "../../powershell.exe" },
  ]) {
    assert.equal(parseAiAvatarActionCommand(value, "live2d.hiyori"), null);
  }
  assert.equal(
    parseAiAvatarActionCommand(
      { channel: "ai_avatar", action: "live2d.hiyori_m04" },
      "live2d.hiyori",
    ),
    null,
  );
  assert.equal(
    parseAiAvatarActionCommand(
      '{"channel":"other","channel":"ai_avatar","action":"live2d.hiyori_m04"}',
      "live2d.hiyori",
    ),
    null,
  );
});

test("dispatcher re-reads settings and fails closed after model or mode change", async () => {
  let committed = settings("live2d", "hiyori");
  const executed: string[] = [];
  const executors = {
    live2d: (command: { action: string }) => {
      executed.push(command.action);
    },
    desktop_pet: (command: { action: string }) => {
      executed.push(command.action);
    },
  };

  assert.equal(
    await dispatchAiAvatarActionCommand(
      { channel: "ai_avatar", action: "live2d.hiyori_m04" },
      () => committed,
      executors,
    ),
    false,
  );
  committed = settings("live2d", "managed.hiyori");
  assert.equal(
    await dispatchAiAvatarActionCommand(
      { channel: "ai_avatar", action: "live2d.hiyori_m04" },
      () => committed,
      executors,
    ),
    false,
  );
  committed = settings("desktopPet", "xiaochen");
  assert.equal(
    await dispatchAiAvatarActionCommand(
      { channel: "ai_avatar", action: "desktop_pet.wave" },
      () => committed,
      executors,
    ),
    true,
  );
  committed = settings("desktopPet", "xiaochen", false);
  assert.equal(
    await dispatchAiAvatarActionCommand(
      { channel: "ai_avatar", action: "desktop_pet.wave" },
      () => committed,
      executors,
    ),
    false,
  );
  assert.deepEqual(executed, ["desktop_pet.wave"]);
});

test("published action vocabularies are immutable and do not authorize Live2D actions", () => {
  assert.equal(Object.isFrozen(AI_AVATAR_ALLOWED_ACTIONS), true);
  assert.equal(Object.isFrozen(AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE), true);
  assert.equal(
    Object.isFrozen(AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE["live2d.hiyori"]),
    true,
  );
  assert.deepEqual(AI_AVATAR_ALLOWED_ACTIONS.live2d, []);
  assert.deepEqual(AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE["live2d.hiyori"], []);
  assert.deepEqual(AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE["live2d.none"], []);
  assert.equal(
    AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE["vrm3d.standard"].includes(
      "vrm3d.speak_open",
    ),
    false,
  );
});

test("conversation gate accepts only one structured action status per request", async () => {
  const executed: string[] = [];
  const gate = new AiAvatarConversationActionGate(
    () => settings("desktopPet", "xiaochen"),
    {
      desktop_pet: (command) => {
        executed.push(command.action);
      },
    },
  );

  await gate.accept(conversationUpdate("request-1", 1, "started"));
  assert.equal(
    await gate.accept(
      conversationUpdate(
        "request-1",
        2,
        "delta",
        '{"channel":"ai_avatar","action":"desktop_pet.wave"}',
      ),
    ),
    false,
  );
  assert.equal(
    await gate.accept(actionUpdate("request-1", 3, "desktop_pet.wave")),
    true,
  );
  assert.equal(
    await gate.accept(actionUpdate("request-1", 4, "desktop_pet.review")),
    false,
  );
  assert.equal(
    await gate.accept(actionUpdate("request-1", 3, "desktop_pet.review")),
    false,
  );
  await gate.accept(conversationUpdate("request-1", null, "completed"));
  assert.equal(
    await gate.accept(actionUpdate("request-1", 5, "desktop_pet.review")),
    false,
  );
  assert.deepEqual(executed, ["desktop_pet.wave"]);
});

test("conversation action status is recognizable and never accepts progress", async () => {
  const valid = actionUpdate("request-2", 1, "desktop_pet.wave");
  assert.equal(isAiAvatarActionUpdate(valid), true);
  assert.equal(
    isAiAvatarActionUpdate(
      conversationUpdate(
        "request-2",
        1,
        "delta",
        valid.text,
        AI_AVATAR_ACTION_UPDATE_CODE,
      ),
    ),
    false,
  );

  const executed: string[] = [];
  const gate = new AiAvatarConversationActionGate(
    () => settings("desktopPet", "xiaochen"),
    {
      desktop_pet: (command) => {
        executed.push(command.action);
      },
    },
  );
  assert.equal(
    await gate.accept({
      ...valid,
      progress: {
        item_id: "invalid-action-progress",
        kind: "thinking",
        state: "running",
        label: "invalid",
        detail: null,
      },
    }),
    false,
  );
  assert.deepEqual(executed, []);
});

test("conversation routing accepts the active request and always hides action status", () => {
  const activeAction = actionUpdate("active-request", 2, "desktop_pet.wave");
  assert.deepEqual(
    routeAiAvatarConversationUpdate(activeAction, "active-request"),
    {
      acceptByActionGate: true,
      hideFromConversationUi: true,
      clearActiveRequest: false,
    },
  );
  assert.deepEqual(
    routeAiAvatarConversationUpdate(activeAction, "stale-request"),
    {
      acceptByActionGate: false,
      hideFromConversationUi: true,
      clearActiveRequest: false,
    },
  );
  assert.deepEqual(
    routeAiAvatarConversationUpdate(
      conversationUpdate("active-request", 3, "completed"),
      "active-request",
    ),
    {
      acceptByActionGate: true,
      hideFromConversationUi: false,
      clearActiveRequest: true,
    },
  );
});

test("conversation gate re-reads model profile and reset invalidates queued work", async () => {
  let committed = settings("desktopPet", "xiaochen");
  const executed: string[] = [];
  const gate = new AiAvatarConversationActionGate(() => committed, {
    live2d: (command) => {
      executed.push(command.action);
    },
    desktop_pet: (command) => {
      executed.push(command.action);
    },
  });
  await gate.accept(conversationUpdate("switch", 1, "started"));
  committed = settings("live2d", "managed.hiyori");
  assert.equal(
    await gate.accept(actionUpdate("switch", 2, "desktop_pet.wave")),
    false,
  );

  committed = settings("desktopPet", "xiaochen");
  const queued = gate.accept(actionUpdate("pet", 1, "desktop_pet.wave"));
  gate.reset();
  assert.equal(await queued, false);
  assert.deepEqual(executed, []);
});

test("terminal and replayed started events cannot reopen an action request", async () => {
  const executed: string[] = [];
  const gate = new AiAvatarConversationActionGate(
    () => settings("desktopPet", "xiaochen"),
    {
      desktop_pet: (command) => {
        executed.push(command.action);
      },
    },
  );

  await gate.accept(conversationUpdate("terminal", 1, "started"));
  await gate.accept(conversationUpdate("terminal", 2, "completed"));
  await gate.accept(conversationUpdate("terminal", 3, "started"));
  assert.equal(
    await gate.accept(actionUpdate("terminal", 4, "desktop_pet.wave")),
    false,
  );

  await gate.accept(conversationUpdate("replay", 1, "started"));
  assert.equal(
    await gate.accept(actionUpdate("replay", 2, "desktop_pet.wave")),
    true,
  );
  await gate.accept(conversationUpdate("replay", 3, "started"));
  assert.equal(
    await gate.accept(actionUpdate("replay", 4, "desktop_pet.review")),
    false,
  );
  assert.deepEqual(executed, ["desktop_pet.wave"]);
});

test("hung renderer execution times out without blocking reset or another request", async () => {
  const committed = settings("desktopPet", "xiaochen");
  let markStarted: (() => void) | undefined;
  const rendererStarted = new Promise<void>((resolve) => {
    markStarted = resolve;
  });
  const executed: string[] = [];
  const gate = new AiAvatarConversationActionGate(
    () => committed,
    {
      desktop_pet: (command) => {
        if (command.action === "desktop_pet.climb-window") {
          markStarted?.();
          return new Promise<void>(() => undefined);
        }
        executed.push(command.action);
      },
    },
    20,
  );

  await gate.accept(conversationUpdate("hung", 1, "started"));
  const hung = gate.accept(actionUpdate("hung", 2, "desktop_pet.climb-window"));
  await rendererStarted;
  gate.reset();
  await gate.accept(conversationUpdate("fresh", 1, "started"));
  assert.equal(
    await gate.accept(actionUpdate("fresh", 2, "desktop_pet.wave")),
    true,
  );
  assert.equal(await hung, false);
  assert.deepEqual(executed, ["desktop_pet.wave"]);
});

test("hung renderer executions trip a bounded in-flight fuse", async () => {
  let invoked = 0;
  const gate = new AiAvatarConversationActionGate(
    () => settings("desktopPet", "xiaochen"),
    {
      desktop_pet: () => {
        invoked += 1;
        return new Promise<void>(() => undefined);
      },
    },
    5,
  );

  for (let index = 0; index < 3; index += 1) {
    const requestId = `hung-${index}`;
    await gate.accept(conversationUpdate(requestId, 1, "started"));
    assert.equal(
      await gate.accept(actionUpdate(requestId, 2, "desktop_pet.wave")),
      false,
    );
  }
  assert.equal(invoked, 2);
});
