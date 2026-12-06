import assert from "node:assert/strict";
import test from "node:test";

import {
  AI_AVATAR_CONTROL_PROMPT_REFERENCE,
  beginAiAvatarRuntimeTransition,
  completeAiAvatarRuntimeTransition,
  createAiAvatarCommitPayload,
  deactivateAiAvatarRuntime,
  defaultAiAvatarSettings,
  dispatchAiAvatarActionCommand,
  failAiAvatarRuntimeTransition,
  gateAiAvatarSettingsByRuntime,
  readAiAvatarRuntimeActivation,
  releaseAiAvatarRuntimeActivation,
  subscribeAiAvatarRuntimeActivation,
  resolveAiAvatarPromptReference,
} from "../src/modules/ai-avatar/index.js";

const PERSON_ID = "a".repeat(64);

test("activation subscribers observe successful changes and release, never stale mutations", () => {
  const personId = "7".repeat(64), changes: string[] = [];
  const stopBroken = subscribeAiAvatarRuntimeActivation(() => { throw new Error("observer_failed"); });
  const stop = subscribeAiAvatarRuntimeActivation((changed) => { changes.push(changed); });
  try {
    assert.deepEqual(changes, []);
    deactivateAiAvatarRuntime(personId);
    const payload = createAiAvatarCommitPayload(personId, vrmSettings());
    const stale = beginAiAvatarRuntimeTransition(payload), current = beginAiAvatarRuntimeTransition(payload);
    assert.equal(completeAiAvatarRuntimeTransition(stale, payload), false);
    assert.equal(failAiAvatarRuntimeTransition(stale, true), false);
    assert.equal(completeAiAvatarRuntimeTransition(current, payload), true);
    assert.equal(failAiAvatarRuntimeTransition(current, true), true);
    assert.equal(releaseAiAvatarRuntimeActivation(personId, stale), false);
    assert.equal(releaseAiAvatarRuntimeActivation(personId, current), true);
    assert.deepEqual(changes, Array<string>(6).fill(personId));
    stop();
    deactivateAiAvatarRuntime(personId);
    assert.equal(changes.length, 6);
  } finally { stop(); stopBroken(); releaseAiAvatarRuntimeActivation(personId); }
});

function vrmSettings(scale = 1) {
  return {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "vrm3d" as const,
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      vrm3d: {
        ...defaultAiAvatarSettings.modeSettings.vrm3d,
        scale,
      },
    },
  };
}

function desktopPetSettings() {
  return {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "desktopPet" as const,
  };
}

test("runtime gate stays off until the exact transition is active", () => {
  deactivateAiAvatarRuntime(PERSON_ID);
  const settings = vrmSettings();
  const payload = createAiAvatarCommitPayload(PERSON_ID, settings);
  const token = beginAiAvatarRuntimeTransition(payload);

  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, settings).enabled,
    false,
  );
  assert.equal(completeAiAvatarRuntimeTransition(token, payload), true);
  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, settings).enabled,
    true,
  );
  assert.equal(readAiAvatarRuntimeActivation(PERSON_ID)?.phase, "active");
});

test("a newly saved renderer revision invalidates the old active session", () => {
  deactivateAiAvatarRuntime(PERSON_ID);
  const oldSettings = vrmSettings(1);
  const oldPayload = createAiAvatarCommitPayload(PERSON_ID, oldSettings);
  const oldToken = beginAiAvatarRuntimeTransition(oldPayload);
  assert.equal(completeAiAvatarRuntimeTransition(oldToken, oldPayload), true);

  const newSettings = vrmSettings(1.25);
  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, newSettings).enabled,
    false,
  );
});

test("failed and cleanup-failed transitions remain script-gated off", () => {
  deactivateAiAvatarRuntime(PERSON_ID);
  const settings = vrmSettings();
  const payload = createAiAvatarCommitPayload(PERSON_ID, settings);
  const failed = beginAiAvatarRuntimeTransition(payload);
  assert.equal(failAiAvatarRuntimeTransition(failed, false), true);
  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, settings).enabled,
    false,
  );

  const cleanupFailed = beginAiAvatarRuntimeTransition(payload);
  assert.equal(failAiAvatarRuntimeTransition(cleanupFailed, true), true);
  assert.equal(
    readAiAvatarRuntimeActivation(PERSON_ID)?.phase,
    "cleanup_failed",
  );
  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, settings).enabled,
    false,
  );
});

test("a stale transition cannot overwrite a newer activation", () => {
  deactivateAiAvatarRuntime(PERSON_ID);
  const oldPayload = createAiAvatarCommitPayload(PERSON_ID, vrmSettings(1));
  const newPayload = createAiAvatarCommitPayload(PERSON_ID, vrmSettings(1.5));
  const oldToken = beginAiAvatarRuntimeTransition(oldPayload);
  const newToken = beginAiAvatarRuntimeTransition(newPayload);

  assert.equal(completeAiAvatarRuntimeTransition(oldToken, oldPayload), false);
  assert.equal(failAiAvatarRuntimeTransition(oldToken, true), false);
  assert.equal(completeAiAvatarRuntimeTransition(newToken, newPayload), true);
  assert.equal(
    gateAiAvatarSettingsByRuntime(PERSON_ID, newPayload.settings).enabled,
    true,
  );
});

test("changing people deactivates only the previous runtime owner", () => {
  const previousPersonId = "b".repeat(64);
  const nextPersonId = "c".repeat(64);
  const settings = vrmSettings();
  const previousPayload = createAiAvatarCommitPayload(
    previousPersonId,
    settings,
  );
  const previousToken = beginAiAvatarRuntimeTransition(previousPayload);
  assert.equal(
    completeAiAvatarRuntimeTransition(previousToken, previousPayload),
    true,
  );

  const nextPayload = createAiAvatarCommitPayload(nextPersonId, settings);
  const nextToken = beginAiAvatarRuntimeTransition(nextPayload);
  deactivateAiAvatarRuntime(previousPersonId);
  assert.equal(completeAiAvatarRuntimeTransition(nextToken, nextPayload), true);

  assert.equal(
    gateAiAvatarSettingsByRuntime(previousPersonId, settings).enabled,
    false,
  );
  assert.equal(
    gateAiAvatarSettingsByRuntime(nextPersonId, settings).enabled,
    true,
  );
});

test("release removes only the exact completed owner generation", () => {
  const personId = "d".repeat(64);
  const payload = createAiAvatarCommitPayload(personId, vrmSettings());
  const staleToken = beginAiAvatarRuntimeTransition(payload);
  const currentToken = beginAiAvatarRuntimeTransition(payload);

  assert.equal(releaseAiAvatarRuntimeActivation(personId, staleToken), false);
  assert.notEqual(readAiAvatarRuntimeActivation(personId), null);
  assert.equal(completeAiAvatarRuntimeTransition(currentToken, payload), true);
  assert.equal(releaseAiAvatarRuntimeActivation(personId, currentToken), true);
  assert.equal(readAiAvatarRuntimeActivation(personId), null);
});

test("prompt and fixed-action dispatch follow the real renderer transition", async () => {
  const personId = "e".repeat(64);
  const settings = desktopPetSettings();
  const payload = createAiAvatarCommitPayload(personId, settings);
  const token = beginAiAvatarRuntimeTransition(payload);
  const readGatedSettings = () =>
    gateAiAvatarSettingsByRuntime(personId, settings);
  const action = JSON.stringify({
    channel: "ai_avatar",
    action: "desktop_pet.wave",
  });
  let calls = 0;
  const executors = {
    desktop_pet: () => {
      calls += 1;
    },
  };

  assert.match(
    resolveAiAvatarPromptReference(
      AI_AVATAR_CONTROL_PROMPT_REFERENCE,
      readGatedSettings(),
    ) ?? "",
    /目前关闭/u,
  );
  assert.equal(
    await dispatchAiAvatarActionCommand(action, readGatedSettings, executors),
    false,
  );

  assert.equal(completeAiAvatarRuntimeTransition(token, payload), true);
  assert.match(
    resolveAiAvatarPromptReference(
      AI_AVATAR_CONTROL_PROMPT_REFERENCE,
      readGatedSettings(),
    ) ?? "",
    /mode=desktop_pet/u,
  );
  assert.equal(
    await dispatchAiAvatarActionCommand(action, readGatedSettings, executors),
    true,
  );
  assert.equal(calls, 1);

  failAiAvatarRuntimeTransition(token, true);
  assert.equal(
    await dispatchAiAvatarActionCommand(action, readGatedSettings, executors),
    false,
  );
});
