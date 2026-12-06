import assert from "node:assert/strict";
import test from "node:test";
import type { StandardTextEditorTool as ComponentTextTool } from "../src/components/component-standard-tools/text-editor.js";
import type {
  NativeOfficeDocument,
  OfficeCheckpoint,
  OfficeEditorHandle,
  OfficeOwnerPort,
  OfficeSaveResult,
} from "../src/tools/office/index.js";
import {
  copyNativeOfficeDocument,
  createOfficeSession,
  encodeNativeOfficeDocument,
  readNativeOfficeBytes,
} from "../src/tools/office/index.js";
import {
  createDeckDocument,
  DeckController,
} from "../src/tools/office/slides/controller.js";
import {
  createWorkbookDocument,
  validateWorkbookDocument,
} from "../src/tools/office/workbook/model.js";

function componentTypeRemainsRestricted(tool: ComponentTextTool) {
  // @ts-expect-error Office loaders are not part of a component's granted facade.
  void tool.loadOfficeWorkbook;
  // @ts-expect-error The complete document factory remains host-only too.
  void tool.createDocumentEditor;
}
void componentTypeRemainsRestricted;

function testOwner() {
  let stored: { document: NativeOfficeDocument; revision: string } | null =
    null;
  let checkpoint: OfficeCheckpoint | null = null;
  let writes = 0;
  const receipts = new Map<string, OfficeSaveResult>();
  const owner: OfficeOwnerPort = {
    identity: {
      ownerId: "owner-contract-test",
      workspaceId: "workspace-contract-test",
    },
    async load() {
      return stored ? structuredClone(stored) : null;
    },
    async save(request) {
      writes++;
      const previous = receipts.get(request.operationId);
      if (previous) return previous;
      const actualRevision = stored?.revision ?? null;
      const result: OfficeSaveResult =
        actualRevision === request.expectedRevision
          ? {
              status: "saved",
              operationId: request.operationId,
              revision: String(writes),
            }
          : {
              status: "conflict",
              operationId: request.operationId,
              actualRevision,
            };
      if (result.status === "saved")
        stored = {
          document: structuredClone(request.document),
          revision: result.revision,
        };
      receipts.set(request.operationId, result);
      return result;
    },
    async queryOperation(id) {
      return receipts.get(id) ?? { status: "not_found", operationId: id };
    },
    async checkpoint(value) {
      if (!checkpoint || checkpoint.generation <= value.generation)
        checkpoint = structuredClone(value);
    },
    async loadCheckpoint() {
      return checkpoint ? structuredClone(checkpoint) : null;
    },
    async clearCheckpoint(_id, through) {
      if (checkpoint && checkpoint.generation <= through) checkpoint = null;
    },
  };
  return { owner, writes: () => writes };
}

function headlessDeck(): OfficeEditorHandle<"deck"> & { unmounts: number } {
  const controller = new DeckController(
    createDeckDocument("deck-contract", "Original"),
  );
  return {
    kind: "deck",
    unmounts: 0,
    mount() {},
    unmount() {
      this.unmounts++;
    },
    read: () => controller.read(),
    rename: (title) => controller.rename(title),
    flush: () => controller.flush(),
    getState: () => controller.getState(),
    subscribe: (listener) =>
      controller.subscribe(() => listener(controller.getState())),
    setReadOnly: (value) => controller.setReadOnly(value),
    setPresentation: (value) => controller.setReadOnly(value === "read"),
    undo: () => controller.undo(),
    redo: () => controller.redo(),
    acknowledgeSaved: (value) => controller.acknowledgeSaved(value),
    dispose: () => controller.dispose(),
  };
}

test("production native codec preserves unknown-version bytes and copies only settled typed data", () => {
  const workbook = createWorkbookDocument({
    id: "book-one",
    title: "Original book",
  });
  workbook.model.sheets["sheet-1"]!.cellData = {
    0: { 0: { v: "nonempty", t: 1 } },
  };
  const copied = copyNativeOfficeDocument(workbook, {
    id: "book-copy",
    title: "Copied book",
  });
  assert.equal(copied.id, "book-copy");
  assert.equal(copied.model.id, "book-copy");
  assert.equal(copied.title, "Copied book");
  assert.equal(copied.model.name, "Copied book");
  assert.deepEqual(copied.model.sheetOrder, workbook.model.sheetOrder);
  assert.deepEqual(validateWorkbookDocument(copied), []);
  copied.model.sheets["sheet-1"]!.cellData![0]![0]!.v = "new copy value";
  assert.equal(
    workbook.model.sheets["sheet-1"]!.cellData![0]![0]!.v,
    "nonempty",
  );
  const read = readNativeOfficeBytes(encodeNativeOfficeDocument(copied));
  assert.equal(read.status, "opened");
  const unknown = new TextEncoder().encode(
    JSON.stringify({ ...workbook, formatVersion: 25 }),
  );
  const rejected = readNativeOfficeBytes(unknown);
  assert.equal(rejected.status, "rejected");
  if (rejected.status === "rejected")
    assert.deepEqual(rejected.originalBytes, unknown);
});

test("production deck rename uses the existing undo authority and remains read-only aware", async () => {
  const editor = headlessDeck();
  editor.rename("Renamed");
  assert.equal(editor.read().title, "Renamed");
  assert.equal(editor.getState().dirty, true);
  assert.equal(editor.getState().canUndo, true);
  await editor.undo();
  assert.equal(editor.read().title, "Original");
  await editor.redo();
  assert.equal((await editor.flush()).document.title, "Renamed");
  const before = editor.getState().generation;
  editor.rename("Renamed");
  assert.equal(editor.getState().generation, before);
  editor.setReadOnly(true);
  assert.throws(() => editor.rename("Forbidden"), /read_only/);
  editor.dispose();
});

test("default save still rejects a read-only editor without calling the owner", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Admitted edit");
  editor.setReadOnly(true);
  await assert.rejects(
    createOfficeSession(editor, fixture.owner, null).save(),
    /office.read_only/,
  );
  assert.equal(fixture.writes(), 0);
  assert.equal(editor.getState().dirty, true);
});

test("a host-authorized accepted save continues after its view becomes read-only and closes", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Accepted owner work");
  let entered!: () => void, release!: () => void;
  const started = new Promise<void>((resolve) => {
    entered = resolve;
  });
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async save(request) {
      entered();
      await gate;
      return fixture.owner.save(request);
    },
  };
  const session = createOfficeSession(editor, owner, null, {
    canSave: () => true,
  });
  const saving = session.save();
  await started;
  editor.setReadOnly(true);
  session.closeView();
  release();
  assert.equal((await saving).status, "saved");
  assert.equal(editor.getState().readOnly, true);
  assert.equal(editor.getState().disposed, false);
  assert.equal(editor.getState().dirty, false);
  assert.equal(editor.unmounts, 1);
  assert.equal(
    (await fixture.owner.load("deck-contract"))?.document.title,
    "Accepted owner work",
  );
});

test("writer revocation during input flush blocks save and checkpoint before native writes", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Pending flush");
  let allowed = true,
    release!: () => void,
    entered!: () => void;
  const started = new Promise<void>((resolve) => {
    entered = resolve;
  });
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const flush = editor.flush;
  editor.flush = async () => {
    entered();
    await gate;
    return flush();
  };
  const session = createOfficeSession(editor, fixture.owner, null, {
    canSave: () => allowed,
  });
  const saving = session.save();
  await started;
  allowed = false;
  release();
  await assert.rejects(saving, /office.write_not_authorized/);
  await assert.rejects(session.checkpoint(), /office.write_not_authorized/);
  assert.equal(fixture.writes(), 0);
  assert.equal(editor.getState().dirty, true);
});

test("host policy is not a substitute for backend authorization and cannot retry a revoked write", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Unsaved source");
  let allowed = true,
    attempts = 0;
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async save() {
      attempts++;
      throw new Error("native.permission_denied");
    },
  };
  const session = createOfficeSession(editor, owner, null, {
    canSave: () => allowed,
  });
  await assert.rejects(session.save(), /native.permission_denied/);
  assert.equal(session.getState().status, "uncertain");
  allowed = false;
  await assert.rejects(session.recoverPending(), /office.write_not_authorized/);
  assert.equal(attempts, 1);
  assert.equal(editor.getState().dirty, true);
  assert.equal(await fixture.owner.load("deck-contract"), null);
});

test("only a verified staging receipt resumes the same immutable save and does not clear newer edits", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Staged immutable value");
  const requests: Parameters<OfficeOwnerPort["save"]>[0][] = [];
  let first = true;
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async save(request) {
      requests.push(structuredClone(request));
      if (first) {
        first = false;
        return { status: "unknown", operationId: request.operationId };
      }
      return fixture.owner.save(request);
    },
    async queryOperation(operationId) {
      return { status: "staging", operationId };
    },
  };
  const session = createOfficeSession(editor, owner, null, {
    canSave: () => true,
  });
  assert.equal((await session.save()).status, "unknown");
  editor.rename("Later live edit");
  assert.equal((await session.recoverPending())?.status, "saved");
  assert.equal(requests.length, 2);
  assert.deepEqual(requests[1], requests[0]);
  assert.equal(
    (await fixture.owner.load("deck-contract"))?.document.title,
    "Staged immutable value",
  );
  assert.equal(editor.read().title, "Later live edit");
  assert.equal(editor.getState().dirty, true);
});

test("effect-uncertain receipts remain pending and never become a retryable not-found", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Uncertain value");
  let attempts = 0;
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async save(request) {
      attempts++;
      return { status: "unknown", operationId: request.operationId };
    },
    async queryOperation(operationId) {
      return { status: "unknown", operationId };
    },
  };
  const session = createOfficeSession(editor, owner, null, {
    canSave: () => true,
  });
  await session.save();
  assert.equal((await session.recoverPending())?.status, "unknown");
  assert.equal(attempts, 1);
  assert.equal(session.getState().status, "uncertain");
  assert.equal(editor.getState().dirty, true);
  assert.ok(await fixture.owner.loadCheckpoint("deck-contract"));
});

test("a mismatched query receipt cannot make a pending operation retryable", async () => {
  for (const status of ["not_found", "staging"] as const) {
    const fixture = testOwner(),
      editor = headlessDeck();
    editor.rename("Pending original");
    let attempts = 0;
    const owner: OfficeOwnerPort = {
      ...fixture.owner,
      async save(request) {
        attempts++;
        return { status: "unknown", operationId: request.operationId };
      },
      async queryOperation() {
        return { status, operationId: "different-operation" };
      },
    };
    const session = createOfficeSession(editor, owner, null);
    await session.save();
    const originalOperationId = session.getState().pendingOperationId;
    await assert.rejects(
      session.recoverPending(),
      /office.receipt_identity_mismatch/,
    );
    assert.equal(attempts, 1);
    assert.equal(session.getState().pendingOperationId, originalOperationId);
    assert.equal(session.getState().status, "uncertain");
    assert.equal(editor.getState().dirty, true);
  }
});

test("source sessions explicitly disable durable checkpoints without faking backup or changing save authority", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Source change");
  let checkpointCalls = 0;
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async checkpoint() {
      checkpointCalls++;
      throw new Error("checkpoint unsupported");
    },
    async loadCheckpoint() {
      checkpointCalls++;
      throw new Error("checkpoint unsupported");
    },
    async clearCheckpoint() {
      checkpointCalls++;
      throw new Error("checkpoint unsupported");
    },
  };
  const session = createOfficeSession(editor, owner, null, {
    canSave: () => true,
    durableCheckpoint: false,
  });
  assert.equal((await session.save()).status, "saved");
  assert.equal(checkpointCalls, 0);
  await assert.rejects(session.checkpoint(), /office.checkpoint_unsupported/);
  assert.equal(checkpointCalls, 0);
  assert.equal(editor.getState().dirty, false);
  assert.throws(
    () =>
      createOfficeSession(editor, owner, null, {
        durableCheckpoint: false,
        checkpoint: {
          document: editor.read(),
          generation: editor.getState().generation,
          baseRevision: null,
        },
      }),
    /office.checkpoint_unsupported/,
  );
});

test("library sessions keep real durable checkpoint writes enabled by default", async () => {
  const fixture = testOwner(),
    editor = headlessDeck();
  editor.rename("Library change");
  let puts = 0,
    clears = 0;
  const owner: OfficeOwnerPort = {
    ...fixture.owner,
    async checkpoint(value) {
      puts++;
      return fixture.owner.checkpoint(value);
    },
    async clearCheckpoint(id, through) {
      clears++;
      return fixture.owner.clearCheckpoint(id, through);
    },
  };
  assert.equal(
    (await createOfficeSession(editor, owner, null).save()).status,
    "saved",
  );
  assert.equal(puts, 1);
  assert.equal(clears, 1);
  assert.equal(await fixture.owner.loadCheckpoint("deck-contract"), null);
});
