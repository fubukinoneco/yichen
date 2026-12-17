import {isTauri} from '@tauri-apps/api/core';
import type {
  NotebookSourceCloseResult, NotebookSourceOpenResult, NotebookSourceReadResult, NotebookSourceSaveReceipt,
} from '../../../../.tmp/yichen-contracts/index.js';
import {requireStandardFilePickerTool} from '../tools/standard-tools/system-file-picker.js';
import {requireStandardDocumentReaderTool} from '../tools/standard-tools/document-reader.js';
import {isSourceTextFormat, sourceExtension} from '../tools/document-capabilities/document-capabilities.js';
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

export function createNotebookSourceWriter(port: NotebookSourcePort, opened: NotebookSourceOpenResult): NotebookSourceWriter {
  let baseline = opened.baseline.version_id;
  let pending: {id: string; expected: string; digest: string; bytes: Uint8Array; receipt: NotebookSourceSaveReceipt | null} | null = null;
  let saving: Promise<{baselineId: string}> | null = null;

  const validateReceipt = (receipt: NotebookSourceSaveReceipt, operation: NonNullable<typeof pending>) => {
    if (receipt.session_id !== opened.session_id || receipt.operation_id !== operation.id || receipt.byte_length !== operation.bytes.byteLength ||
      !Number.isSafeInteger(receipt.accepted_bytes) || receipt.accepted_bytes < 0 || receipt.accepted_bytes > operation.bytes.byteLength) throw new Error('notebook.source_invalid_receipt');
    operation.receipt = receipt;
    return receipt;
  };
  const finish = (receipt: NotebookSourceSaveReceipt, operation: NonNullable<typeof pending>): {baselineId: string} => {
    if (receipt.state !== 'saved' || !receipt.baseline || receipt.recovery_required || receipt.accepted_bytes !== operation.bytes.byteLength || receipt.baseline.sha256 !== operation.digest || receipt.baseline.byte_length !== operation.bytes.byteLength) {
      throw new Error(receipt.failure === 'source_changed' ? 'notebook.source_changed' : `notebook.source_${receipt.failure ?? receipt.state}`);
    }
    baseline = receipt.baseline.version_id;
    pending = null;
    return {baselineId: baseline};
  };
  const resume = async (operation: NonNullable<typeof pending>): Promise<{baselineId: string}> => {
    let receipt = operation.receipt;
    if (!receipt) {
      receipt = validateReceipt(await port.invoke('notebook.source_save_begin', {
        session_id: opened.session_id, operation_id: operation.id, expected_baseline_id: operation.expected,
        byte_length: operation.bytes.byteLength, sha256: operation.digest,
      }), operation);
    } else {
      receipt = validateReceipt(await port.invoke('notebook.source_save_status', {session_id: opened.session_id, operation_id: operation.id}), operation);
    }
    if (receipt.state === 'saved') return finish(receipt, operation);
    if (receipt.state !== 'staging' || receipt.recovery_required || receipt.failure !== null) throw new Error(receipt.failure === 'source_changed' ? 'notebook.source_changed' : `notebook.source_${receipt.failure ?? receipt.state}`);
    let offset = receipt.accepted_bytes;
    while (offset < operation.bytes.byteLength) {
      const bytes = operation.bytes.subarray(offset, Math.min(offset + CHUNK_BYTES, operation.bytes.byteLength));
      receipt = validateReceipt(await port.invoke('notebook.source_save_chunk', {
        session_id: opened.session_id, operation_id: operation.id, offset, bytes: Array.from(bytes),
      }), operation);
      if (receipt.state !== 'staging' || receipt.accepted_bytes !== offset + bytes.byteLength) throw new Error('notebook.source_invalid_staging_progress');
      offset = receipt.accepted_bytes;
    }
    try {receipt = validateReceipt(await port.invoke('notebook.source_save_commit', {session_id: opened.session_id, operation_id: operation.id}), operation);}
    catch (error) {
      // Never issue a second commit after a missing response; inspect this exact operation first.
      try {receipt = validateReceipt(await port.invoke('notebook.source_save_status', {session_id: opened.session_id, operation_id: operation.id}), operation);}
      catch {throw error;}
    }
    return finish(receipt, operation);
  };

  return {
    async write(bytes, expectedBaselineId, options = {}) {
      if (!opened.save_supported) throw new Error(`notebook.source_${opened.save_unavailable_reason ?? 'readonly'}`);
      if (bytes.byteLength > NOTEBOOK_SOURCE_LIMIT_BYTES) throw new Error('notebook.source_limit_exceeded');
      if (saving) throw new Error('notebook.source_save_in_progress');
      if (options.operationId !== undefined && !/^[A-Za-z0-9_.:-]{1,128}$/u.test(options.operationId)) throw new Error('notebook.source_operation_conflict');
      const task = (async () => {
        const digest = await digestNotebookBytes(bytes);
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
        if (expectedBaselineId !== baseline) throw new Error('notebook.source_baseline_mismatch');
        pending = {id: options.operationId ?? `notebook-save-${crypto.randomUUID()}`, expected: baseline, digest, bytes: bytes.slice(), receipt: null};
        return resume(pending);
      })();
      saving = task;
      try {return await task;} finally {saving = null;}
    },
    async queryStatus(operationId, expected) {
      if (!/^[A-Za-z0-9_.:-]{1,128}$/u.test(operationId) || expected.bytes.byteLength > NOTEBOOK_SOURCE_LIMIT_BYTES) throw new Error('notebook.source_operation_conflict');
      const digest = await digestNotebookBytes(expected.bytes);
      if (pending && (pending.id !== operationId || pending.digest !== digest || pending.expected !== expected.baselineId)) throw new Error('notebook.source_operation_conflict');
      const receipt = await port.invoke<NotebookSourceSaveReceipt>('notebook.source_save_status', {session_id: opened.session_id, operation_id: operationId});
      if (receipt.session_id !== opened.session_id || receipt.operation_id !== operationId || receipt.byte_length !== expected.bytes.byteLength ||
        !Number.isSafeInteger(receipt.accepted_bytes) || receipt.accepted_bytes < 0 || receipt.accepted_bytes > expected.bytes.byteLength) throw new Error('notebook.source_invalid_receipt');
      if (receipt.state === 'staging' && (!pending || receipt.recovery_required || receipt.failure !== null)) throw new Error('notebook.source_staging_recovery_required');
      if (receipt.state === 'saved') {
        if (!receipt.baseline || receipt.recovery_required || receipt.accepted_bytes !== expected.bytes.byteLength ||
          receipt.baseline.sha256 !== digest || receipt.baseline.byte_length !== expected.bytes.byteLength) throw new Error('notebook.source_invalid_receipt');
        if (pending) finish(receipt, pending);
      }
      return receipt;
    },
    async close() {
      if (saving) await saving;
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
      const result = await requireStandardFilePickerTool().saveFile({suggested_name: name, format: extension.replace(/^\./, ''), mime_type: mime, bytes: Array.from(bytes)});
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
