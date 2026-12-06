import { RefreshCw, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { LocalFileDirectoryBindingReceipt, LocalFileEntryView, ServerAuthorizationManagementRequest } from "../../../../../.tmp/yichen-contracts/index.js";
import { ServerAuthorizationPanel, type AuthorizationDirectoryChoice } from "../../components/server/server-authorization-panel.js";
import type { LocalFilesDirectoryBindingPort } from "../../platform/local-files-actions-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-mutation-key-lease.js";
import { createLocalServerAuthorizationRuntime, type ServerAuthorizationRuntimePort } from "../../platform/server-authorization-runtime.js";
import { fileErrorText } from "./local-files-presentation.js";
import { localFilesPendingReferences } from "./local-files-pending-reference.js";

function confirmedTarget(receipt: LocalFileDirectoryBindingReceipt): AuthorizationDirectoryChoice | null {
  return receipt.effect.state === "applied" && receipt.catalog_state === "confirmed" ? receipt.target : null;
}

export function scopedFolderAuthorizationRuntime(runtime: ServerAuthorizationRuntimePort,
  proveCurrentFolder: () => Promise<void>): ServerAuthorizationRuntimePort {
  return Object.freeze({ ...runtime, async manage(request: ServerAuthorizationManagementRequest) {
    if (runtime.source !== "local") throw new Error("server.owner_required");
    if (request.kind === "write") {
      if (!["save_template", "edit_member", "commit_overwrite"].includes(request.request.mutation.kind)) throw new Error("server.owner_required");
      try { await proveCurrentFolder(); }
      catch (cause) { throw new Error("local_files.directory_target_pending", { cause }); }
    } else if (!["snapshot", "operation_receipt", "preview_overwrite"].includes(request.kind)) throw new Error("server.owner_required");
    return runtime.manage(request);
  } });
}

export function LocalFilesDirectoryAuthorization({ folder, location, binding, referenceScope, isCurrent, onClose }: Readonly<{
  folder: LocalFileEntryView;
  location: string;
  binding: LocalFilesDirectoryBindingPort;
  referenceScope: string;
  isCurrent: () => boolean;
  onClose: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const active = useRef(false);
  const currentCheck = useRef(isCurrent);
  currentCheck.current = isCurrent;
  const [target, setTarget] = useState<AuthorizationDirectoryChoice | null>(null);
  const targetReference = useRef<AuthorizationDirectoryChoice | null>(null);
  const recovery = useMemo(() => {
    try { return { references: localFilesPendingReferences(), error: null }; }
    catch (error) { return { references: null, error }; }
  }, []);
  const pending = useRef<string | null>(recovery.references?.get(referenceScope)?.operationId ?? null);
  const currentPending = useRef(false);
  const [pendingId, setPendingId] = useState<string | null>(pending.current);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(recovery.error);
  const proofActive = useRef(false);

  const apply = useCallback((receipt: LocalFileDirectoryBindingReceipt): AuthorizationDirectoryChoice => {
    const choice = confirmedTarget(receipt);
    if (choice === null) {
      if (["rejected", "restored"].includes(receipt.effect.state) || receipt.catalog_state === "retired") {
        recovery.references?.finish(referenceScope, receipt.effect.operation_id);
        pending.current = null;
        if (active.current) setPendingId(null);
      }
      throw new Error(`local_files.${receipt.effect.failure ?? "directory_target_pending"}`);
    }
    recovery.references?.finish(referenceScope, receipt.effect.operation_id);
    pending.current = null;
    if (active.current) setPendingId(null);
    return choice;
  }, [recovery.references, referenceScope]);

  const prove = useCallback(async (): Promise<AuthorizationDirectoryChoice> => {
    if (folder.kind !== "directory" || !currentCheck.current()) throw new Error("local_files.stale_reference");
    if (recovery.references === null) throw recovery.error;
    if (pending.current === null) {
      const retained = recovery.references.get(referenceScope);
      if (retained !== null) {
        pending.current = retained.operationId;
        currentPending.current = false;
        if (active.current) setPendingId(retained.operationId);
      }
    }
    if (proofActive.current || pending.current !== null) throw new Error("local_files.directory_target_pending");
    proofActive.current = true;
    const operationId = new RemoteMutationKeyLease().keyFor("directory-binding");
    try { recovery.references.retain({ scope: referenceScope, operationId, label: "文件夹目标" }); }
    catch (cause) {
      proofActive.current = false;
      const retained = recovery.references.get(referenceScope);
      if (retained !== null) { pending.current = retained.operationId; currentPending.current = false; }
      if (active.current) { setError(cause); setPendingId(pending.current); }
      throw new Error("local_files.directory_target_pending", { cause });
    }
    pending.current = operationId;
    currentPending.current = true;
    if (active.current) { setBusy(true); setPendingId(operationId); setError(null); }
    try {
      const receipt = await binding.bindDirectory({ operation_id: operationId, directory_ref: folder.entry_ref,
        expected_revision: folder.revision, display_name: folder.display_name });
      if (!active.current || !currentCheck.current()) throw new Error("local_files.stale_reference");
      return apply(receipt);
    } catch (cause) {
      if (active.current) setError(cause);
      // Binding is identity metadata, not a permission write. Block the A1
      // request before dispatch without pretending its operation was sent.
      throw new Error("local_files.directory_target_pending");
    } finally {
      proofActive.current = false;
      if (active.current) setBusy(false);
    }
  }, [folder, binding, apply, recovery, referenceScope]);

  const runtime = useMemo(() => scopedFolderAuthorizationRuntime(createLocalServerAuthorizationRuntime(`local-files:${folder.entry_ref}`), async () => {
    const choice = await prove();
    const selected = targetReference.current;
    if (selected === null || choice.root_id !== selected.root_id || choice.directory_anchor !== selected.directory_anchor ||
      choice.root_security_generation !== selected.root_security_generation || choice.definition_version !== selected.definition_version)
      throw new Error("local_files.stale_reference");
  }), [folder.entry_ref, prove]);

  useEffect(() => {
    active.current = true;
    dialog.current?.showModal();
    close.current?.focus();
    if (pending.current === null) void prove().then(choice => {
      if (active.current) { targetReference.current = choice; setTarget(choice); }
    }).catch(() => {});
    return () => { active.current = false; dialog.current?.close(); };
  }, [prove]);

  async function recover() {
    const operationId = pending.current;
    if (operationId === null || proofActive.current) return;
    proofActive.current = true;
    setBusy(true);
    let proveSelected = false;
    try {
      const receipt = await binding.lookupDirectoryBinding(operationId);
      if (!active.current) return;
      if (receipt === null) { setError(new Error("local_files.directory_target_pending")); return; }
      const choice = apply(receipt);
      if (!currentPending.current) { proveSelected = true; return; }
      if (!currentCheck.current()) throw new Error("local_files.stale_reference");
      const original = targetReference.current;
      if (original !== null && (choice.directory_anchor !== original.directory_anchor || choice.root_id !== original.root_id ||
        choice.root_security_generation !== original.root_security_generation || choice.definition_version !== original.definition_version))
        throw new Error("local_files.stale_reference");
      targetReference.current = choice;
      setTarget(choice);
      setError(null);
    } catch (cause) { if (active.current) setError(cause); }
    finally {
      proofActive.current = false;
      if (active.current) {
        setBusy(false);
        if (proveSelected) void prove().then(choice => {
          if (active.current) { targetReference.current = choice; setTarget(choice); }
        }).catch(() => {});
      }
    }
  }

  const picker = useMemo(() => target === null ? undefined : { pick: async () => target,
    label: () => folder.display_name }, [target, folder.display_name]);
  return <dialog ref={dialog} className="local-files-authorization" aria-label={`文件夹授权 ${folder.display_name}`}
    onCancel={event => { event.preventDefault(); onClose(); }}>
    <div className="local-files-authorization__close"><button type="button" ref={close} title="关闭文件夹授权" aria-label="关闭文件夹授权" onClick={onClose}><X size={17} /></button></div>
    {error === null ? null : <p role="alert" className="surface-error">{fileErrorText(error)}</p>}
    {pendingId === null ? null : <div className="local-files__pending" role="status"><span>文件夹目标待核对</span><code>{pendingId}</code>
      <button type="button" disabled={busy} onClick={() => void recover()}><RefreshCw size={15} />查询原操作</button></div>}
    {target !== null || pendingId !== null || busy ? null : <button type="button" onClick={() => {
      void prove().then(choice => { if (active.current) { targetReference.current = choice; setTarget(choice); } }).catch(() => {});
    }}><RefreshCw size={15} />重新核对文件夹</button>}
    {target === null || picker === undefined ? <p role="status">{busy ? "正在核对文件夹目标" : "文件夹目标未确认"}：{location}</p> :
      <ServerAuthorizationPanel runtime={runtime} directoryPicker={picker} folderContext={{ ...target, location }} />}
  </dialog>;
}
