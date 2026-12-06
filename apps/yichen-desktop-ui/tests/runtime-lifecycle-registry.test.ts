import assert from "node:assert/strict";
import test from "node:test";

import { fixedModuleWindowDefinition } from "../src/modules/fixed-module-window-registry.js";
import {
  registeredComponentLifecycleSubjects,
  registeredModuleLifecycleSubjects,
  registeredRuntimeLifecycleSubjects,
  resolveModuleLifecycleRegistrationForWindowKind,
  resolveRuntimeLifecycleRegistration,
  STANDARD_COMPONENT_RUNTIME_LIFECYCLE_POLICY,
} from "../src/windows/runtime-lifecycle-registry.js";

test("generated component registrations automatically use the standard lifecycle", () => {
  const components = registeredComponentLifecycleSubjects();
  assert.deepEqual(
    components.map((registration) => registration.subjectId),
    [
      "yichen.inspiration_generator",
      "yichen.research_reader",
    ],
  );
  for (const subjectId of [
    "yichen.entry_wordbook", "yichen.journal", "yichen.music_player",
    "yichen.reader", "yichen.video_player",
  ]) {
    assert.equal(resolveRuntimeLifecycleRegistration("component", subjectId), null);
  }
  for (const registration of components) {
    assert.equal(registration.subjectKind, "component");
    assert.equal(registration.canonicalSubjectId, registration.subjectId);
    assert.deepEqual(
      registration.policy,
      STANDARD_COMPONENT_RUNTIME_LIFECYCLE_POLICY,
    );
    assert.equal(registration.fixedWindow, null);
  }
});

test("module declarations stay distinct and preserve their special lifecycle", () => {
  const browser = resolveRuntimeLifecycleRegistration(
    "module",
    "system.browser",
  );
  assert.equal(browser?.policy.executionOwner, "projection_leases");
  assert.equal(browser?.policy.closeBehavior, "freeze_reload_surface");
  assert.equal(browser?.policy.inactiveDesktopBehavior, "freeze_retain");

  const forum = resolveRuntimeLifecycleRegistration("module", "server.forum");
  assert.equal(forum?.policy.executionOwner, "projection_leases");
  assert.equal(forum?.policy.closeBehavior, "freeze_retain");

  assert.equal(
    resolveModuleLifecycleRegistrationForWindowKind("browser")?.subjectId,
    "system.browser",
  );
  assert.equal(
    resolveModuleLifecycleRegistrationForWindowKind("ai_conversation")
      ?.subjectId,
    "server.conversation",
  );
  assert.equal(
    resolveModuleLifecycleRegistrationForWindowKind("server_forum")?.subjectId,
    "server.forum",
  );
  assert.equal(
    resolveModuleLifecycleRegistrationForWindowKind("fixed_module"),
    null,
  );

  for (const subjectId of [
    "server.conversation",
    "server.beichen_chat",
    "system.ai-conversation",
    "system.ai_floating",
  ]) {
    const conversation = resolveRuntimeLifecycleRegistration(
      "module",
      subjectId,
    );
    assert.equal(conversation?.canonicalSubjectId, "server.conversation");
    assert.equal(conversation?.policy.executionOwner, "application");
    assert.equal(conversation?.policy.closeBehavior, "continue");
  }

  for (const subjectId of ["system.pixel_room", "server.pixel_room"]) {
    const pixelRoom = resolveRuntimeLifecycleRegistration("module", subjectId);
    assert.equal(pixelRoom?.canonicalSubjectId, "system.pixel_room");
    assert.equal(pixelRoom?.policy.executionOwner, "projection_leases");
    assert.equal(pixelRoom?.policy.closeBehavior, "freeze_reload_surface");
  }
});

test("component and module namespaces cannot be resolved through the wrong kind", () => {
  assert.equal(
    resolveRuntimeLifecycleRegistration("module", "yichen.research_reader"),
    null,
  );
  assert.equal(
    resolveRuntimeLifecycleRegistration("component", "system.browser"),
    null,
  );
  assert.equal(
    resolveRuntimeLifecycleRegistration("module", "system.unknown"),
    null,
  );
  assert.ok(Object.isFrozen(registeredRuntimeLifecycleSubjects()));
  assert.ok(Object.isFrozen(registeredRuntimeLifecycleSubjects()[0]));
});

test("fixed module windows are projected from the generated module declaration", () => {
  assert.deepEqual(fixedModuleWindowDefinition("system.pixel_room"), {
    moduleId: "system.pixel_room",
    title: "\u50cf\u7d20\u684c\u9762",
    minWidth: 360,
    minHeight: 260,
    rendererId: "pixel_room",
  });
  assert.deepEqual(fixedModuleWindowDefinition("server.pixel_room"), {
    moduleId: "server.pixel_room",
    title: "\u50cf\u7d20\u684c\u9762",
    minWidth: 360,
    minHeight: 260,
    rendererId: "pixel_room",
  });
  assert.equal(fixedModuleWindowDefinition("system.browser"), null);
  assert.ok(registeredModuleLifecycleSubjects().length >= 9);
});
