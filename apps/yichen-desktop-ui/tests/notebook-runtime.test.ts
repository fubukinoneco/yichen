import assert from 'node:assert/strict';
import {writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {test, type TestContext} from 'node:test';
import type {CommandEnvelope, NotebookCheckpoint, NotebookCommitResult, NotebookScopeToken, NotebookSourceOpenResult, NotebookSourceSaveReceipt} from '../../../.tmp/yichen-contracts/index.js';
import {NotebookController, createNotebookSourceProjection} from '../src/modules/notebook/controller.js';
import {
  addNotebookSourceReferenceReleaser, closeNotebookSource, configureNotebookRuntimePorts, getNotebookController, openNotebookSource, openSelectedNotebookSource, prepareNotebookProjectionHandoff,
  resetNotebookRuntimeScope, restoreNotebookInstance, setNotebookProjectionHost,
} from '../src/modules/notebook/instance-service.js';
import {NotebookRepository, RepositoryConflictError, RepositoryUncertainError, type CheckpointInput, type NotebookNativePort, type NotebookRepositoryPort, type SaveOptions} from '../src/modules/notebook/repository.js';
import {createNotebookHostRuntime, createNotebookSourceWriter, digestNotebookBytes, readNotebookSourceSnapshot, type NotebookHostRuntime, type NotebookSourcePort} from '../src/platform/notebook-runtime.js';
import {requireStandardDocumentReaderTool} from '../src/tools/standard-tools/document-reader.js';
import {newDocument, decodeNativeSnapshot, encodeNativeSnapshot} from '../src/tools/document-core/document-model.js';
import {clone, type NotebookDocument, type PageTemplate} from '../src/tools/document-core/contracts.js';
import {openOriginalDocumentSession} from '../src/tools/document-capabilities/original-document-session.js';
import {resolveDocumentCapabilities} from '../src/tools/document-capabilities/document-capabilities.js';

function deferred<T>() {let resolve!: (value: T) => void; const promise = new Promise<T>(done => {resolve = done;}); return {promise, resolve};}

class MemoryRepository implements NotebookRepositoryPort {
  scopeKey = 'test-owner:test-workspace:test-epoch';
  documents = new Map<string, NotebookDocument>();
  drafts = new Map<string, NotebookCheckpoint>();
  saves: {document: NotebookDocument; expected: number | null; options?: SaveOptions}[] = [];
  beforeSave: (() => Promise<void>) | null = null;
  constructor(documents: NotebookDocument[] = []) {for (const document of documents) this.documents.set(document.id, clone(document));}
  async list() {return [...this.documents.values()].map(clone);}
  async load(id: string) {return clone(this.documents.get(id) ?? null);}
  async save(document: NotebookDocument, expected: number | null, options?: SaveOptions) {
    this.saves.push({document: clone(document), expected, ...(options ? {options} : {})});
    await this.beforeSave?.();
    const actual = this.documents.get(document.id)?.revision ?? null;
    if (actual !== expected) throw new RepositoryConflictError(expected, actual);
    const saved = {...clone(document), revision: (actual ?? 0) + 1, updatedAt: new Date().toISOString()};
    this.documents.set(saved.id, saved);
    const checkpoint = options?.draftId ? this.drafts.get(options.draftId) : null;
    if (checkpoint?.generation === options?.draftGeneration) this.drafts.delete(checkpoint!.draft_id);
    return clone(saved);
  }
  async checkpoints(instanceId: string) {return [...this.drafts.values()].filter(draft => draft.instance_id === instanceId).map(clone);}
  async checkpoint(input: CheckpointInput) {
    const existing = this.drafts.get(input.draftId);
    if ((existing?.revision ?? null) !== input.expectedCheckpointRevision) throw new RepositoryConflictError(input.expectedCheckpointRevision, existing?.revision ?? null);
    const value: NotebookCheckpoint = {instance_id: input.instanceId, draft_id: input.draftId, document_id: input.document.id,
      revision: (existing?.revision ?? 0) + 1, base_revision: input.baseRevision, generation: input.generation, document: clone(input.document), recovery_intent: null};
    this.drafts.set(input.draftId, value); return clone(value);
  }
  async readTemplates() {return {templates: [], warnings: []};}
  async saveTemplate(template: PageTemplate) {return clone(template);}
  async deleteTemplate(_id: string) {}
}

function savedDocument(title = 'Document') {return {...newDocument(title), revision: 1};}
function controller(repository: MemoryRepository, instanceId = 'instance-a') {return new NotebookController({instanceId, repository: async () => repository, autosaveMs: 60_000});}
const nativeCapabilities = () => resolveDocumentCapabilities({detection: {format: 'native', container: 'text', verified: true, features: [], warnings: []}, source: {readable: true, writeAuthorized: true, actualWritable: true}, engines: {readerAvailable: true}});

test('renderer transfer keeps one session, pending save, history and UI state; late cleanup cannot revoke the new lease', async context => {
  const document = savedDocument();
  const repository = new MemoryRepository([document]);
  const book = controller(repository); context.after(() => book.retire());
  await book.ready(); await book.select(document.id);
  const full = book.attachProjection({projectionId: 'window', readOnly: false});
  book.mutate(draft => {draft.title = 'Edited';}, undefined, full);
  const entered = deferred<void>(), release = deferred<void>();
  repository.beforeSave = async () => {entered.resolve(); await release.promise;};
  const saving = book.flush(); await entered.promise;
  const next = book.attachProjection({projectionId: 'full-page', readOnly: false});
  full.release();
  assert.equal(next.isCurrent(), true);
  assert.equal(book.getSnapshot().canUndo, true);
  book.setViewState({flowId: 'leaf-a', selection: [2, 5], objectDraft: {text: 'retained'}}, next);
  book.setViewState({flowId: 'stale'}, full);
  assert.deepEqual(book.getViewState(), {flowId: 'leaf-a', selection: [2, 5], objectDraft: {text: 'retained'}});
  const identity = book.sessionId;
  const documentIdentity = book.getSnapshot().documentSessionId;
  book.mutate(draft => {draft.title = 'Edited During Save';}, undefined, next);
  release.resolve(); await saving;
  assert.equal(book.sessionId, identity);
  assert.equal(book.getSnapshot().documentSessionId, documentIdentity);
  assert.equal(book.getSnapshot().doc?.title, 'Edited During Save');
  assert.equal(book.getSnapshot().saveState, 'saved');
  assert.deepEqual(repository.saves.map(save => save.expected), [1, 2]);
  assert.equal(book.getSnapshot().doc?.revision, 3);
  const read = book.attachProjection({projectionId: 'reader', readOnly: true});
  assert.throws(() => book.mutate(draft => {draft.title = 'forbidden';}, undefined, read), /projection_readonly/);
  assert.throws(() => book.step('undo', next), /projection_readonly/);
  assert.equal(book.getSnapshot().doc?.title, 'Edited During Save');
});

test('CAS conflict retains the latest complete draft, allows comparison without overwrite and explicit independent copy', async context => {
  const document = savedDocument();
  const repository = new MemoryRepository([document]);
  const book = controller(repository); context.after(() => book.retire());
  await book.ready(); await book.select(document.id);
  book.mutate(draft => {draft.content.main.push({value: 'draft', extension: {unrecognized: [1, 'opaque']}});});
  const entered = deferred<void>(), release = deferred<void>();
  repository.beforeSave = async () => {entered.resolve(); await release.promise;};
  const saving = book.flush(); await entered.promise;
  book.mutate(draft => {draft.title = 'Most recent unsaved title';});
  repository.documents.set(document.id, {...document, revision: 2, title: 'External Winner'});
  repository.beforeSave = null; release.resolve();
  await assert.rejects(saving, RepositoryConflictError);
  assert.equal(book.getSnapshot().saveState, 'conflict');
  assert.equal([...repository.drafts.values()][0]?.generation, 2);
  assert.equal((await book.readConflictBaseline())?.title, 'External Winner');
  assert.equal(book.getSnapshot().doc?.title, 'Most recent unsaved title');
  const copy = await book.addCopy(book.getSnapshot().doc!, 'Independent Copy');
  assert.notEqual(copy.id, document.id);
  assert.deepEqual(copy.content.main.at(-1)?.extension, {unrecognized: [1, 'opaque']});
  assert.equal(repository.documents.get(document.id)?.title, 'External Winner');
  assert.equal(repository.drafts.size, 1, 'The original conflicted draft is not garbage-collected by copy creation.');
});

test('uncertain native write recovery uses its durable operation receipt instead of issuing a second mutation', async () => {
  const document = savedDocument();
  const token: NotebookScopeToken = {owner_person_id: 'a'.repeat(64), workspace_id: 'b'.repeat(32), auth_epoch: 'epoch'};
  let mutationCount = 0;
  let result: NotebookCommitResult | null = null;
  const port: NotebookNativePort = {async invoke<T>(command: string, payload: unknown) {
    const input = payload as Record<string, unknown>;
    if (command === 'notebook.inspect') return {scope_token: token, store_version: 3, max_document_bytes: 32 * 1024 * 1024} as T;
    assert.deepEqual(input.scope_token, token);
    if (command === 'notebook.commit') {
      mutationCount++;
      result = {document: {...document, revision: 2}, receipt: {operation_id: input.operation_id as string, document_id: document.id, revision: 2, updated_at: document.updatedAt}};
      throw new TypeError('Synthetic response loss');
    }
    if (command === 'notebook.operation_get') return result as T;
    throw new Error(command);
  }};
  const repository = await NotebookRepository.open(port);
  const saved = await repository.save(document, 1, {operationId: 'fixed-operation'});
  assert.equal(saved.revision, 2); assert.equal(mutationCount, 1);
  result = null;
  const noReceipt: NotebookNativePort = {async invoke<T>(command: string) {
    if (command === 'notebook.inspect') return {scope_token: token, store_version: 3, max_document_bytes: 32 * 1024 * 1024} as T;
    if (command === 'notebook.operation_get') return null as T;
    throw new TypeError('No receipt available');
  }};
  await assert.rejects((await NotebookRepository.open(noReceipt)).save(document, 1, {operationId: 'uncertain-operation'}), RepositoryUncertainError);
});

for (const rejectionAt of ['checkpoint_put', 'commit'] as const) {
  test(`a rejected oversized ${rejectionAt} does not freeze the next notebook save after undo`, async context => {
    const document = savedDocument('Before');
    const oversized = '\u56fe'.repeat(120);
    const attempts: string[] = [];
    let latest = clone(document);
    let checkpoint: NotebookCheckpoint | null = null;
    const port: NotebookNativePort = {async invoke<T>(command: string, payload: unknown) {
      const input = payload as {document?: NotebookDocument; operation_id?: string; document_id: string;
        instance_id: string; draft_id: string; generation: number; base_revision: number | null; expected_revision: number};
      switch (command) {
        case 'notebook.inspect': return {store_version: 3, max_document_bytes: 512, scope_token: {
          owner_person_id: 'owner', workspace_id: 'workspace', auth_epoch: 'epoch',
        }} as T;
        case 'notebook.list': return {documents: [{id: latest.id, kind: 'paged'}], next_after_id: null} as T;
        case 'notebook.get': return clone(latest) as T;
        case 'notebook.templates_list': return [] as T;
        case 'notebook.checkpoint_get': return (checkpoint ? [clone(checkpoint)] : []) as T;
        case 'notebook.checkpoint_put':
          if (rejectionAt === 'checkpoint_put' && input.document?.title === oversized) throw {code: 'notebook.document_too_large'};
          checkpoint = {instance_id: input.instance_id, document_id: input.document_id, draft_id: input.draft_id,
            revision: (checkpoint?.revision ?? 0) + 1, base_revision: input.base_revision, generation: input.generation,
            document: clone(input.document!), recovery_intent: null};
          return clone(checkpoint) as T;
        case 'notebook.commit':
          attempts.push(input.operation_id!);
          if (input.document?.title === oversized) throw {code: 'notebook.document_too_large'};
          assert.equal(input.expected_revision, latest.revision);
          latest = {...clone(input.document!), revision: latest.revision + 1}; checkpoint = null;
          return {document: clone(latest), receipt: {operation_id: input.operation_id, document_id: latest.id,
            revision: latest.revision, updated_at: latest.updatedAt}} as T;
      }
      throw new Error(`Unexpected operation: ${command}`);
    }};
    const book = new NotebookController({instanceId: 'oversize', repository: () => NotebookRepository.open(port), autosaveMs: 60_000});
    context.after(() => book.retire());
    await book.ready(); await book.select(document.id);
    book.mutate(draft => {draft.title = oversized;});
    await assert.rejects(book.flush(), {code: 'notebook.document_too_large'});
    assert.equal(book.getSnapshot().doc?.title, oversized);
    assert.equal(latest.title, 'Before');
    book.step('undo');
    book.mutate(draft => {draft.title = 'After undo';});
    await book.flush();
    assert.equal(book.getSnapshot().saveState, 'saved');
    assert.equal(new Set(attempts).size, rejectionAt === 'commit' ? 2 : 1);
    const reopened = await NotebookRepository.open(port);
    assert.equal((await reopened.load(document.id))?.title, 'After undo');
    assert.deepEqual(await reopened.checkpoints('oversize'), []);
  });
}

test('source snapshot validates every offset, baseline, total length and digest before opening', async () => {
  const bytes = new TextEncoder().encode('Source bytes\r\n');
  const opened: NotebookSourceOpenResult = {session_id: 'source-session', display_name: 'source.txt', baseline: {version_id: 'baseline', byte_length: bytes.length, sha256: await digestNotebookBytes(bytes)}, save_supported: false, save_unavailable_reason: 'permission_denied'};
  const port: NotebookSourcePort = {async invoke<T>() {return {session_id: opened.session_id, baseline_id: 'baseline', offset: 0, bytes: [...bytes], end_of_file: true} as T;}};
  assert.deepEqual(await readNotebookSourceSnapshot(port, opened), bytes);
  const changed: NotebookSourcePort = {async invoke<T>() {return {session_id: opened.session_id, baseline_id: 'different', offset: 0, bytes: [...bytes], end_of_file: true} as T;}};
  await assert.rejects(readNotebookSourceSnapshot(changed, opened), /response_mismatch/);
  await assert.rejects(readNotebookSourceSnapshot(port, {...opened, baseline: {...opened.baseline, sha256: '0'.repeat(64)}}), /integrity_mismatch/);
  await assert.rejects(readNotebookSourceSnapshot(port, opened, 2), /limit_exceeded/);
});

function sourceFixture(initial: Uint8Array, name = 'original.txt') {
  let currentBytes = initial.slice();
  let version = 1;
  let digest = '';
  let commitCount = 0;
  let readCount = 0;
  let openCount = 0;
  let loseCommitResponse = false;
  const operations = new Map<string, {bytes: Uint8Array; receipt: NotebookSourceSaveReceipt; sha: string}>();
  const port: NotebookSourcePort = {async invoke<T>(command: string, payload: unknown) {
    const request = payload as Record<string, unknown>;
    if (command === 'notebook.source_open') {
      openCount++; digest = await digestNotebookBytes(currentBytes);
      return {session_id: `file-session-${openCount}`, display_name: name, baseline: {version_id: `baseline-${version}`, byte_length: currentBytes.length, sha256: digest}, save_supported: request.write_reference_id !== null, save_unavailable_reason: null} as T;
    }
    if (command === 'notebook.source_read') {readCount++; return {session_id: request.session_id, baseline_id: `baseline-${version}`, offset: request.offset, bytes: [...currentBytes.subarray(request.offset as number, (request.offset as number) + (request.max_bytes as number))], end_of_file: (request.offset as number) + (request.max_bytes as number) >= currentBytes.length} as T;}
    if (command === 'notebook.source_close') return {session_id: request.session_id, closed: true} as T;
    const operationId = request.operation_id as string;
    if (command === 'notebook.source_save_begin') {
      assert.equal(request.expected_baseline_id, `baseline-${version}`);
      const receipt: NotebookSourceSaveReceipt = {session_id: request.session_id as string, operation_id: operationId, state: 'staging', accepted_bytes: 0, byte_length: request.byte_length as number, baseline: null, failure: null, recovery_required: false};
      operations.set(operationId, {bytes: new Uint8Array(request.byte_length as number), receipt, sha: request.sha256 as string});
      return clone(receipt) as T;
    }
    const operation = operations.get(operationId)!;
    if (command === 'notebook.source_save_chunk') {
      assert.ok((request.bytes as number[]).length <= 1_048_576);
      operation.bytes.set(request.bytes as number[], request.offset as number);
      operation.receipt.accepted_bytes = (request.offset as number) + (request.bytes as number[]).length;
    } else if (command === 'notebook.source_save_commit') {
      commitCount++; currentBytes = operation.bytes.slice(); version++;
      operation.receipt = {...operation.receipt, state: 'saved', baseline: {version_id: `baseline-${version}`, byte_length: currentBytes.length, sha256: await digestNotebookBytes(currentBytes)}};
      if (loseCommitResponse) {loseCommitResponse = false; throw new TypeError('Synthetic source response loss');}
    } else if (command !== 'notebook.source_save_status') throw new Error(command);
    return clone(operation.receipt) as T;
  }};
  return {port, bytes: () => currentBytes, commits: () => commitCount, reads: () => readCount, opens: () => openCount, loseNextCommit: () => {loseCommitResponse = true;}};
}

test('source writer stages bounded chunks and reconciles response loss without duplicate overwrite', async () => {
  const fixture = sourceFixture(new TextEncoder().encode('old'));
  const opened = await fixture.port.invoke<NotebookSourceOpenResult>('notebook.source_open', {read_reference_id: 'read', write_reference_id: 'write'});
  const writer = createNotebookSourceWriter(fixture.port, opened);
  fixture.loseNextCommit();
  const bytes = new Uint8Array(1_048_576 + 17).fill(65);
  assert.equal((await writer.write(bytes, opened.baseline.version_id)).baselineId, 'baseline-2');
  assert.equal(fixture.commits(), 1); assert.deepEqual(fixture.bytes(), bytes);
  await assert.rejects(writer.write(bytes, 'baseline-1'), /baseline_mismatch/);
  assert.equal(await writer.close(), true);
});

test('confirmed failed source operation releases staging without advancing the baseline', async () => {
  const bytes = new TextEncoder().encode('old');
  const fixture = sourceFixture(bytes);
  const opened = await fixture.port.invoke<NotebookSourceOpenResult>('notebook.source_open', {read_reference_id: 'read', write_reference_id: 'write'});
  const writer = createNotebookSourceWriter({async invoke<T>(command: string, payload: unknown) {
    if (command === 'notebook.source_save_commit') {
      const operation = await fixture.port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_status', payload);
      return {...operation, state: 'failed', failure: 'io_unavailable'} as T;
    }
    return fixture.port.invoke<T>(command, payload);
  }}, opened);
  await assert.rejects(writer.write(new TextEncoder().encode('new'), 'baseline-1'), /source_io_unavailable/);
  assert.equal(await writer.close(), true);
  assert.deepEqual(fixture.bytes(), bytes);
});

test('proved source drift blocks overwrite and preserves the current text as an independent draft', async context => {
  const bytes = new TextEncoder().encode('original\r\n');
  const fixture = sourceFixture(bytes);
  const opened = await fixture.port.invoke<NotebookSourceOpenResult>('notebook.source_open', {read_reference_id: 'read', write_reference_id: 'write'});
  let commits = 0;
  const writer = createNotebookSourceWriter({async invoke<T>(command: string, payload: unknown) {
    if (command === 'notebook.source_save_commit') {
      commits++;
      const operation = await fixture.port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_status', payload);
      return {...operation, state: 'failed', failure: 'source_changed'} as T;
    }
    return fixture.port.invoke<T>(command, payload);
  }}, opened);
  const session = await openOriginalDocumentSession({source: {sourceId: opened.session_id, displayName: opened.display_name, baselineId: 'baseline-1', writeSupported: true}, bytes, write: writer.write});
  context.after(() => session.dispose());
  await session.setPresentation('full'); session.replaceText('unsaved\r\n');
  await assert.rejects(session.save(), /source_changed/);
  assert.equal(session.getSnapshot().capabilities.actions.save.reason, 'source_changed');
  assert.equal(session.getSnapshot().dirty, true);
  assert.equal(new TextDecoder().decode((await session.exportDraftBytes()).bytes), 'unsaved\r\n');
  assert.equal(await writer.close(), true);
  assert.equal(commits, 1);
});

test('source projection rejects direct and buffer write paths in read mode and after handoff without closing session', async context => {
  const raw = await openOriginalDocumentSession({source: {sourceId: 'source-a', displayName: 'source.txt', baselineId: 'v1', writeSupported: true}, bytes: new TextEncoder().encode('original'), write: async () => ({baselineId: 'v2'})});
  context.after(() => raw.dispose());
  const book = controller(new MemoryRepository()); context.after(() => book.retire());
  await book.ready();
  let lease = book.attachProjection({projectionId: 'read', readOnly: true});
  const projected = createNotebookSourceProjection(raw, lease);
  assert.throws(() => projected.replaceText('forbidden'), /projection_readonly/);
  assert.throws(() => projected.buffer?.replaceText('forbidden'), /projection_readonly/);
  assert.throws(() => projected.updatePermissions({writeAuthorized: true}), /host_permissions_required/);
  await projected.dispose(); assert.equal(raw.getSnapshot().sourceText, 'original');
  lease = book.attachProjection({projectionId: 'full', readOnly: false});
  const fullProjection = createNotebookSourceProjection(raw, lease);
  await fullProjection.setPresentation('full'); fullProjection.replaceText('accepted');
  assert.equal(raw.getSnapshot().sourceText, 'accepted');
  assert.throws(() => projected.buffer?.replaceText('old projection cannot borrow new authority'), /projection_readonly/);
  projected.buffer?.setSelection({start: 0, end: 0});
  assert.notEqual(raw.buffer?.getSnapshot().content.text, 'old projection cannot borrow new authority');
  lease.release();
  assert.throws(() => fullProjection.buffer?.undo(), /projection_readonly/);
});

function runtimePort(documents: NotebookDocument[] = []): NotebookHostRuntime {
  const rows = new Map(documents.map(document => [document.id, document]));
  return {
    native: {async invoke<T>(command: string, payload: unknown) {
      const request = payload as Record<string, unknown>;
      if (command === 'notebook.inspect') return {scope_token: {owner_person_id: 'a'.repeat(64), workspace_id: 'b'.repeat(32), auth_epoch: 'epoch'}, store_version: 3, max_document_bytes: 32 * 1024 * 1024} as T;
      if (command === 'notebook.list') return {documents: [...rows.values()].map(document => ({id: document.id, title: document.title, kind: document.kind ?? 'paged', updated_at: document.updatedAt, revision: document.revision})), next_after_id: null} as T;
      if (command === 'notebook.get') return clone(rows.get(request.document_id as string) ?? null) as T;
      if (command === 'notebook.templates_list' || command === 'notebook.checkpoint_get') return [] as T;
      throw new Error(`Unexpected library mutation: ${command}`);
    }},
    source: {async invoke() {throw new Error('Source port not configured');}},
    exportBytes: async () => 'cancelled', chooseNativeImport: async () => null,
    chooseOriginalSource: async () => null, releaseOriginalSourceReferences: async () => {},
  };
}

test('cold binding restores once; view remount never replays stale layout over live selection', async () => {
  const first = savedDocument('First'), second = savedDocument('Second');
  configureNotebookRuntimePorts(runtimePort([first, second]));
  const [book, concurrent] = await Promise.all([
    restoreNotebookInstance({instanceId: 'restore-a', binding: {kind: 'document', documentId: first.id}}),
    restoreNotebookInstance({instanceId: 'restore-a', binding: {kind: 'document', documentId: first.id}}),
  ]);
  assert.equal(book, concurrent); assert.deepEqual(book.currentBinding, {kind: 'document', documentId: first.id});
  await book.select(second.id); book.showLibrary();
  assert.deepEqual(book.currentBinding, {kind: 'library'});
  assert.equal(await restoreNotebookInstance({instanceId: 'restore-a', binding: {kind: 'document', documentId: first.id}}), book);
  assert.equal(book.getSnapshot().doc?.id, second.id);
  book.restoreCurrentBinding(); assert.deepEqual(book.currentBinding, {kind: 'document', documentId: second.id});
  resetNotebookRuntimeScope('next-owner');
  assert.notEqual(getNotebookController('restore-a'), book);
  assert.throws(() => book.mutate(draft => {draft.title = 'cross owner';}), /scope_changed/);
});

test('native source authorization failure freezes write APIs, retains its draft and permits an explicit independent recovery copy', async context => {
  const repository = new MemoryRepository();
  const book = controller(repository); context.after(() => book.retire());
  await book.ready();
  const document = savedDocument('Native source');
  let attempts = 0;
  await book.setNativeSource({source: {kind: 'original_file', sourceId: 'expired-native', displayName: 'original.ycnote', format: 'native'}, document,
    capabilities: nativeCapabilities(), save: async () => {attempts++; throw new Error('notebook.source_reference_expired');}});
  book.mutate(draft => {draft.title = 'Recover this local draft';});
  await assert.rejects(book.flush(), /source_reference_expired/);
  assert.equal(attempts, 1); assert.equal(book.getSnapshot().doc?.title, 'Recover this local draft');
  assert.equal(book.getSnapshot().sourceCapabilities?.actions.save.enabled, false);
  assert.equal(book.getSnapshot().sourceCapabilities?.actions.save.reason, 'reference_expired');
  assert.throws(() => book.mutate(draft => {draft.title = 'unauthorized';}), /source_readonly/);
  const copy = await book.addCopy(book.getSnapshot().doc!, 'Recovery copy');
  assert.equal(attempts, 1, 'Explicit recovery copy must not retry the revoked original save.');
  assert.notEqual(copy.id, document.id); assert.equal(repository.documents.size, 1);
  await book.activateSource('expired-native');
  assert.equal(book.getSnapshot().doc?.title, 'Recover this local draft');
  assert.equal(book.getSnapshot().saveState, 'error');
});

test('library and original-file documents sharing a document id retain distinct session authority and history', async context => {
  const libraryDocument = savedDocument('Library authority');
  const repository = new MemoryRepository([libraryDocument]);
  const book = controller(repository); context.after(() => book.retire());
  await book.ready(); await book.select(libraryDocument.id);
  const librarySession = book.getSnapshot().documentSessionId;
  await book.setNativeSource({source: {kind: 'original_file', sourceId: 'same-id-source', displayName: 'same-id.ycnote', format: 'native'},
    document: {...libraryDocument, title: 'Source authority'}, capabilities: nativeCapabilities(),
    save: async (document, expected) => {assert.equal(expected, document.revision); return {...document, revision: document.revision + 1};}});
  const sourceSession = book.getSnapshot().documentSessionId;
  assert.notEqual(sourceSession, librarySession);
  book.mutate(draft => {draft.title = 'Edited source only';}); await book.flush();
  await book.select(libraryDocument.id);
  assert.equal(book.getSnapshot().documentSessionId, librarySession);
  assert.equal(book.getSnapshot().doc?.title, 'Library authority'); assert.equal(book.getSnapshot().canUndo, false);
  await book.activateSource('same-id-source');
  assert.equal(book.getSnapshot().documentSessionId, sourceSession);
  assert.equal(book.getSnapshot().doc?.title, 'Edited source only'); assert.equal(book.getSnapshot().canUndo, true);
  assert.equal(repository.saves.length, 0);
});

test('native .ycnote source uses the same domain session but commits only to its original source and preserves opaque envelope data', async () => {
  const document = savedDocument('Original Native');
  const envelope = {format: 'yichen-notebook' as const, version: 1 as const, documentVersion: 1 as const, document, extensions: {future: {raw: [0, 255, 'opaque']}}};
  const fixture = sourceFixture(new TextEncoder().encode(encodeNativeSnapshot(envelope)), 'original.ycnote');
  configureNotebookRuntimePorts({...runtimePort(), source: fixture.port});
  const projected: string[] = [];
  const stop = setNotebookProjectionHost(async input => {projected.push(input.instanceId);});
  try {
    const opened = await openNotebookSource({kind: 'original_file', source_key: 'native-original-a', display_name: 'original.ycnote', read_reference_id: 'read-a', write_reference_id: 'write-a', presentation: 'full'});
    const book = getNotebookController(opened.instanceId);
    assert.equal(book.getSnapshot().source?.format, 'native'); assert.equal(book.getSnapshot().sourceSession, null);
    assert.equal(book.getSnapshot().docs.length, 0, 'Opening an original native file must not create a library copy.');
    book.mutate(draft => {draft.title = 'Edited Original';}); await book.flush();
    const saved = decodeNativeSnapshot(new TextDecoder().decode(fixture.bytes()));
    assert.equal(saved.document.title, 'Edited Original'); assert.deepEqual(saved.extensions, envelope.extensions);
    assert.equal(fixture.commits(), 1); assert.equal(book.getSnapshot().docs.length, 0);
    const reused = await openNotebookSource({kind: 'original_file', source_key: 'native-original-a', display_name: 'original.ycnote', read_reference_id: 'new-read', write_reference_id: 'new-write', presentation: 'read'});
    assert.equal(reused.instanceId, opened.instanceId); assert.equal(reused.sessionId, opened.sessionId); assert.equal(reused.referenceOwnership, 'unused');
    assert.equal(fixture.opens(), 1, 'The existing source session is reused; backend ack verifies new ticket refs before releasing them.');
    assert.equal(projected.length, 2);
  } finally {stop(); resetNotebookRuntimeScope('native-test-end');}
});

test('scope changes during an IME handoff cannot project an old source into the successor workspace', async () => {
  const fixture = sourceFixture(new TextEncoder().encode('original'));
  configureNotebookRuntimePorts({...runtimePort(), source: fixture.port});
  let count = 0;
  const stop = setNotebookProjectionHost(async () => {count++;});
  try {
    const input = {kind: 'original_file' as const, source_key: 'scope-source', display_name: 'source.txt', read_reference_id: 'read', write_reference_id: 'write', presentation: 'read' as const};
    const initial = await openNotebookSource(input);
    const book = getNotebookController(initial.instanceId);
    assert.equal(book.getSnapshot().sourceSession?.getSnapshot().capabilities.actions.edit.enabled, false);
    await book.setSourcePresentation('full');
    assert.equal(book.getSnapshot().sourceSession?.getSnapshot().capabilities.actions.edit.enabled, true);
    const readonlyLease = book.attachProjection({projectionId: 'source-reader', readOnly: true});
    await assert.rejects(book.setSourcePresentation('full', readonlyLease), /projection_readonly/);
    await book.setSourcePresentation('read', readonlyLease);
    assert.equal(book.getSnapshot().sourceSession?.getSnapshot().capabilities.actions.edit.enabled, false);
    const entered = deferred<void>(), release = deferred<void>();
    book.registerHandoffGuard('ime-test', async () => {entered.resolve(); await release.promise;});
    const pending = openNotebookSource(input); await entered.promise;
    resetNotebookRuntimeScope('successor-owner'); release.resolve();
    await assert.rejects(pending, /scope_changed/); assert.equal(count, 1);
    await prepareNotebookProjectionHandoff(initial.instanceId);
  } finally {stop(); resetNotebookRuntimeScope('scope-test-end');}
});

function selectedPickerIpc(context: TestContext) {
  const previous = new Map(['window', 'isTauri'].map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)]));
  const calls: {command: string; payload: Record<string, unknown>}[] = [];
  const control = {cancelled: false, name: 'selected.TXT', kind: 'file', prepareFailure: false, mismatchedRead: false};
  Object.defineProperty(globalThis, 'isTauri', {configurable: true, value: true});
  Object.defineProperty(globalThis, 'window', {configurable: true, value: {__TAURI_INTERNALS__: {
    async invoke(command: string, args: {request?: CommandEnvelope<Record<string, unknown>>; options?: unknown}) {
      if (command === 'plugin:dialog|open') {
        calls.push({command, payload: args.options as Record<string, unknown>});
        return control.cancelled ? null : 'Z:\\selected-fixture\\source';
      }
      const request = args.request!;
      calls.push({command, payload: request.payload});
      let data: unknown;
      if (command === 'system_file_picker_register') {
        const pickerRequest = request.payload.request as {request_id: string};
        data = {request_id: pickerRequest.request_id, status: 'selected', selection_id: 'selection', expires_at_unix_ms: 99,
          items: [{item_ref: 'picker-read', kind: control.kind, display_name: control.name}]};
      } else if (command === 'notebook_source_prepare_selected') {
        assert.equal(request.command, 'notebook.source_prepare_selected');
        if (control.prepareFailure) throw new Error('notebook.source_reference_expired');
        data = {read_reference_id: control.mismatchedRead ? 'unexpected-read' : 'picker-read',
          write_reference_id: request.payload.edit_intent ? 'selected-write' : null, display_name: control.name};
      } else if (command === 'system_file_picker_release') data = {released: true};
      else if (command === 'system_file_picker_save_file') data = {status: 'cancelled', display_name: null, size_bytes: null, failure: null};
      else throw new Error(`Unexpected selected-source IPC: ${command}`);
      return {protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id, outcome: {status: 'succeeded', data}};
    },
  }}});
  context.after(() => {
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  });
  return {calls, control};
}

test('ordinary original-file selection uses the standard single-file picker and only text intent requests Write', async context => {
  const {calls, control} = selectedPickerIpc(context);
  const host = createNotebookHostRuntime();
  control.cancelled = true;
  assert.equal(await host.chooseOriginalSource(), null);
  assert.deepEqual(calls.map(call => call.command), ['plugin:dialog|open'], 'Cancellation cannot prepare or open a source session.');
  control.cancelled = false;
  for (const [name, editIntent] of [['selected.TXT', true], ['body.with.dots.MD', true], ['page.html', true], ['file.pdf', false], ['image.PNG', false], ['office.docx', false], ['unrecognized.bin', false]] as const) {
    control.name = name; calls.length = 0;
    const selected = await host.chooseOriginalSource();
    assert.deepEqual(selected, {read_reference_id: 'picker-read', write_reference_id: editIntent ? 'selected-write' : null, display_name: name});
    const pickerRequest = calls.find(call => call.command === 'system_file_picker_register')!.payload.request;
    assert.deepEqual(pickerRequest, {request_id: (pickerRequest as {request_id: string}).request_id, mode: 'files', multiple: false, recursive: false,
      title: '打开原文件', filters: [{name: 'Documents', extensions: [...requireStandardDocumentReaderTool().pickerExtensions()]}], purpose: 'notebook.original_file.open'});
    assert.deepEqual(calls.find(call => call.command === 'notebook_source_prepare_selected')!.payload, {read_reference_id: 'picker-read', edit_intent: editIntent});
    assert.equal(calls.some(call => call.command === 'system_file_picker_release'), false, 'A successful preparation returns owned references, not already revoked references.');
    const references = editIntent ? ['picker-read', 'selected-write'] : ['picker-read'];
    await host.releaseOriginalSourceReferences(references);
    assert.deepEqual(calls.at(-1)!.payload, {component_scope: null, item_refs: references});
  }
});

test('selected-source preparation failure revokes only its picker reference and any returned Write', async context => {
  const {calls, control} = selectedPickerIpc(context);
  const host = createNotebookHostRuntime();
  control.prepareFailure = true;
  await assert.rejects(host.chooseOriginalSource(), /reference_expired/);
  assert.deepEqual(calls.at(-1)!.payload, {component_scope: null, item_refs: ['picker-read']});
  control.prepareFailure = false; control.mismatchedRead = true; calls.length = 0;
  await assert.rejects(host.chooseOriginalSource(), /response_mismatch/);
  assert.deepEqual(calls.at(-1)!.payload, {component_scope: null, item_refs: ['picker-read', 'selected-write']});
  control.mismatchedRead = false; control.kind = 'directory'; calls.length = 0;
  await assert.rejects(host.chooseOriginalSource(), /selection_invalid/);
  assert.equal(calls.some(call => call.command === 'notebook_source_prepare_selected'), false);
  assert.deepEqual(calls.at(-1)!.payload, {component_scope: null, item_refs: ['picker-read']});
});

test('notebook export submits bounded Windows suggestions and the exact normalized format to native Save As', async context => {
  const {calls} = selectedPickerIpc(context);
  const host = createNotebookHostRuntime();
  const long = '\u7b14\u8bb0'.repeat(100) + '\u{1f4dd}';
  const cases = [
    ['CON', 'docx', '_CON.docx'],
    ['AUX.budget. ', 'PDF', '_AUX.budget.pdf'],
    ['REPORT.XLSX', '.XlSX', 'REPORT.xlsx'],
    [long, 'ycnote', /^\p{Script=Han}+\.ycnote$/u],
    ['a'.repeat(249) + '\u{1f4dd}', 'txt', /^a+\.txt$/u],
    [' \u0000filename?\u0085. ', 'txt', '_filename__.txt'],
  ] as const;
  for (const [name, format, expected] of cases) {
    assert.equal(await host.exportBytes(Uint8Array.of(9), name, 'application/octet-stream', format), 'cancelled');
    const call = calls.at(-1)!;
    assert.equal(call.command, 'system_file_picker_save_file');
    assert.equal(call.payload.component_scope, null);
    const file = call.payload.file as {suggested_name: string; format: string; bytes: number[]};
    if (typeof expected === 'string') assert.equal(file.suggested_name, expected);
    else assert.match(file.suggested_name, expected);
    assert.equal(file.suggested_name.split('.').at(-1), file.format);
    assert.ok(Buffer.byteLength(file.suggested_name) <= 256);
    assert.ok(file.suggested_name.length <= 255);
    assert.deepEqual(file.bytes, [9]);
  }
  await assert.rejects(host.exportBytes(Uint8Array.of(9), 'untouched', 'application/octet-stream', '../pdf'), /export_invalid_format/);
  assert.equal(calls.length, cases.length, 'Invalid formats never open the native picker.');
  const evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  if (evidence) await writeFile(join(evidence, 'notebook-export-requests.json'), JSON.stringify(calls.map(call => call.payload.file), null, 2));
});

test('selected text opens full, transfers references until flush-close, and cannot claim ResourceUse references', async () => {
  const fixture = sourceFixture(new TextEncoder().encode('selected original\r\n'));
  const released: string[][] = [];
  const events: string[] = [];
  const source: NotebookSourcePort = {async invoke<T>(command: string, payload: unknown) {events.push(command); return fixture.port.invoke<T>(command, payload);}};
  const ownedReferences: string[][] = [];
  configureNotebookRuntimePorts({...runtimePort(), source,
    chooseOriginalSource: async () => ({read_reference_id: 'picker-read', write_reference_id: 'selected-write', display_name: 'original.txt'}),
    releaseOriginalSourceReferences: async references => {events.push('selected-release'); ownedReferences.push([...references]);},
  });
  const projections: Parameters<Parameters<typeof setNotebookProjectionHost>[0]>[0][] = [];
  const unhost = setNotebookProjectionHost(async input => {projections.push(input);});
  let resourceRelease = () => {};
  try {
    const selected = await openSelectedNotebookSource(); assert.ok(selected);
    assert.equal(selected.referenceOwnership, 'transferred');
    assert.equal(projections[0]!.presentation, 'full');
    assert.equal(projections[0]!.binding.kind, 'source');
    if (projections[0]!.binding.kind === 'source') assert.match(projections[0]!.binding.sourceId, /^notebook-selected-[A-Za-z0-9-]+$/u);
    assert.deepEqual(ownedReferences, []);
    const book = getNotebookController(selected.instanceId);
    const session = book.getSnapshot().sourceSession!;
    assert.equal(session.getSnapshot().capabilities.actions.edit.enabled, true);
    assert.equal(session.getSnapshot().capabilities.actions.save.enabled, true);
    assert.equal(book.getSnapshot().docs.length, 0);
    resourceRelease = addNotebookSourceReferenceReleaser(async references => {
      if (references.length !== 2 || !references.includes('resource-read') || !references.includes('resource-write')) return false;
      released.push([...references]); return true;
    });
    const resource = await openNotebookSource({kind: 'original_file', source_key: 'resource-ticket', display_name: 'original.txt',
      read_reference_id: 'resource-read', write_reference_id: 'resource-write', presentation: 'full'});
    await closeNotebookSource(resource.instanceId);
    assert.deepEqual(released, [['resource-read', 'resource-write']]);
    assert.deepEqual(ownedReferences, [], 'A selected-source releaser must return false for another route.');
    events.length = 0;
    session.replaceText('selected saved\r\n');
    await closeNotebookSource(selected.instanceId);
    assert.equal(new TextDecoder().decode(fixture.bytes()), 'selected saved\r\n');
    assert.ok(events.indexOf('notebook.source_save_commit') < events.indexOf('notebook.source_close'));
    assert.ok(events.indexOf('notebook.source_close') < events.indexOf('selected-release'));
    assert.throws(() => session.replaceText('disposed'), /session_disposed/);
    assert.deepEqual(ownedReferences, [['picker-read', 'selected-write']]);
  } finally {resourceRelease(); unhost(); resetNotebookRuntimeScope('selected-transfer-end');}
});

test('selected-source reuse releases only the unused new references', async context => {
  context.mock.method(crypto, 'randomUUID', () => '00000000-0000-4000-8000-000000000001');
  const fixture = sourceFixture(new TextEncoder().encode('same original'));
  let selection = 0;
  const released: string[][] = [];
  configureNotebookRuntimePorts({...runtimePort(), source: fixture.port,
    chooseOriginalSource: async () => {selection++; return {read_reference_id: `read-${selection}`, write_reference_id: `write-${selection}`, display_name: 'original.txt'};},
    releaseOriginalSourceReferences: async references => {released.push([...references]);},
  });
  const unhost = setNotebookProjectionHost(async () => {});
  try {
    const first = await openSelectedNotebookSource(), second = await openSelectedNotebookSource();
    assert.ok(first && second);
    assert.equal(second.referenceOwnership, 'unused');
    assert.equal(second.instanceId, first.instanceId);
    assert.equal(fixture.opens(), 1);
    assert.deepEqual(released, [['read-2', 'write-2']]);
    await closeNotebookSource(first.instanceId);
    assert.deepEqual(released, [['read-2', 'write-2'], ['read-1', 'write-1']]);
  } finally {unhost(); resetNotebookRuntimeScope('selected-reuse-end');}
});

test('selected-source cancellation, open failure, and scope replacement do not leave accepted references', async () => {
  const fixture = sourceFixture(new TextEncoder().encode('original'));
  const released: string[][] = [];
  const selected = {read_reference_id: 'picker-read', write_reference_id: 'selected-write', display_name: 'original.txt'};
  const runtime = {...runtimePort(), source: fixture.port,
    releaseOriginalSourceReferences: async (references: readonly string[]) => {released.push([...references]);},
  };
  configureNotebookRuntimePorts({...runtime, chooseOriginalSource: async () => null});
  assert.equal(await openSelectedNotebookSource(), null);
  assert.equal(fixture.opens(), 0); assert.deepEqual(released, []);
  configureNotebookRuntimePorts({...runtime, chooseOriginalSource: async () => selected});
  const unhost = setNotebookProjectionHost(async () => {throw new Error('projection-rejected');});
  try {
    await assert.rejects(openSelectedNotebookSource(), /projection-rejected/);
    assert.deepEqual(released, [['picker-read', 'selected-write']]);
    released.length = 0;
    const gate = deferred<typeof selected>();
    configureNotebookRuntimePorts({...runtime, chooseOriginalSource: () => gate.promise});
    const opening = openSelectedNotebookSource();
    resetNotebookRuntimeScope('new-owner-before-selection-returns'); gate.resolve(selected);
    await assert.rejects(opening, /scope_changed/);
    assert.deepEqual(released, [['picker-read', 'selected-write']]);
    assert.equal(fixture.opens(), 1, 'The superseded selection never opens a second source session.');
  } finally {unhost(); resetNotebookRuntimeScope('selected-failure-end');}
});

test('uncertain selected-source save keeps its draft and references until its original operation is reconciled', async () => {
  const fixture = sourceFixture(new TextEncoder().encode('original'));
  let uncertain = true;
  const released: string[][] = [];
  let closes = 0;
  const source: NotebookSourcePort = {async invoke<T>(command: string, payload: unknown) {
    if (command === 'notebook.source_close') closes++;
    const result = await fixture.port.invoke<T>(command, payload);
    return uncertain && (command === 'notebook.source_save_commit' || command === 'notebook.source_save_status')
      ? {...result, state: 'effect_uncertain', recovery_required: true} as T : result;
  }};
  configureNotebookRuntimePorts({...runtimePort(), source,
    chooseOriginalSource: async () => ({read_reference_id: 'picker-read', write_reference_id: 'selected-write', display_name: 'original.txt'}),
    releaseOriginalSourceReferences: async references => {released.push([...references]);},
  });
  const unhost = setNotebookProjectionHost(async () => {});
  try {
    const selected = await openSelectedNotebookSource(); assert.ok(selected);
    const book = getNotebookController(selected.instanceId), session = book.getSnapshot().sourceSession!;
    session.replaceText('retained draft');
    await assert.rejects(book.flush(), /effect_uncertain/);
    await assert.rejects(closeNotebookSource(selected.instanceId), /effect_uncertain/);
    assert.equal(session.getSnapshot().sourceText, 'retained draft');
    assert.equal(session.getSnapshot().dirty, true);
    assert.equal(book.getSnapshot().retired, false);
    assert.equal(closes, 0); assert.deepEqual(released, []); assert.equal(fixture.commits(), 1);
    session.replaceText('original');
    assert.equal(session.getSnapshot().dirty, false);
    assert.equal(session.getSnapshot().saveResultPending, true, 'Editing back to the old baseline cannot hide an unknown write.');
    uncertain = false;
    await assert.rejects(closeNotebookSource(selected.instanceId), /unsaved_original_source/);
    assert.equal(fixture.commits(), 1, 'Recovery queries the exact accepted operation rather than committing again.');
    assert.equal(session.getSnapshot().dirty, true);
    assert.equal(session.getSnapshot().saveResultPending, false);
    assert.equal(session.getSnapshot().sourceText, 'original');
    assert.equal(new TextDecoder().decode(fixture.bytes()), 'retained draft');
    assert.equal(closes, 0); assert.deepEqual(released, []);
    await closeNotebookSource(selected.instanceId);
    assert.equal(fixture.commits(), 2, 'A later flush can write the newer draft against the verified baseline.');
    assert.equal(new TextDecoder().decode(fixture.bytes()), 'original');
    assert.equal(closes, 1); assert.deepEqual(released, [['picker-read', 'selected-write']]);
  } finally {unhost(); resetNotebookRuntimeScope('selected-uncertain-end');}
});

test('PDF and image full presentations remain readonly even when a source has Write authority', async () => {
  for (const [name, bytes, format] of [
    ['readonly.pdf', new TextEncoder().encode('%PDF-1.7\n'), 'pdf'],
    ['readonly.png', Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 13, 10, 26, 10]), 'image'],
  ] as const) {
    const session = await openOriginalDocumentSession({source: {sourceId: name, displayName: name, baselineId: 'baseline', writeSupported: true}, bytes,
      write: async () => {throw new Error('Readonly formats cannot reach a source writer.');}});
    try {
      await session.setPresentation('full');
      const state = session.getSnapshot();
      assert.equal(state.format, format);
      assert.equal(state.capabilities.actions.read.enabled, true);
      assert.equal(state.capabilities.actions.edit.enabled, false);
      assert.equal(state.capabilities.actions.save.enabled, false);
      assert.throws(() => session.replaceText('forbidden'), /document.edit/);
      assert.throws(() => session.save(), /document.save/);
    } finally {await session.dispose();}
  }
});
