import assert from "node:assert/strict";
import test, { after } from "node:test";
import { build, stop } from "esbuild";
import { fileURLToPath } from "node:url";

after(() => stop());
const root = fileURLToPath(new URL("../src/", import.meta.url));
const built = await build({ stdin: { contents: [
  "export * as documents from './tools/component-user-data/document-store.ts';",
  "export * as contract from './components/component-local-bundle-contract.ts';",
  "export * as broker from './components/component-local-bundle-document-broker.ts';",
  "export * as privateBroker from './components/component-local-bundle-private-broker.ts';",
  "export * as client from './components/component-local-bundle-rpc-client.ts';",
  "export * as userData from './components/component-local-bundle-user-data.ts';",
  "export * as authority from './components/component-standard-tool-authority.ts';",
  "export * as raw from '../../yichen-remote-client/frontend/src/component-author-port.ts';",
  "export * as remoteFiles from '../../yichen-remote-client/frontend/src/component-tools/staged-file-runtime.ts';",
  "export * as bytes from './tools/component-user-data/bounded-rpc-transfer.ts';",
  "export * as namespaces from './components/component-local-bundle-namespace-guard.ts';",
  "export * as resourceSave from './components/component-local-bundle-resource-save.ts';",
  "export * as ownerRaw from './components/component-local-bundle-owner-broker.ts';",
  "export * as ownerProxy from './components/component-local-bundle-owner.ts';",
  "export * as originalOwner from './platform/private-tool-owner-runtime.ts';",
].join("\n"), resolveDir: root, loader: "ts" }, bundle: true, write: false, platform: "node", format: "esm", target: "es2022", metafile: true });
const modules = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const { documents, contract, broker, privateBroker, client, userData, authority, raw, remoteFiles, bytes: transfer, namespaces, resourceSave,
  ownerRaw, ownerProxy, originalOwner } = modules;
const tick = () => new Promise(resolve => setImmediate(resolve));

function fixture({ ownerDelete = true } = {}) {
  const namespaces = new Map();
  let next = 0;
  let current = true;
  const ownerFailures = new Map();
  const ownerProofs = new Map();
  const get = namespace => {
    let entry = namespaces.get(namespace);
    if (entry !== undefined) return entry;
    const files = new Map();
    let writes = 0;
    let hook;
    let deleteHook;
    const port = {
      read: async path => files.has(path) ? new Uint8Array(files.get(path)) : null,
      atomicReplace: async (path, bytes) => {
        writes += 1; files.set(path, Uint8Array.from(bytes));
        await hook?.(path, bytes);
      },
      list: async path => [...files].filter(([name]) => name.startsWith(`${path}/`)).map(([name, bytes]) => ({
        name: name.slice(path.length + 1), kind: "file", size_bytes: bytes.length,
      })),
      delete: async path => { await deleteHook?.(path); files.delete(path); },
    };
    const store = documents.createUserDataDocumentStore(port);
    entry = { files, port, store, writes: () => writes, hook: value => { hook = value; }, deleteHook: value => { deleteHook = value; } };
    namespaces.set(namespace, entry);
    return entry;
  };
  const bridge = broker.createLocalComponentDocumentBroker({
    store: namespace => get(namespace).store,
    path: async namespace => `instances/captured/${namespace}`,
    verifyOwner: async ownerRef => {
      assert.ok(["captured-owner", "other-owner"].includes(ownerRef));
      ownerProofs.set(ownerRef, (ownerProofs.get(ownerRef) ?? 0) + 1);
      if (ownerFailures.has(ownerRef)) throw ownerFailures.get(ownerRef);
    },
    operate: (namespace, owner, work) => {
      assert.ok(["captured-owner", "other-owner"].includes(owner.owner_ref));
      const { delete: remove, ...readonlyDelete } = get(namespace).port;
      return documents.runUserDataDocumentStoreOperation(get(namespace).store,
        ownerDelete ? { ...readonlyDelete, delete: remove } : readonlyDelete, work);
    },
  }, () => current, () => `ref-${++next}`);
  const rpc = { call: (method, args) => bridge.dispatch(method, args) };
  const documentClient = client.createLocalComponentBundleRpcClient(rpc, () => assert.fail("no private owner in this document fixture")).documents;
  const runtime = { componentId: "test.local", instanceId: "captured-instance", acquireInstanceService() {} };
  authority.bindComponentStandardToolRequirements(runtime, runtime.componentId, [{ packageId: "yichen.component_user_data",
    featureSlices: ["user_data.atomic_replace", "user_data.delete", "user_data.list", "user_data.read"] }]);
  contract.bindLocalComponentBundleTools({ runtime, documents: documentClient, userData: {}, workbench: {} });
  return { bridge, get, runtime, documents: documentClient, ownerProofs,
    failOwner: (ownerRef, error) => { if (error === undefined) ownerFailures.delete(ownerRef); else ownerFailures.set(ownerRef, error); },
    interrupt: () => { current = false; } };
}

test("local document proxy shares the original writer and releases completed transfer bytes across repeated saves", async () => {
  const f = fixture();
  const store = userData.createComponentUserDataDocumentStore(f.runtime, "main");
  assert.equal(userData.createComponentUserDataDocumentStore(f.runtime, "main"), store);
  const body = new Uint8Array(512 * 1024 + 19).fill(141);
  for (let revision = 0; revision < 7; revision += 1) {
    body[0] = revision;
    const saved = await store.save(revision, body);
    assert.equal(saved.revision, revision + 1);
    assert.deepEqual(saved.bytes, body);
  }
  assert.equal((await f.get("main").store.load()).revision, 7);
  assert.equal(await userData.componentUserDataDocumentRelativePath(f.runtime, "main"), "instances/captured/main");
  await f.bridge.retire();
});

test("cross-realm operation retains one original store queue but never blocks a different namespace", async () => {
  const f = fixture();
  const operation = await f.documents.beginOperation("main", { owner_ref: "captured-owner", resource_ref: "target", port_kind: "component" });
  let directFinished = false;
  const direct = f.get("main").store.save(0, new Uint8Array([7])).then(() => { directFinished = true; });
  await tick(); assert.equal(directFinished, false);
  const another = userData.createComponentUserDataDocumentStore(f.runtime, "another");
  assert.equal((await another.save(0, new Uint8Array([3]))).revision, 1);
  const view = await f.documents.load({ namespace: "main", operation_ref: operation });
  assert.equal(view.revision, 0);
  await f.documents.releaseResult(view.result_ref);
  await assert.rejects(f.documents.load({ namespace: "another", operation_ref: operation }), /document_operation_retired/u);
  await f.documents.endOperation(operation); await direct;
  assert.equal(directFinished, true);
  await f.bridge.retire();
});

test("same save after an uncertain reply only reads back and cannot publish twice", async () => {
  const f = fixture();
  const bytes = new Uint8Array([9, 8, 7]);
  const entry = f.get("target");
  let failed = false;
  entry.hook(path => { if (path.startsWith("head-") && !failed) { failed = true; throw new Error("synthetic post-publication reply loss"); } });
  const begin = await f.documents.beginSave({ namespace: "target", call_id: "one-original-save", expected_revision: 0,
    size_bytes: bytes.length, sha256: await contract.localComponentSha256(bytes) });
  await f.documents.appendSave(begin.stage_ref, 0, [...bytes]);
  await assert.rejects(f.documents.commitSave(begin.stage_ref), /synthetic post-publication reply loss/u);
  const writes = entry.writes();
  const confirmed = await f.documents.commitSave(begin.stage_ref);
  assert.equal(confirmed.revision, 1);
  assert.equal(entry.writes(), writes);
  await f.documents.releaseResult(confirmed.result_ref);
  await f.documents.releaseSave(begin.stage_ref);
  await f.bridge.retire();
});

test("author realm retirement waits for admitted I/O without undoing bytes or calling it no effect", async () => {
  const f = fixture();
  const operation = await f.documents.beginOperation("main", { owner_ref: "captured-owner", resource_ref: "target", port_kind: "component" });
  let allow;
  const gate = new Promise(resolve => { allow = resolve; });
  let entered;
  const writing = new Promise(resolve => { entered = resolve; });
  f.get("main").hook(async path => { if (path.startsWith("head-")) { entered(); await gate; } });
  const bytes = new Uint8Array([1, 2]);
  const stage = await f.documents.beginSave({ namespace: "main", operation_ref: operation, call_id: "live-write",
    expected_revision: 0, size_bytes: bytes.length, sha256: await contract.localComponentSha256(bytes) });
  await f.documents.appendSave(stage.stage_ref, 0, [...bytes]);
  const commit = f.documents.commitSave(stage.stage_ref);
  const rejected = assert.rejects(commit, /port_retired/u);
  await writing;
  let retired = false;
  const retirement = f.bridge.retire().then(() => { retired = true; });
  await tick(); assert.equal(retired, false);
  allow(); await rejected; await retirement;
  assert.deepEqual((await f.get("main").store.load()).bytes, bytes);
  const fresh = fixture();
  assert.equal((await userData.createComponentUserDataDocumentStore(fresh.runtime, "fresh").save(0, new Uint8Array([4]))).revision, 1);
  await fresh.bridge.retire();
});

function privateFixture() {
  let originalPreparations = 0;
  let receiptReads = 0;
  let submissions = 0;
  let generation = 1;
  let verificationFailure;
  const captured = new Map();
  const events = [];
  const interrupted = () => Object.assign(new Error("llm.workbench.task_interrupted_by_restart"), { code: "llm.workbench.task_interrupted_by_restart" });
  const createTask = key => {
    const capturedGeneration = generation;
    const listeners = new Set();
    const loanId = `native-loan-${originalPreparations}`;
    const snapshot = { loan_id: loanId, native_phase: "borrowed", root: null, attempts: [] };
    const verify = async () => {
      if (capturedGeneration !== generation) throw interrupted();
      if (verificationFailure !== undefined) throw verificationFailure;
    };
    const task = { loanId, status: () => snapshot, refresh: async () => { await verify(); return snapshot; }, verifySession: verify,
      subscribeInterruption: listener => { listeners.add(listener); return () => listeners.delete(listener); },
      submit: async () => { await verify(); submissions += 1; return { disposition: "admitted" }; },
      reconcile: async () => null, releaseUnused: async () => {} };
    captured.set(key, { task, listeners });
    return task;
  };
  const b = privateBroker.createLocalComponentPrivateBroker({
    tools: {
      prepare: async request => { originalPreparations += 1; return createTask(request.caller_idempotency_key); },
      recoverPrepare: async key => { const task = captured.get(key).task; await task.verifySession(); receiptReads += 1; return task; }, releaseUnused: async () => {},
    },
    isCurrent: () => true,
    withRaw: namespaces.createLocalComponentNamespaceGuard().withRaw,
    notify: event => events.push(event),
  });
  return { b, events, counts: () => ({ originalPreparations, receiptReads, submissions }),
    failVerification: value => { verificationFailure = value; },
    interrupt: () => { generation += 1; for (const entry of captured.values()) for (const listener of entry.listeners) listener("llm.workbench.task_interrupted_by_restart"); } };
}
const declaration = { caller_idempotency_key: "one-prepare", module_ref: "installed-worker", declaration: { schema_version: "1.0", packages: [] } };

test("U51 preparation receipt query stays within its original live pre-submit handle", async () => {
  const f = privateFixture();
  const prepared = await f.b.dispatch("privatePrepare", { request: declaration });
  assert.deepEqual(await f.b.dispatch("privateRecoverPrepare", { caller_idempotency_key: declaration.caller_idempotency_key }), prepared);
  assert.deepEqual(f.counts(), { originalPreparations: 1, receiptReads: 1, submissions: 0 });
  await f.b.dispatch("privateSubmit", { handle_ref: prepared.handle_ref,
    request: { caller_idempotency_key: "submit-one", goal: "synthetic", acceptance_contract: {} } });
  await assert.rejects(f.b.dispatch("privateRecoverPrepare", { caller_idempotency_key: declaration.caller_idempotency_key }), /query_not_allowed/u);
  await assert.rejects(f.b.dispatch("privatePrepare", { request: declaration }), /query_not_allowed/u);
  assert.deepEqual(f.counts(), { originalPreparations: 1, receiptReads: 1, submissions: 1 });
  await f.b.retire();
});

test("real-session interruption rejects old preparation and never queries, resubmits or re-registers it", async () => {
  const f = privateFixture();
  await f.b.dispatch("privatePrepare", { request: declaration });
  f.interrupt();
  await assert.rejects(f.b.dispatch("privateRecoverPrepare", { caller_idempotency_key: declaration.caller_idempotency_key }), /task_interrupted_by_restart/u);
  assert.deepEqual(f.counts(), { originalPreparations: 1, receiptReads: 0, submissions: 0 });
  await f.b.retire();
});

test("local broker rejects inline handlers, cross-broker refs and measurement authority fields", async () => {
  const first = privateFixture(), second = privateFixture();
  await assert.rejects(first.b.dispatch("privatePrepare", { request: { ...declaration, handlers: [] } }), /private_request_invalid/u);
  const prepared = await first.b.dispatch("privatePrepare", { request: declaration });
  await assert.rejects(second.b.dispatch("privateRefresh", { handle_ref: prepared.handle_ref }), /private_handle_retired/u);
  await assert.rejects(first.b.dispatch("privateSettle", { handle_ref: prepared.handle_ref, authority_token: "forged" }), /private_method_unsupported/u);
  await assert.rejects(first.b.dispatch("privateSubmit", { handle_ref: prepared.handle_ref,
    request: { caller_idempotency_key: "one", goal: "test", acceptance_contract: {}, loan_id: "another" } }), /private_request_invalid/u);
  await first.b.retire(); await second.b.retire();
});

test("native-proven interruption retires only the old loan while a fresh loan uses the same canonical broker", async () => {
  const f = privateFixture();
  const old = await f.b.dispatch("privatePrepare", { request: declaration });
  f.interrupt();
  assert.deepEqual(f.events, [{ kind: "private_task_interrupted", handle_ref: old.handle_ref, code: "llm.workbench.task_interrupted_by_restart" }]);
  await assert.rejects(f.b.dispatch("privateVerifySession", { handle_ref: old.handle_ref }), /task_interrupted_by_restart/u);
  await assert.rejects(f.b.dispatch("privateSubmit", { handle_ref: old.handle_ref,
    request: { caller_idempotency_key: "never-replay", goal: "old", acceptance_contract: {} } }), /task_interrupted_by_restart/u);
  const fresh = await f.b.dispatch("privatePrepare", { request: { ...declaration, caller_idempotency_key: "fresh-original-prepare" } });
  assert.notEqual(fresh.handle_ref, old.handle_ref);
  await f.b.dispatch("privateVerifySession", { handle_ref: fresh.handle_ref });
  assert.deepEqual(f.counts(), { originalPreparations: 2, receiptReads: 0, submissions: 0 });
  await f.b.retire();
});

test("ordinary status errors and matching message text never become native interruption proof", async () => {
  const f = privateFixture();
  const prepared = await f.b.dispatch("privatePrepare", { request: declaration });
  for (const error of [new Error("llm.workbench.task_interrupted_by_restart"),
    Object.assign(new Error("request timeout"), { code: "remote.request_timeout" }),
    Object.assign(new Error("task not found"), { code: "llm.workbench.task_not_found" })]) {
    f.failVerification(error);
    await assert.rejects(f.b.dispatch("privateVerifySession", { handle_ref: prepared.handle_ref }), failure => failure === error);
    assert.equal(f.events.length, 0);
    f.failVerification(undefined);
    await f.b.dispatch("privateVerifySession", { handle_ref: prepared.handle_ref });
  }
  assert.deepEqual(f.counts(), { originalPreparations: 1, receiptReads: 0, submissions: 0 });
  await f.b.retire();
});

test("private descriptors use only native-captured roots with loan proof before and after their projection", async () => {
  const order = [];
  const prefix = Array.from({ length: 13 }, () => "a".repeat(70)).join("/");
  const projection = Array.from({ length: 32 }, (_, index) => ({ resource_ref: `actual-${index}`, kind: "directory",
    relative_path: `${prefix}/root-${index}`, operations: ["read", "list", "atomic_replace", "delete"] }));
  const snapshot = { loan_id: "native-projected-loan", native_phase: "borrowed", root: null, attempts: [] };
  const task = { loanId: snapshot.loan_id, owner: { subscribe: async () => () => {} },
    get capturedOwnerResources() { order.push("projection"); return projection; },
    status: () => snapshot, verifySession: async () => { order.push("native-loan-proof"); },
    subscribeInterruption: () => () => {}, refresh: async () => snapshot, releaseUnused: async () => {} };
  const b = privateBroker.createLocalComponentPrivateBroker({ isCurrent: () => true,
    tools: { prepare: async () => task }, withRaw: namespaces.createLocalComponentNamespaceGuard().withRaw, notify: () => {} });
  const descriptor = await b.dispatch("privatePrepare", { request: { ...declaration,
    owner_resources: [{ resource_ref: "forged", kind: "directory", relative_path: "not-the-captured-root", operations: ["delete"] }] } });
  assert.deepEqual(descriptor.owner_resources, projection);
  assert.deepEqual(order, ["native-loan-proof", "projection", "native-loan-proof"]);
  const wireBytes = new TextEncoder().encode(JSON.stringify(descriptor)).length;
  assert.ok(wireBytes > 32 * 1024);
  assert.ok(wireBytes < 262_144);
  const rpc = { call: (method, args) => b.dispatch(method, args), subscribeEvents: () => () => {} };
  const remoteClient = client.createLocalComponentBundleRpcClient(rpc, ownerProxy.createLocalComponentOwnerProxy);
  const handle = await remoteClient.workbench({}).privateTools.prepare({ ...declaration,
    owner_resources: [{ resource_ref: "forged", kind: "directory", relative_path: "not-the-captured-root", operations: ["delete"] }] });
  assert.equal(handle.capturedOwnerResources.length, 32);
  assert.throws(() => handle.owner.resourcePort("forged"), /owner_resource_unavailable/u);
  assert.equal(typeof handle.owner.resourcePort("actual-31").delete, "function");
  remoteClient.dispose(); await b.retire();
});

test("owner metadata is not projected when the original native-captured field is absent", async () => {
  const snapshot = { loan_id: "missing-capture", native_phase: "borrowed", root: null, attempts: [] };
  const b = privateBroker.createLocalComponentPrivateBroker({ isCurrent: () => true,
    tools: { prepare: async () => ({ loanId: snapshot.loan_id, owner: { subscribe: async () => () => {} },
      verifySession: async () => {}, subscribeInterruption: () => () => {}, status: () => snapshot }) },
    withRaw: namespaces.createLocalComponentNamespaceGuard().withRaw, notify: () => {} });
  await assert.rejects(b.dispatch("privatePrepare", { request: { ...declaration,
    owner_resources: [{ resource_ref: "requested-only", kind: "directory", relative_path: "requested", operations: ["delete"] }] } }), /private_capture_unavailable/u);
  await b.retire();
});

async function documentStage(f, namespace, operationRef, callId, body) {
  const stage = await f.documents.beginSave({ namespace, ...(operationRef === undefined ? {} : { operation_ref: operationRef }),
    call_id: callId, expected_revision: 0, size_bytes: body.length, sha256: await contract.localComponentSha256(body) });
  for (let offset = 0; offset < body.length; offset += contract.LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES)
    await f.documents.appendSave(stage.stage_ref, offset, [...body.subarray(offset, offset + contract.LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES)]);
  return stage.stage_ref;
}

test("native owner interruption drains admitted document I/O before releasing the original tail without republishing late results", async () => {
  const f = fixture();
  let entered;
  let finish;
  const writing = new Promise(resolve => { entered = resolve; });
  let first = true;
  f.get("main").hook(async () => { if (first) { first = false; entered(); await new Promise(resolve => { finish = resolve; }); } });
  const operation = await f.documents.beginOperation("main", { owner_ref: "captured-owner", resource_ref: "main", port_kind: "component" });
  const body = Uint8Array.from({ length: 64 * 1024 }, (_, index) => index % 251);
  const stage = await documentStage(f, "main", operation, "old-owner-write", body);
  const committing = f.documents.commitSave(stage);
  const rejected = assert.rejects(committing, /document_operation_retired/u);
  await writing;
  let drained = false;
  const interruption = f.bridge.interruptOwner("captured-owner").then(() => { drained = true; });
  await tick(); assert.equal(drained, false);
  const fresh = userData.createComponentUserDataDocumentStore(f.runtime, "fresh");
  assert.equal((await fresh.save(0, new Uint8Array([9]))).revision, 1);
  assert.equal(f.ownerProofs.size, 0);
  const other = await f.documents.beginOperation("other", { owner_ref: "other-owner", resource_ref: "other", port_kind: "component" });
  const otherResult = await f.documents.load({ namespace: "other", operation_ref: other });
  assert.equal(otherResult.revision, 0);
  await f.documents.releaseResult(otherResult.result_ref);
  finish(); await rejected; await interruption;
  assert.equal(drained, true);
  assert.equal((await f.get("main").store.load()).revision, 1);
  f.get("main").hook(undefined);
  const replacement = await f.documents.beginOperation("main", { owner_ref: "other-owner", resource_ref: "main", port_kind: "component" });
  const readback = await f.documents.load({ namespace: "main", operation_ref: replacement });
  assert.equal(readback.revision, 1);
  await f.documents.releaseResult(readback.result_ref);
  await f.documents.endOperation(replacement); await f.documents.endOperation(other);
  await f.bridge.retire();
});

test("owner document cache retirement preserves other owners and frees only old transport stages for fresh work", async () => {
  const f = fixture();
  await userData.createComponentUserDataDocumentStore(f.runtime, "main").save(0, new Uint8Array([1]));
  await userData.createComponentUserDataDocumentStore(f.runtime, "other").save(0, new Uint8Array([2]));
  const one = await f.documents.beginOperation("main", { owner_ref: "captured-owner", resource_ref: "main", port_kind: "component" });
  const two = await f.documents.beginOperation("other", { owner_ref: "other-owner", resource_ref: "other", port_kind: "component" });
  const first = await f.documents.load({ namespace: "main", operation_ref: one });
  const second = await f.documents.load({ namespace: "other", operation_ref: two });
  const oldStages = [];
  for (let index = 0; index < 4; index += 1) oldStages.push(await documentStage(f, "main", one, `old-cache-${index}`, new Uint8Array([3])));
  await f.bridge.interruptOwner("captured-owner");
  await assert.rejects(f.documents.readResult(first.result_ref, 0), /document_result_invalid/u);
  for (const ref of oldStages) await assert.rejects(f.documents.commitSave(ref), /document_stage_invalid/u);
  assert.deepEqual((await f.documents.readResult(second.result_ref, 0)).bytes, [2]);
  assert.equal(f.ownerProofs.get("other-owner"), 4);
  for (let index = 0; index < 4; index += 1) await documentStage(f, "fresh", undefined, `fresh-cache-${index}`, new Uint8Array([4]));
  assert.equal((await f.get("main").store.load()).revision, 1);
  await f.documents.releaseResult(second.result_ref); await f.documents.endOperation(two);
  await f.bridge.retire();
});

test("ordinary owner proof timeouts do not close document operations and cached chunks recheck the original loan", async () => {
  const f = fixture();
  await userData.createComponentUserDataDocumentStore(f.runtime, "main").save(0, new Uint8Array([5]));
  const operation = await f.documents.beginOperation("main", { owner_ref: "captured-owner", resource_ref: "main", port_kind: "component" });
  const reference = await f.documents.load({ namespace: "main", operation_ref: operation });
  const timeout = Object.assign(new Error("ordinary status timeout"), { code: "remote.request_timeout" });
  f.failOwner("captured-owner", timeout);
  await assert.rejects(f.documents.readResult(reference.result_ref, 0), error => error === timeout);
  f.failOwner("captured-owner", undefined);
  assert.deepEqual((await f.documents.readResult(reference.result_ref, 0)).bytes, [5]);
  assert.equal(f.ownerProofs.get("captured-owner"), 5);
  await f.documents.releaseResult(reference.result_ref); await f.documents.endOperation(operation);
  await f.bridge.retire();
});

test("local extensions share the original eight physical RPC slots with standard component calls", async () => {
  const sent = [];
  const port = raw.createComponentAuthorPort({ componentId: "test.local", instanceId: "local-instance", workspaceId: "workspace",
    rendererId: "test.renderer", viewportStyleId: "test.default", portId: "captured-port" }, body => sent.push(JSON.parse(body)),
    rpc => ({ document: () => rpc.call("documentPath", { namespace: "main" }) }));
  const pending = [port.extension.document(), ...Array.from({ length: 7 }, () => port.backend.status("local-instance"))];
  await assert.rejects(port.backend.status("local-instance"), /control_busy/u);
  assert.deepEqual(sent.map(item => item.request_id), Array.from({ length: 8 }, (_, index) => `r${index + 1}`));
  for (const message of sent) port.receive({ request_id: message.request_id, ok: true, value: null });
  await Promise.all(pending); port.dispose();
});

test("remote export compatibility does not grant the local resource-data destination", async () => {
  await assert.rejects(remoteFiles.saveComponentSystemResourceFile({}, { component_id: "test.local", instance_id: "instance" }), /component.tool_unsupported/u);
  assert.throws(() => remoteFiles.saveSystemResourceFile({}), /component.tool_scope_required/u);
  for (const input of Object.keys(built.metafile.inputs)) assert.doesNotMatch(input.replaceAll("\\", "/"), /@tauri-apps|\/platform\/ipc-client\./u);
});

test("document garbage collection uses only the active original operation and leaves unknown chunks intact", async () => {
  const f = fixture();
  const store = userData.createComponentUserDataDocumentStore(f.runtime, "main");
  f.get("main").deleteHook(() => { throw new Error("synthetic automatic cleanup deferred until owner readback"); });
  await store.save(0, new Uint8Array([1]));
  await store.save(1, new Uint8Array([2]));
  await store.save(2, new Uint8Array([3]));
  f.get("main").deleteHook(undefined);
  const unknown = new Uint8Array([99]);
  const unknownPath = `chunks/${await contract.localComponentSha256(unknown)}.bin`;
  f.get("main").files.set(unknownPath, unknown);
  await assert.rejects(userData.collectUserDataDocumentOperationGarbage(store), /operation_required/u);
  const marker = {};
  contract.markLocalComponentOwnerPort(marker, { owner_ref: "captured-owner", resource_ref: "target", port_kind: "component" });
  let expired;
  const collected = await userData.withComponentUserDataDocumentOperation(f.runtime, "main", marker, async operation => {
    expired = operation;
    return userData.collectUserDataDocumentOperationGarbage(operation);
  });
  assert.equal(collected.status, "completed");
  assert.equal(collected.deleted, 1);
  assert.deepEqual(f.get("main").files.get(unknownPath), unknown);
  await assert.rejects(userData.collectUserDataDocumentOperationGarbage(expired), /operation_required/u);
  await assert.rejects(expired.load(), /operation_retired/u);
  await f.bridge.retire();
});

test("document collector does not add deletion authority omitted by the original owner port", async () => {
  const f = fixture({ ownerDelete: false });
  const store = userData.createComponentUserDataDocumentStore(f.runtime, "main");
  f.get("main").deleteHook(() => { throw new Error("synthetic automatic cleanup deferred until owner readback"); });
  await store.save(0, new Uint8Array([1])); await store.save(1, new Uint8Array([2])); await store.save(2, new Uint8Array([3]));
  f.get("main").deleteHook(undefined);
  const before = f.get("main").files.size;
  const marker = {};
  contract.markLocalComponentOwnerPort(marker, { owner_ref: "captured-owner", resource_ref: "target", port_kind: "component" });
  const result = await userData.withComponentUserDataDocumentOperation(f.runtime, "main", marker,
    operation => userData.collectUserDataDocumentOperationGarbage(operation));
  assert.deepEqual(result, { status: "deferred", deleted: 0 });
  assert.equal(f.get("main").files.size, before);
  await f.bridge.retire();
});

test("bounded byte transport roundtrips 240 KiB and invokes one captured sink at most once", async () => {
  const input = new Uint8Array(240 * 1024).map((_, index) => index % 251);
  const t = transfer.createBoundedRpcByteTransfers({ isCurrent: () => true });
  let writes = 0;
  const start = t.beginWrite({ call_id: "raw-one", size_bytes: input.length,
    sha256: await transfer.boundedRpcBytesSha256(input) }, input.length, "captured opaque port and path", async body => {
    writes += 1; assert.deepEqual(body, input); return { applied: true };
  });
  assert.throws(() => t.appendWrite(start.stage_ref, 1, [1]), /stage_invalid/u);
  for (let offset = 0; offset < input.length; offset += transfer.BOUNDED_RPC_BYTE_CHUNK) {
    const chunk = [...input.subarray(offset, offset + transfer.BOUNDED_RPC_BYTE_CHUNK)];
    const acknowledged = t.appendWrite(start.stage_ref, offset, chunk);
    assert.equal(acknowledged.next_offset, offset + chunk.length);
    assert.equal(t.appendWrite(start.stage_ref, offset, chunk).next_offset, acknowledged.next_offset);
  }
  assert.deepEqual(await t.commitWrite(start.stage_ref), { applied: true });
  assert.deepEqual(await t.commitWrite(start.stage_ref), { applied: true });
  assert.equal(writes, 1);
  const reference = await t.publishRead(input, input.length);
  const output = await transfer.receiveBoundedRpcBytes(reference, input.length,
    async (resultRef, offset) => t.read(resultRef, offset), async resultRef => { t.releaseRead(resultRef); });
  assert.deepEqual(output, input);
  t.releaseWrite(start.stage_ref); await t.retire();
});

test("uncertain byte sinks retain the original failed result without blocking fresh transfers or replaying", async () => {
  const t = transfer.createBoundedRpcByteTransfers({ isCurrent: () => true });
  let writes = 0;
  const body = new Uint8Array([1]);
  for (let index = 0; index < 6; index += 1) {
    const stage = t.beginWrite({ call_id: `old-${index}`, size_bytes: body.length, sha256: await transfer.boundedRpcBytesSha256(body) },
      240 * 1024, `old-path-${index}`, async () => { writes += 1; throw new Error("synthetic outcome unknown"); });
    t.appendWrite(stage.stage_ref, 0, [...body]);
    await assert.rejects(t.commitWrite(stage.stage_ref), /outcome unknown/u);
    await assert.rejects(t.commitWrite(stage.stage_ref), /outcome unknown/u);
  }
  assert.equal(writes, 6);
  const fresh = t.beginWrite({ call_id: "fresh", size_bytes: body.length, sha256: await transfer.boundedRpcBytesSha256(body) },
    240 * 1024, "fresh-path", async () => { writes += 1; return { applied: true }; });
  t.appendWrite(fresh.stage_ref, 0, [...body]);
  assert.deepEqual(await t.commitWrite(fresh.stage_ref), { applied: true });
  assert.equal(writes, 7);
  await t.retire();
});

test("bounded transfer retirement rejects new access but waits for the original captured sink", async () => {
  const t = transfer.createBoundedRpcByteTransfers({ isCurrent: () => true });
  let finish;
  let entered;
  const started = new Promise(resolve => { entered = resolve; });
  const body = new Uint8Array([7]);
  const stage = t.beginWrite({ call_id: "pending", size_bytes: 1, sha256: await transfer.boundedRpcBytesSha256(body) }, 1,
    "captured target", async () => { entered(); return new Promise(resolve => { finish = resolve; }); });
  t.appendWrite(stage.stage_ref, 0, [...body]);
  const committing = t.commitWrite(stage.stage_ref); await started;
  let ended = false;
  const retirement = t.retire().then(() => { ended = true; });
  await tick(); assert.equal(ended, false);
  await assert.rejects(t.publishRead(body, 1), /retired/u);
  finish({ applied: true }); assert.deepEqual(await committing, { applied: true });
  await retirement;
});

test("namespace registration drains prior overlapping raw I/O while fresh namespaces proceed", async () => {
  const guard = namespaces.createLocalComponentNamespaceGuard();
  let finish;
  let entered;
  const started = new Promise(resolve => { entered = resolve; });
  const writing = guard.withRaw("owned/document/head-0.json", true, async () => {
    entered(); await new Promise(resolve => { finish = resolve; });
  });
  await started;
  let registered = false;
  const registration = guard.register(Promise.resolve("owned/document")).then(() => { registered = true; });
  await tick(); assert.equal(registered, false);
  await assert.rejects(guard.withRaw("owned/document/other.bin", true, async () => {}), /document_operation_required/u);
  await guard.register(Promise.resolve("owned/fresh"));
  assert.equal(registered, false);
  finish(); await writing; await registration;
  assert.equal(registered, true);
});

test("registered roots reject raw aliases and ancestors without guessing document filenames", async () => {
  const guard = namespaces.createLocalComponentNamespaceGuard();
  await guard.register(Promise.resolve("owned/document"));
  for (const path of ["", "owned", "OWNED/DOCUMENT", "owned/document/chunks/known.bin"])
    await assert.rejects(guard.withRaw(path, false, async () => assert.fail("must not dispatch")), /document_operation_required/u);
  for (const path of ["owned/document.", "owned/document ", "owned/DOCUME~1", "owned/документ", "owned/../document"])
    await assert.rejects(guard.withRaw(path, false, async () => assert.fail("native syntax disallows this path")), /relative_path_invalid/u);
  assert.equal(await guard.withRaw("owned/non-doc/head-0.json", true, async () => "raw file"), "raw file");
});

test("old uncertain raw paths do not become no-effect and do not occupy a fresh document namespace", async () => {
  const scope = {}, guard = namespaces.localComponentNamespaceGuard(scope);
  assert.equal(namespaces.localComponentNamespaceGuard(scope), guard);
  await assert.rejects(guard.withRaw("owned/old/blob.bin", true, async () => { throw new Error("original mutation unknown"); }), /mutation unknown/u);
  await assert.rejects(guard.register(Promise.resolve("owned/old")), /raw_unconfirmed/u);
  await guard.register(Promise.resolve("owned/fresh"));
  assert.equal(await guard.withRaw("owned/another/blob.bin", true, async () => "new outcome"), "new outcome");
  const other = namespaces.localComponentNamespaceGuard({});
  assert.equal(await other.withRaw("owned/fresh", false, async () => "different captured data owner"), "different captured data owner");
});

test("local resource saves dispatch bounded bytes once to the original captured standard saver", async () => {
  const saved = [];
  const b = resourceSave.createLocalComponentResourceSaveBroker({
    isCurrent: () => true,
    save: async request => {
      saved.push(structuredClone(request));
      return { file: { status: "saved", display_name: "lesson.txt", size_bytes: request.bytes.length, failure: null, message_key: "saved" },
        relative_path: "captured/lesson.txt", sha256: await transfer.boundedRpcBytesSha256(Uint8Array.from(request.bytes)) };
    },
  });
  const body = Uint8Array.from({ length: 240 * 1024 }, (_, index) => index % 251);
  const file = { suggested_name: "lesson.txt", format: "txt", mime_type: "text/plain" };
  const stage = await b.dispatch("resourceSaveBegin", { call_id: "save-local", size_bytes: body.length,
    sha256: await transfer.boundedRpcBytesSha256(body), file });
  for (let offset = 0; offset < body.length; offset += transfer.BOUNDED_RPC_BYTE_CHUNK) {
    const bytes = [...body.subarray(offset, offset + transfer.BOUNDED_RPC_BYTE_CHUNK)];
    await b.dispatch("resourceSaveChunk", { stage_ref: stage.stage_ref, offset, bytes });
  }
  const result = await b.dispatch("resourceSaveCommit", { stage_ref: stage.stage_ref });
  assert.equal(result.file.status, "saved");
  assert.deepEqual(await b.dispatch("resourceSaveCommit", { stage_ref: stage.stage_ref }), result);
  assert.equal(saved.length, 1);
  assert.deepEqual(saved[0], { ...file, bytes: [...body] });
  await assert.rejects(b.dispatch("resourceSaveBegin", { call_id: "forged", size_bytes: 0,
    sha256: await transfer.boundedRpcBytesSha256(new Uint8Array()), file, component_scope: { component_id: "other", instance_id: "other" } }), /request_invalid/u);
  await assert.rejects(b.dispatch("resourceSaveBegin", { call_id: "path", size_bytes: 0,
    sha256: await transfer.boundedRpcBytesSha256(new Uint8Array()), file: { ...file, directory: "C:/other" } }), /request_invalid/u);
  assert.equal(saved.length, 1);
  await b.retire();
});

test("failed local resource saves remain the original unknown result and never replay the saver", async () => {
  let calls = 0;
  const b = resourceSave.createLocalComponentResourceSaveBroker({ isCurrent: () => true, save: async () => {
    calls += 1; throw new Error("original save outcome unknown");
  } });
  const stage = await b.dispatch("resourceSaveBegin", { call_id: "uncertain-local", size_bytes: 0,
    sha256: await transfer.boundedRpcBytesSha256(new Uint8Array()),
    file: { suggested_name: "lesson.txt", format: "txt", mime_type: "text/plain" } });
  for (let attempt = 0; attempt < 2; attempt += 1)
    await assert.rejects(b.dispatch("resourceSaveCommit", { stage_ref: stage.stage_ref }), /outcome unknown/u);
  assert.equal(calls, 1);
  await b.retire();
});

function rawOwnerFixture() {
  const resources = [
    { resource_ref: "file-ref", kind: "file", relative_path: "raw/single.bin", operations: ["read", "atomic_replace"] },
    { resource_ref: "dir-ref", kind: "directory", relative_path: "raw/tree", operations: ["read", "list", "atomic_replace", "delete"] },
    { resource_ref: "readonly-ref", kind: "directory", relative_path: "raw/readonly", operations: ["read", "list"] },
  ];
  const files = new Map();
  const calls = [];
  let failure;
  const owner = originalOwner.createPrivateToolOwner("captured-loan", resources, {
    listen: async () => () => {},
    command: async (name, protocol, payload) => {
      calls.push({ name, protocol, ...payload });
      assert.equal(name, "private_tool_owner_resource");
      assert.equal(payload.loan_id, "captured-loan");
      if (payload.operation === "read") return { bytes: files.has(payload.relative_path) ? [...files.get(payload.relative_path)] : null };
      if (payload.operation === "list") return { entries: [...files].filter(([path]) => path.startsWith(`${payload.relative_path}/`))
        .map(([path, value]) => ({ name: path.slice(payload.relative_path.length + 1), kind: "file", size_bytes: value.length })) };
      if (payload.operation === "atomic_replace") {
        files.set(payload.relative_path, Uint8Array.from(payload.bytes));
        if (failure !== undefined) throw failure;
        return { applied: true };
      }
      if (payload.operation === "delete") { files.delete(payload.relative_path); return { applied: true }; }
      assert.fail("unexpected original operation");
    },
  });
  const guard = namespaces.createLocalComponentNamespaceGuard();
  const b = ownerRaw.createLocalComponentOwnerRawBroker({ isCurrent: () => true,
    verify: async () => {},
    get: async ref => {
      if (!["owner-one", "owner-two"].includes(ref)) throw new Error("unknown captured handle");
      return { owner, resources };
    }, withRaw: guard.withRaw });
  const rpc = { call: (method, args) => b.dispatch(method, args), subscribeEvents: () => () => {} };
  return { resources, files, calls, b, rpc, guard,
    owner: ownerProxy.createLocalComponentOwnerProxy("owner-one", rpc, resources),
    failWrite: error => { failure = error; } };
}

test("owner raw proxies retain real File/Directory ports, coordinate systems and optional deletion", async () => {
  const f = rawOwnerFixture();
  assert.throws(() => f.owner.resourcePort("unknown"), /owner_resource_unavailable/u);
  const file = f.owner.resourcePort("file-ref");
  assert.equal(file.delete, undefined);
  const body = Uint8Array.from({ length: 240 * 1024 }, (_, index) => index % 241);
  await file.atomicReplace("", [...body]);
  assert.deepEqual(await file.read(""), body);
  await assert.rejects(file.read("raw/single.bin"), /resource_path_invalid/u);
  await assert.rejects(file.list(""), /owner_resource_denied/u);
  const relative = f.owner.resourcePort("dir-ref");
  const component = f.owner.componentUserDataPort("dir-ref");
  await component.atomicReplace("raw/tree/head-0.json", [1, 2, 3]);
  assert.deepEqual(await relative.read("head-0.json"), new Uint8Array([1, 2, 3]));
  assert.deepEqual(await component.list("raw/tree"), [{ name: "head-0.json", kind: "file", size_bytes: 3 }]);
  await assert.rejects(relative.read("raw/tree/head-0.json"), /resource_path_invalid/u);
  await assert.rejects(component.read("head-0.json"), /owner_resource_denied/u);
  assert.equal(f.owner.componentUserDataPort("readonly-ref").delete, undefined);
  assert.equal(f.calls.some(call => call.relative_path === "raw/tree/raw/tree/head-0.json"), false);
  assert.deepEqual(contract.localComponentOwnerPort(relative), { owner_ref: "owner-one", resource_ref: "dir-ref", port_kind: "resource" });
  assert.deepEqual(contract.localComponentOwnerPort(component), { owner_ref: "owner-one", resource_ref: "dir-ref", port_kind: "component" });
  await relative.delete("head-0.json");
  assert.equal(await relative.read("head-0.json"), null);
  await f.b.retire();
});

test("owner raw reads and writes cannot bypass actual registered document roots or exchange handles", async () => {
  const f = rawOwnerFixture();
  await f.guard.register(Promise.resolve("raw/tree/document"));
  const component = f.owner.componentUserDataPort("dir-ref");
  for (const path of ["raw/tree", "RAW/TREE/DOCUMENT", "raw/tree/document/head-0.json"])
    await assert.rejects(component.list(path), /document_operation_required/u);
  await assert.rejects(f.owner.resourcePort("dir-ref").read("document/head-0.json"), /document_operation_required/u);
  await component.atomicReplace("raw/tree/non-doc/head-0.json", [8]);
  assert.deepEqual(await component.read("raw/tree/non-doc/head-0.json"), new Uint8Array([8]));
  const descriptor = await f.b.dispatch("privateOwnerRawRead", {
    handle_ref: "owner-one", resource_ref: "dir-ref", port_kind: "resource", relative_path: "non-doc/head-0.json",
  });
  await assert.rejects(f.b.dispatch("privateOwnerRawResultRead", { handle_ref: "owner-two", result_ref: descriptor.result_ref, offset: 0 }), /private_handle_conflict/u);
  await assert.rejects(f.b.dispatch("privateOwnerRawRead", { handle_ref: "owner-one", resource_ref: "dir-ref", port_kind: "resource",
    relative_path: "non-doc/head-0.json", loan_id: "forged" }), /private_request_invalid/u);
  const writes = f.calls.filter(call => call.operation === "atomic_replace").length;
  const stage = await f.b.dispatch("privateOwnerRawWriteBegin", { handle_ref: "owner-one", resource_ref: "dir-ref", port_kind: "resource",
    relative_path: "non-doc/fresh.bin", call_id: "captured-write", size_bytes: 0, sha256: await transfer.boundedRpcBytesSha256(new Uint8Array()) });
  await assert.rejects(f.b.dispatch("privateOwnerRawWriteCommit", { handle_ref: "owner-two", stage_ref: stage.stage_ref }), /private_handle_conflict/u);
  assert.equal(f.calls.filter(call => call.operation === "atomic_replace").length, writes);
  await f.b.retire();
});

test("owner raw writes keep their original unknown sink result without replaying or blocking a fresh path", async () => {
  const f = rawOwnerFixture();
  f.failWrite(new Error("original raw result unknown"));
  const stage = await f.b.dispatch("privateOwnerRawWriteBegin", { handle_ref: "owner-one", resource_ref: "dir-ref", port_kind: "resource",
    relative_path: "old.bin", call_id: "unknown-raw", size_bytes: 0, sha256: await transfer.boundedRpcBytesSha256(new Uint8Array()) });
  for (let attempt = 0; attempt < 2; attempt += 1)
    await assert.rejects(f.b.dispatch("privateOwnerRawWriteCommit", { handle_ref: "owner-one", stage_ref: stage.stage_ref }), /original raw result unknown/u);
  assert.equal(f.calls.filter(call => call.operation === "atomic_replace").length, 1);
  f.failWrite(undefined);
  await f.owner.resourcePort("dir-ref").atomicReplace("fresh.bin", [9]);
  assert.deepEqual(await f.owner.resourcePort("dir-ref").read("fresh.bin"), new Uint8Array([9]));
  assert.equal(f.calls.filter(call => call.operation === "atomic_replace").length, 2);
  await f.b.retire();
});
