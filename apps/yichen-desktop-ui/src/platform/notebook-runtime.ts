import {isTauri} from '@tauri-apps/api/core';
import type {
  NotebookSourceCloseResult, NotebookSourceOpenResult, NotebookSourceReadResult, NotebookSourceSaveReceipt,
} from '../../../../.tmp/yichen-contracts/index.js';
import {requireStandardFilePickerTool} from '../tools/standard-tools/system-file-picker.js';
import {requireStandardDocumentReaderTool} from '../tools/standard-tools/document-reader.js';
import {isSourceTextFormat, sourceExtension} from '../tools/document-capabilities/document-capabilities.js';
import {SourceSaveNotAppliedError} from '../tools/document-capabilities/source-save-outcome.js';
import {suggestedExportTarget} from '../tools/document-io/suggested-export-name.js';
import type {NotebookNativePort} from '../modules/notebook/repository.js';
import {invokeDesktopCommand} from './ipc-client.js';
import {createNotebookFileImportPort, type NotebookFileImportPort} from './notebook-import.js';

const CHUNK_BYTES = 1_048_576;
export const NOTEBOOK_SOURCE_LIMIT_BYTES = 67_108_864;
const NATIVE_IMPORT_LIMIT_BYTES = 33_554_432;

export interface NotebookSourcePort {
  invoke<T>(command: string, payload: unknown): Promise<T>;
}
export interface NativeImportSelection {bytes: Uint8Array; displayName: string}
export interface NotebookSelectedSource {
  read_reference_id: string;
  write_reference_id: string | null;
  display_name: string;
}
export interface NotebookHostRuntime {
  native: NotebookNativePort;
  source: NotebookSourcePort;
  fileImport?: NotebookFileImportPort;
  exportBytes(bytes: Uint8Array, name: string, mime: string, extension: string): Promise<'saved' | 'cancelled'>;
  chooseNativeImport(): Promise<NativeImportSelection | null>;
  chooseOriginalSource(): Promise<NotebookSelectedSource | null>;
  releaseOriginalSourceReferences(references: readonly string[]): Promise<void>;
}

export async function digestNotebookBytes(bytes: Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>));
  return Array.from(digest, byte => byte.toString(16).padStart(2, '0')).join('');
}

export async function readNotebookSourceSnapshot(
  port: NotebookSourcePort, opened: NotebookSourceOpenResult, maxBytes = NOTEBOOK_SOURCE_LIMIT_BYTES,
): Promise<Uint8Array> {
  const size = opened.baseline.byte_length;
  if (!Number.isSafeInteger(size) || size < 0 || size > maxBytes || size > NOTEBOOK_SOURCE_LIMIT_BYTES) throw new Error('notebook.source_limit_exceeded');
  const result = new Uint8Array(size);
  let offset = 0;
  // Even an empty file must validate the accepted baseline once at the source boundary.
  do {
    const chunk = await port.invoke<NotebookSourceReadResult>('notebook.source_read', {
      session_id: opened.session_id, baseline_id: opened.baseline.version_id, offset, max_bytes: CHUNK_BYTES,
    });
    if (chunk.session_id !== opened.session_id || chunk.baseline_id !== opened.baseline.version_id || chunk.offset !== offset ||
      chunk.bytes.length > CHUNK_BYTES || chunk.bytes.length > size - offset ||
      chunk.bytes.some(byte => !Number.isInteger(byte) || byte < 0 || byte > 255)) throw new Error('notebook.source_response_mismatch');
    if (chunk.bytes.length === 0 && offset < size) throw new Error('notebook.source_incomplete_read');
    result.set(chunk.bytes, offset); offset += chunk.bytes.length;
    if (chunk.end_of_file !== (offset === size)) throw new Error('notebook.source_length_changed');
  } while (offset < size);
  if (await digestNotebookBytes(result) !== opened.baseline.sha256) throw new Error('notebook.source_integrity_mismatch');
  return result;
}

export interface NotebookSourceWriter {
  write(bytes: Uint8Array, expectedBaselineId: string, options?: {operationId?: string}): Promise<{baselineId: string}>;
  queryStatus(operationId: string, expected: {bytes: Uint8Array; baselineId: string}): Promise<NotebookSourceSaveReceipt>;
  close(): Promise<boolean>;
}

type SourceSaveOperation = {
  id: string; expected: string; digest: string; bytes: Uint8Array;
  began: boolean; receipt: NotebookSourceSaveReceipt | null;
};

function sourceFailureCode(error: unknown): string | undefined {
  const code = (error as {code?: unknown})?.code;
  return typeof code === 'string' ? code : undefined;
}

// These errors are returned before a fresh begin can journal the operation.
const rejectedSourceBegins = new Set([
  'notebook.source_changed', 'notebook.source_permission_denied', 'notebook.source_reference_expired',
  'notebook.source_not_found', 'notebook.source_session_closed', 'notebook.source_limit_exceeded',
  'notebook.source_invalid_request', 'notebook.source_write_protection_unavailable',
]);

export function createNotebookSourceWriter(port: NotebookSourcePort, opened: NotebookSourceOpenResult): NotebookSourceWriter {
  let baseline = opened.baseline.version_id;
  let pending: SourceSaveOperation | null = null;
  let saving: Promise<{baselineId: string}> | null = null;
  let sourceChanged = false;

  const validateReceipt = (receipt: NotebookSourceSaveReceipt, id: string, byteLength: number, digest: string) => {
    if (receipt.session_id !== opened.session_id || receipt.operation_id !== id || receipt.byte_length !== byteLength ||
      !Number.isSafeInteger(receipt.accepted_bytes) || receipt.accepted_bytes < 0 || receipt.accepted_bytes > byteLength ||
      typeof receipt.recovery_required !== 'boolean') throw new Error('notebook.source_invalid_receipt');
    if (receipt.state === 'saved' && (!receipt.baseline?.version_id || receipt.failure !== null || receipt.recovery_required ||
      receipt.accepted_bytes !== byteLength || receipt.baseline.sha256 !== digest || receipt.baseline.byte_length !== byteLength))
      throw new Error('notebook.source_invalid_receipt');
    if ((receipt.state === 'failed' || receipt.state === 'cancelled') && !receipt.recovery_required &&
      (receipt.baseline !== null || (receipt.state === 'failed' && typeof receipt.failure !== 'string') ||
        (receipt.state === 'cancelled' && receipt.failure !== null))) throw new Error('notebook.source_invalid_receipt');
    return receipt;
  };
  const rememberRejection = (code: string) => {
    if (code === 'notebook.source_changed') sourceChanged = true;
    pending = null;
    return new SourceSaveNotAppliedError(code);
  };
  const terminalFailureCode = (receipt: NotebookSourceSaveReceipt) => receipt.failure === 'source_changed'
    ? 'notebook.source_changed' : `notebook.source_${receipt.failure ?? receipt.state}`;
  const settle = (receipt: NotebookSourceSaveReceipt, operation: SourceSaveOperation): {baselineId: string} | null => {
    if (receipt.state === 'saved' && receipt.baseline) {
      baseline = receipt.baseline.version_id;
      pending = null;
      return {baselineId: baseline};
    }
    if ((receipt.state === 'failed' || receipt.state === 'cancelled') && !receipt.recovery_required)
      throw rememberRejection(terminalFailureCode(receipt));
    operation.receipt = receipt;
    if (receipt.state !== 'staging' || receipt.recovery_required || receipt.failure !== null || receipt.baseline !== null)
      throw new Error(`notebook.source_${receipt.state}_recovery_required`);
    return null;
  };
  const resume = async (operation: SourceSaveOperation): Promise<{baselineId: string}> => {
    const payload = {session_id: opened.session_id, operation_id: operation.id};
    const validate = (next: NotebookSourceSaveReceipt) => validateReceipt(next, operation.id, operation.bytes.byteLength, operation.digest);
    const readStatus = async () => validate(await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_status', payload));
    let receipt: NotebookSourceSaveReceipt | undefined;
    if (operation.began) {
      try {receipt = await readStatus();}
      catch (error) {
        // Only a missing original begin may be sent again, with the same key and payload.
        if (operation.receipt || sourceFailureCode(error) !== 'notebook.source_not_found') throw error;
      }
    }
    if (!receipt) {
      operation.began = true;
      try {
        receipt = validate(await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_begin', {
          ...payload, expected_baseline_id: operation.expected, byte_length: operation.bytes.byteLength, sha256: operation.digest,
        }));
      } catch (error) {
        const code = sourceFailureCode(error);
        if (code && rejectedSourceBegins.has(code)) throw rememberRejection(code);
        throw error;
      }
    }
    const result = settle(receipt, operation);
    if (result) return result;
    let offset = receipt.accepted_bytes;
    while (offset < operation.bytes.byteLength) {
      const bytes = operation.bytes.subarray(offset, Math.min(offset + CHUNK_BYTES, operation.bytes.byteLength));
      receipt = validate(await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_chunk', {...payload, offset, bytes: Array.from(bytes)}));
      const completed = settle(receipt, operation);
      if (completed) return completed;
      if (receipt.accepted_bytes !== offset + bytes.byteLength) throw new Error('notebook.source_invalid_staging_progress');
      offset = receipt.accepted_bytes;
    }
    try {receipt = validate(await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_commit', payload));}
    catch (error) {
      // Never issue a second commit after a missing response; inspect this exact operation first.
      try {receipt = await readStatus();}
      catch {throw error;}
    }
    const completed = settle(receipt, operation);
    if (!completed) throw new Error('notebook.source_staging_recovery_required');
    return completed;
  };

  return {
    async write(bytes, expectedBaselineId, options = {}) {
      if (!opened.save_supported) throw new SourceSaveNotAppliedError(`notebook.source_${opened.save_unavailable_reason ?? 'readonly'}`);
      if (bytes.byteLength > NOTEBOOK_SOURCE_LIMIT_BYTES) throw new SourceSaveNotAppliedError('notebook.source_limit_exceeded');
      if (saving) throw new Error('notebook.source_save_in_progress');
      if (options.operationId !== undefined && !/^[A-Za-z0-9_.:-]{1,128}$/u.test(options.operationId)) throw new Error('notebook.source_operation_conflict');
      const task = (async () => {
        const snapshot = bytes.slice();
        const digest = await digestNotebookBytes(snapshot);
        if (pending) {
          const prior = pending;
          const same = prior.digest === digest && prior.expected === expectedBaselineId;
          if (options.operationId !== undefined && (options.operationId !== prior.id || !same)) throw new Error('notebook.source_operation_conflict');
          const recovered = await resume(prior);
          if (same) return recovered;
          if (expectedBaselineId !== prior.expected) throw new Error('notebook.source_baseline_mismatch');
          // A recovered own commit is the only permitted movement from the caller's old baseline.
          expectedBaselineId = recovered.baselineId;
        }
        if (sourceChanged) throw new SourceSaveNotAppliedError('notebook.source_changed');
        if (expectedBaselineId !== baseline) throw new SourceSaveNotAppliedError('notebook.source_baseline_mismatch');
        pending = {id: options.operationId ?? `notebook-save-${crypto.randomUUID()}`, expected: baseline, digest, bytes: snapshot, began: false, receipt: null};
        return resume(pending);
      })();
      saving = task;
      try {return await task;} finally {saving = null;}
    },
    async queryStatus(operationId, expected) {
      if (saving) throw new Error('notebook.source_save_in_progress');
      if (!/^[A-Za-z0-9_.:-]{1,128}$/u.test(operationId) || expected.bytes.byteLength > NOTEBOOK_SOURCE_LIMIT_BYTES) throw new Error('notebook.source_operation_conflict');
      const digest = await digestNotebookBytes(expected.bytes);
      const operation = pending;
      if (operation && (operation.id !== operationId || operation.digest !== digest || operation.expected !== expected.baselineId)) throw new Error('notebook.source_operation_conflict');
      const receipt = validateReceipt(await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_status', {session_id: opened.session_id, operation_id: operationId}), operationId, expected.bytes.byteLength, digest);
      if (receipt.state === 'staging' && (!operation || receipt.recovery_required || receipt.failure !== null || receipt.baseline !== null)) throw new Error('notebook.source_staging_recovery_required');
      // A late query must never retire or move the baseline of a newer operation.
      if (operation && pending === operation && !saving) {
        if (receipt.state === 'saved') settle(receipt, operation);
        else if ((receipt.state === 'failed' || receipt.state === 'cancelled') && !receipt.recovery_required) rememberRejection(terminalFailureCode(receipt));
      }
      return receipt;
    },
    async close() {
      if (saving) {
        try {await saving;} catch (error) {if (!(error instanceof SourceSaveNotAppliedError)) throw error;}
      }
      if (pending) throw new Error('notebook.source_save_recovery_required');
      const result = await port.invoke<NotebookSourceCloseResult>('notebook.source_close', {session_id: opened.session_id});
      if (result.session_id !== opened.session_id) throw new Error('notebook.source_response_mismatch');
      return result.closed;
    },
  };
}

export function createNotebookHostRuntime(): NotebookHostRuntime {
  const source: NotebookSourcePort = {
    invoke: (command, payload) => {
      const suffix = command.startsWith('notebook.source_') ? command.slice('notebook.source_'.length) : '';
      if (!['prepare_selected', 'open', 'read', 'save_begin', 'save_chunk', 'save_commit', 'save_status', 'close'].includes(suffix)) return Promise.reject(new Error('notebook.invalid_source_command'));
      return invokeDesktopCommand(`notebook_source_${suffix}`, command, payload);
    },
  };
  return {
    native: {invoke: (command, payload) => invokeDesktopCommand('notebook_native_command', command, payload)},
    source,
    ...(isTauri() ? { fileImport: createNotebookFileImportPort() } : {}),
    async chooseOriginalSource() {
      if (!isTauri()) throw new Error('notebook.desktop_source_required');
      const picker = requireStandardFilePickerTool();
      const reader = requireStandardDocumentReaderTool();
      const selected = await picker.select({request_id: `notebook-selected-${crypto.randomUUID()}`, mode: 'files', multiple: false, recursive: false,
        title: '打开原文件', filters: [{name: 'Documents', extensions: [...reader.pickerExtensions()]}], purpose: 'notebook.original_file.open'});
      if (selected.status === 'cancelled') return null;
      let prepared: NotebookSelectedSource | null = null;
      try {
        const item = selected.items[0];
        if (selected.items.length !== 1 || !item || item.kind !== 'file') throw new Error('notebook.source_selection_invalid');
        const extension = sourceExtension(item.display_name);
        const format = reader.formats().find(candidate => candidate.extensions.includes(extension));
        // A filename determines only text editing intent. The source engine still verifies the actual bytes and capabilities.
        prepared = await source.invoke<NotebookSelectedSource>('notebook.source_prepare_selected', {
          read_reference_id: item.item_ref, edit_intent: format !== undefined && isSourceTextFormat(format.id),
        });
        if (prepared.read_reference_id !== item.item_ref) throw new Error('notebook.source_response_mismatch');
        return prepared;
      } catch (error) {
        await picker.releaseReferences([...new Set([...selected.items.map(item => item.item_ref), ...(prepared?.write_reference_id ? [prepared.write_reference_id] : [])])]);
        throw error;
      }
    },
    async releaseOriginalSourceReferences(references) {
      await requireStandardFilePickerTool().releaseReferences(references);
    },
    async exportBytes(bytes, name, mime, extension) {
      if (bytes.byteLength > NATIVE_IMPORT_LIMIT_BYTES) throw new Error('notebook.export_limit_exceeded');
      if (!isTauri()) throw new Error('notebook.desktop_export_required');
      const result = await requireStandardFilePickerTool().saveFile({...suggestedExportTarget(name, extension), mime_type: mime, bytes: Array.from(bytes)});
      if (result.status === 'failed') throw new Error(`notebook.export_${result.failure ?? 'failed'}`);
      return result.status;
    },
    async chooseNativeImport() {
      if (!isTauri()) throw new Error('notebook.desktop_import_required');
      const picker = requireStandardFilePickerTool();
      const selected = await picker.select({request_id: `notebook-import-${crypto.randomUUID()}`, mode: 'files', multiple: false, recursive: false,
        title: '导入易辰原生文档副本', filters: [{name: 'Yichen Native Documents', extensions: ['ycnote', 'ycoffice']}], purpose: 'notebook.native_import'});
      if (selected.status === 'cancelled') return null;
      let opened: NotebookSourceOpenResult | null = null;
      try {
        const item = selected.items[0];
        if (!item || item.kind !== 'file') throw new Error('notebook.import_selection_invalid');
        opened = await source.invoke<NotebookSourceOpenResult>('notebook.source_open', {read_reference_id: item.item_ref, write_reference_id: null});
        return {bytes: await readNotebookSourceSnapshot(source, opened, NATIVE_IMPORT_LIMIT_BYTES), displayName: item.display_name};
      } finally {
        try {if (opened) await source.invoke('notebook.source_close', {session_id: opened.session_id});}
        finally {await picker.releaseReferences(selected.items.map(item => item.item_ref));}
      }
    },
  };
}
