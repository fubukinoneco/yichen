import assert from "node:assert/strict";
import test from "node:test";

import {
  AiAvatarRuntimeLossController,
  type AiAvatarRuntimeLossPorts,
  beginAiAvatarRuntimeTransition,
  completeAiAvatarRuntimeTransition,
  createAiAvatarCommitPayload,
  defaultAiAvatarSettings,
  failAiAvatarRuntimeTransition,
  gateAiAvatarSettingsByRuntime,
  readAiAvatarRuntimeActivation,
  releaseAiAvatarRuntimeActivation,
  shouldPersistAiAvatarRuntimeLossDisable,
} from "../src/modules/ai-avatar/index.js";

function vrmPayload(personId: string, scale = 1) {
  return createAiAvatarCommitPayload(personId, {
    ...defaultAiAvatarSettings,
    enabled: true,
    selectedMode: "vrm3d",
    modeSettings: {
      ...defaultAiAvatarSettings.modeSettings,
      vrm3d: {
        ...defaultAiAvatarSettings.modeSettings.vrm3d,
        scale,
      },
    },
  });
}

test("runtime loss closes the real control gate synchronously and deduplicates cleanup", async () => {
  const personId = "1".repeat(64);
  const payload = vrmPayload(personId);
  const token = beginAiAvatarRuntimeTransition(payload);
  assert.equal(completeAiAvatarRuntimeTransition(token, payload), true);
  let active = true;
  let releaseCleanup: (() => void) | undefined;
  const cleanupGate = new Promise<void>((resolve) => {
    releaseCleanup = resolve;
  });
  let cleanupCalls = 0;
  let persisted = 0;
  const controller = new AiAvatarRuntimeLossController();
  const ports: AiAvatarRuntimeLossPorts<typeof payload> = {
    readActive: () =>
      active ? { mode: "vrm3d", generation: 12, payload } : null,
    failClosed: () => {
      active = false;
      failAiAvatarRuntimeTransition(token, false);
    },
    forceDisable: async () => {
      cleanupCalls += 1;
      await cleanupGate;
      return {
        status: "applied",
        cleanupRequired: false,
        error: null,
      };
    },
    markCleanupFailed: () => assert.fail("cleanup must succeed"),
    persistDisabledIfCurrent: () => {
      persisted += 1;
    },
  };

  const operation = controller.handle({ mode: "vrm3d", generation: 12 }, ports);
  assert.equal(
    gateAiAvatarSettingsByRuntime(personId, payload.settings).enabled,
    false,
  );
  const duplicate = controller.handle({ mode: "vrm3d", generation: 12 }, ports);
  assert.equal(duplicate, operation);
  releaseCleanup?.();
  assert.equal(await operation, true);
  assert.equal(cleanupCalls, 1);
  assert.equal(persisted, 1);
  releaseAiAvatarRuntimeActivation(personId, token);
});

test("stale runtime-loss identities cannot close the current renderer", async () => {
  const payload = vrmPayload("2".repeat(64));
  let failedClosed = 0;
  let cleanupCalls = 0;
  const result = await new AiAvatarRuntimeLossController().handle(
    { mode: "vrm3d", generation: 8 },
    {
      readActive: () => ({
        mode: "vrm3d",
        generation: 9,
        payload,
      }),
      failClosed: () => {
        failedClosed += 1;
      },
      forceDisable: async () => {
        cleanupCalls += 1;
        return {
          status: "applied",
          cleanupRequired: false,
          error: null,
        };
      },
      markCleanupFailed: () => undefined,
      persistDisabledIfCurrent: () => undefined,
    },
  );
  assert.equal(result, false);
  assert.equal(failedClosed, 0);
  assert.equal(cleanupCalls, 0);
});

test("failed emergency cleanup leaves the runtime gate in cleanup-failed state", async () => {
  const personId = "3".repeat(64);
  const payload = vrmPayload(personId);
  const token = beginAiAvatarRuntimeTransition(payload);
  assert.equal(completeAiAvatarRuntimeTransition(token, payload), true);
  let persisted = false;
  const controller = new AiAvatarRuntimeLossController();
  const operation = controller.handle(
    { mode: "vrm3d", generation: 3 },
    {
      readActive: () => ({
        mode: "vrm3d",
        generation: 3,
        payload,
      }),
      failClosed: () => {
        failAiAvatarRuntimeTransition(token, false);
      },
      forceDisable: async () => ({
        status: "failed",
        cleanupRequired: true,
        error: "native_force_stop_failed",
      }),
      markCleanupFailed: () => {
        failAiAvatarRuntimeTransition(token, true);
      },
      persistDisabledIfCurrent: () => {
        persisted = true;
      },
    },
  );

  await assert.rejects(operation, /native_force_stop_failed/);
  assert.equal(
    readAiAvatarRuntimeActivation(personId)?.phase,
    "cleanup_failed",
  );
  assert.equal(persisted, true);
  releaseAiAvatarRuntimeActivation(personId, token);
});

test("a newly saved revision is not overwritten by an older loss cleanup", async () => {
  const payload = vrmPayload("4".repeat(64), 1);
  const newlySaved = vrmPayload(payload.personId, 2).settings;
  let savedEnabled = true;
  assert.equal(
    shouldPersistAiAvatarRuntimeLossDisable(
      newlySaved,
      payload.settings,
      11,
      11,
    ),
    false,
  );
  assert.equal(
    shouldPersistAiAvatarRuntimeLossDisable(
      payload.settings,
      payload.settings,
      11,
      11,
    ),
    true,
  );
  assert.equal(
    shouldPersistAiAvatarRuntimeLossDisable(
      payload.settings,
      payload.settings,
      12,
      11,
    ),
    false,
  );
  const controller = new AiAvatarRuntimeLossController();
  const result = await controller.handle(
    { mode: "vrm3d", generation: 4 },
    {
      readActive: () => ({
        mode: "vrm3d",
        generation: 4,
        payload,
      }),
      failClosed: () => undefined,
      forceDisable: async () => ({
        status: "applied",
        cleanupRequired: false,
        error: null,
      }),
      markCleanupFailed: () => undefined,
      persistDisabledIfCurrent: () => {
        if (
          shouldPersistAiAvatarRuntimeLossDisable(
            newlySaved,
            payload.settings,
            11,
            11,
          )
        ) {
          savedEnabled = false;
        }
      },
    },
  );
  assert.equal(result, true);
  assert.equal(savedEnabled, true);
});

test("an identical resave supersedes an older runtime-loss cleanup", async () => {
  const payload = vrmPayload("5".repeat(64));
  let currentActivationSequence = 22;
  const lostActivationSequence = currentActivationSequence;
  let savedEnabled = true;
  let releaseCleanup: (() => void) | undefined;
  const cleanupGate = new Promise<void>((resolve) => {
    releaseCleanup = resolve;
  });
  const operation = new AiAvatarRuntimeLossController().handle(
    { mode: "vrm3d", generation: 5 },
    {
      readActive: () => ({
        mode: "vrm3d",
        generation: 5,
        payload,
      }),
      failClosed: () => undefined,
      forceDisable: async () => {
        await cleanupGate;
        return {
          status: "applied",
          cleanupRequired: false,
          error: null,
        };
      },
      markCleanupFailed: () => undefined,
      persistDisabledIfCurrent: () => {
        if (
          shouldPersistAiAvatarRuntimeLossDisable(
            payload.settings,
            payload.settings,
            currentActivationSequence,
            lostActivationSequence,
          )
        ) {
          savedEnabled = false;
        }
      },
    },
  );

  currentActivationSequence += 1;
  releaseCleanup?.();
  assert.equal(await operation, true);
  assert.equal(savedEnabled, true);
});
