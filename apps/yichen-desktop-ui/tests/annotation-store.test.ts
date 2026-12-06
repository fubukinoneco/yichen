import assert from "node:assert/strict";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

import type { CommandEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { requireStandardAnnotationStoreTool } from "../src/components/component-standard-tools/annotation-store.js";

import {
  ANNOTATION_STORE_MAX_BODY_CHARS,
  createAnnotationStore,
} from "../src/tools/annotation-store/index.js";

const documentObject = {
  kind: "reader_document_sha256" as const,
  sha256: "a".repeat(64),
};

test("annotation store rejects unbound scopes before desktop IPC", () => {
  assert.throws(
    () =>
      createAnnotationStore({ componentId: "reader", instanceId: "reader-01" }),
    /annotation_store\.scope_invalid/u,
  );
  assert.throws(
    () =>
      createAnnotationStore({
        componentId: "yichen.reader",
        instanceId: "reader 01",
      }),
    /annotation_store\.scope_invalid/u,
  );
});

test("annotation store validates pages and CAS mutations before desktop IPC", async () => {
  const store = createAnnotationStore({
    componentId: "yichen.reader",
    instanceId: "reader-01",
    object: documentObject,
  });
  assert.equal(store.durability, "persistent");
  await assert.rejects(
    () => store.list({ limit: 51 }),
    /annotation_store\.page_invalid/u,
  );
  assert.throws(
    () =>
      store.upsert({
        mutationId: "mutation-01",
        expectedRevision: 0,
        recordId: "note-01",
        recordType: "note",
        anchor: { version: 1, kind: "section", index: -1 },
        body: "invalid anchor",
      }),
    /annotation_store\.anchor_invalid/u,
  );
  assert.throws(
    () =>
      store.deleteRecord({
        mutationId: "mutation-02",
        expectedRevision: 0,
        recordId: "note-01",
      }),
    /annotation_store\.revision_invalid/u,
  );
});

test("annotation body limits count Unicode code points like the durable store", async () => {
  const store = createAnnotationStore({
    componentId: "yichen.reader",
    instanceId: "reader-01",
    object: documentObject,
  });
  let forwarded: Promise<unknown> = Promise.resolve();
  assert.doesNotThrow(() => {
    forwarded = store
      .upsert({
        mutationId: "mutation-unicode-valid",
        expectedRevision: 0,
        recordId: "note-unicode-valid",
        recordType: "note",
        anchor: { version: 1, kind: "section", index: 0 },
        body: "😀".repeat(4_097),
      })
      .catch(() => undefined);
  });
  await forwarded;
  assert.throws(
    () =>
      store.upsert({
        mutationId: "mutation-unicode-too-long",
        expectedRevision: 0,
        recordId: "note-unicode-too-long",
        recordType: "note",
        anchor: { version: 1, kind: "section", index: 0 },
        body: "😀".repeat(ANNOTATION_STORE_MAX_BODY_CHARS + 1),
      }),
    /annotation_store\.record_invalid/u,
  );
});

test("local reader object identity is validated and an unbound handle cannot reach IPC", () => {
  const store = createAnnotationStore({
    componentId: "yichen.reader",
    instanceId: "reader-new",
  });
  assert.equal(store.objectScopeRequired, true);
  assert.throws(() => store.list(), /annotation_store\.object_not_ready/u);
  assert.throws(
    () =>
      store.upsert({
        mutationId: "create",
        expectedRevision: 0,
        recordId: "note-01",
        recordType: "note",
        anchor: { version: 1, kind: "section", index: 0 },
        body: "saved",
      }),
    /annotation_store\.object_not_ready/u,
  );
  assert.throws(
    () =>
      store.deleteRecord({
        mutationId: "delete",
        expectedRevision: 1,
        recordId: "note-01",
      }),
    /annotation_store\.object_not_ready/u,
  );
  for (const object of [
    { ...documentObject, sha256: "A".repeat(64) },
    { ...documentObject, sha256: "a".repeat(63) },
    { ...documentObject, sha256: "path/to/document" },
    { kind: "video_content_sha256" as const, sha256: documentObject.sha256 },
  ]) {
    assert.throws(
      () =>
        createAnnotationStore({
          componentId: "yichen.reader",
          instanceId: "reader-new",
          object,
        }),
      /annotation_store\.object_invalid/u,
    );
  }
  assert.throws(
    () =>
      createAnnotationStore({
        componentId: "yichen.unrelated",
        instanceId: "reader-new",
        object: documentObject,
      }),
    /annotation_store\.object_invalid/u,
  );
});

test("the existing authorized wrapper binds immutable content identity on all local annotation commands", async () => {
  const before = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { crypto: globalThis.crypto },
  });
  const calls: {
    command: string;
    request: CommandEnvelope<Record<string, unknown>>;
  }[] = [];
  const record = {
    record_id: "note-01",
    record_type: "note",
    anchor: { version: 1, kind: "section", index: 0 },
    body: "saved",
    created_at_unix_ms: 1,
    updated_at_unix_ms: 1,
    revision: 1,
    deleted_at_unix_ms: null,
  } as const;
  try {
    mockIPC((command, payload) => {
      const request = (
        payload as { request: CommandEnvelope<Record<string, unknown>> }
      ).request;
      calls.push({ command, request });
      return {
        protocol_version: request.protocol_version,
        trace: request.trace,
        command_id: request.command_id,
        outcome: {
          status: "succeeded",
          data:
            command === "annotation_store_list"
              ? { records: [record], next_cursor: null }
              : record,
        },
      };
    });
    const runtime = bindComponentStandardToolRequirements(
      {
        componentId: "yichen.reader",
        instanceId: "reader-new",
      } as ComponentAuthorRuntimePort,
      "yichen.reader",
      [
        {
          packageId: "yichen.annotation_store",
          featureSlices: ["annotation.cas", "annotation.records"],
        },
      ],
    );
    const unbound = requireStandardAnnotationStoreTool(runtime);
    assert.equal(typeof unbound.forObject, "function");
    assert.throws(() => unbound.list(), /annotation_store\.object_not_ready/u);
    assert.equal(calls.length, 0);
    const object = { ...documentObject };
    const store = unbound.forObject?.(object);
    assert.ok(store);
    object.sha256 = "b".repeat(64);
    assert.deepEqual((await store.list()).records, [record]);
    await store.upsert({
      mutationId: "create-note",
      expectedRevision: 0,
      recordId: "note-01",
      recordType: "note",
      anchor: record.anchor,
      body: record.body,
    });
    await store.deleteRecord({
      mutationId: "delete-note",
      expectedRevision: 1,
      recordId: "note-01",
    });
    assert.deepEqual(
      calls.map((call) => call.command),
      [
        "annotation_store_list",
        "annotation_store_upsert",
        "annotation_store_delete",
      ],
    );
    for (const { request } of calls) {
      assert.equal(request.payload.component_id, "yichen.reader");
      assert.equal(request.payload.instance_id, "reader-new");
      assert.deepEqual(request.payload.object, documentObject);
      assert.equal(request.payload.member_projection, undefined);
      assert.equal(request.payload.person_id, undefined);
    }
    const general = createAnnotationStore({
      componentId: "yichen.general",
      instanceId: "general-01",
    });
    assert.equal(general.objectScopeRequired, undefined);
    await general.list();
    assert.equal(calls.at(-1)?.request.payload.object, undefined);
  } finally {
    clearMocks();
    if (before) Object.defineProperty(globalThis, "window", before);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
