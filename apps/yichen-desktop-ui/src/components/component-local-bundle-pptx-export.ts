import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import { receiveBoundedRpcBytes, sendBoundedRpcBytes, type BoundedRpcBytes } from "../tools/component-user-data/bounded-rpc-transfer.js";
import type { NativeDeckDocument, OfficeConversionLoss, OfficeExportResult } from "../tools/office/contracts/index.js";
import { EXCHANGE_LIMITS, OfficeExchangeError, type ExchangeOptions } from "../tools/office/exchange/common.js";

type ExportReferences = Readonly<{ metadata: BoundedRpcBytes; bytes: BoundedRpcBytes | null }>;
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
let bound: ReturnType<typeof createComponentAuthorRpc> | undefined;
const invalidResult = () => new OfficeExchangeError("conversion_failed", "The PPTX exporter returned an invalid byte result.");

/** Fixed local bootstrap only. The host owns identity, authorization and the worker URL. */
export function bindLocalComponentPptxExport(rpc: ReturnType<typeof createComponentAuthorRpc>): void {
  if (bound !== undefined) throw new OfficeExchangeError("environment_unavailable", "The local PPTX export port is already bound.");
  bound = rpc;
}

export async function exportPptx(document: NativeDeckDocument, options: ExchangeOptions = {}): Promise<OfficeExportResult> {
  assertNotAborted(options.signal);
  if (options.workerUrl !== undefined)
    throw new OfficeExchangeError("environment_unavailable", "Component exports use the host's fixed Office worker.");
  const rpc = bound;
  if (rpc === undefined || !rpc.isCurrent())
    throw new OfficeExchangeError("environment_unavailable", "PPTX export requires a bound local component standard tool.");
  const consent = options.consent;
  if (consent !== undefined && (!record(consent) || Object.keys(consent).length !== 1 || !Array.isArray(consent.acceptedLossCodes)
    || !consent.acceptedLossCodes.every(code => typeof code === "string")))
    throw new OfficeExchangeError("invalid_source", "PPTX loss consent must contain accepted loss codes.");
  let body: Uint8Array;
  try { body = new TextEncoder().encode(JSON.stringify({ document, consent: consent ?? null })); }
  catch { throw new OfficeExchangeError("invalid_source", "PPTX export requires a serializable deck document."); }
  if (body.length > EXCHANGE_LIMITS.maxInputBytes)
    throw new OfficeExchangeError("limit_exceeded", "Office input exceeds 32 MiB.");
  let stageRef: string | undefined;
  let metadataRef: string | undefined;
  let bytesRef: string | undefined;
  const release = async (reference: string) => { await rpc.call("pptxExportResultRelease", { result_ref: reference }); };
  try {
    assertNotAborted(options.signal);
    const references = await sendBoundedRpcBytes<ExportReferences>(body, EXCHANGE_LIMITS.maxInputBytes, {
      begin: async input => {
        const stage = await rpc.call<{ stage_ref: string; next_offset: number }>("pptxExportBegin", { ...input });
        stageRef = stage.stage_ref; return stage;
      },
      append: (stage, offset, bytes) => rpc.call("pptxExportChunk", { stage_ref: stage, offset, bytes }),
      commit: stage => rpc.call("pptxExportCommit", { stage_ref: stage }),
      release: async stage => { await rpc.call("pptxExportRelease", { stage_ref: stage }); stageRef = undefined; },
    });
    if (!record(references) || !record(references.metadata) || !(references.bytes === null || record(references.bytes))) throw invalidResult();
    metadataRef = references.metadata.result_ref;
    bytesRef = references.bytes?.result_ref;
    const metadataBytes = await receiveBoundedRpcBytes(references.metadata, EXCHANGE_LIMITS.maxInputBytes,
      (reference, offset) => rpc.call("pptxExportResultRead", { result_ref: reference, offset }),
      async reference => { await release(reference); metadataRef = undefined; });
    let metadata: unknown;
    try { metadata = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(metadataBytes)); }
    catch { throw invalidResult(); }
    if (!record(metadata)) throw invalidResult();
    if (metadata.ok === false) {
      if (references.bytes !== null || typeof metadata.code !== "string" || typeof metadata.message !== "string" || !Array.isArray(metadata.losses))
        throw invalidResult();
      throw new OfficeExchangeError(metadata.code as OfficeExchangeError["code"], metadata.message, metadata.losses as OfficeConversionLoss[]);
    }
    if (metadata.ok !== true || !record(metadata.result) || typeof metadata.result.suggestedName !== "string"
      || typeof metadata.result.mime !== "string" || !record(metadata.result.profile)
      || metadata.result.profile.format !== "pptx" || !Array.isArray(metadata.result.losses) || references.bytes === null) throw invalidResult();
    const bytes = await receiveBoundedRpcBytes(references.bytes, EXCHANGE_LIMITS.maxInputBytes,
      (reference, offset) => rpc.call("pptxExportResultRead", { result_ref: reference, offset }),
      async reference => { await release(reference); bytesRef = undefined; });
    assertNotAborted(options.signal);
    return { bytes, suggestedName: metadata.result.suggestedName, mime: metadata.result.mime,
      profile: metadata.result.profile as OfficeExportResult["profile"], losses: metadata.result.losses as OfficeConversionLoss[] };
  } catch (cause) {
    if (stageRef !== undefined) await rpc.call("pptxExportRelease", { stage_ref: stageRef }).catch(() => undefined);
    if (metadataRef !== undefined) await release(metadataRef).catch(() => undefined);
    if (bytesRef !== undefined) await release(bytesRef).catch(() => undefined);
    assertNotAborted(options.signal);
    throw cause;
  }
}

function assertNotAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new OfficeExchangeError("aborted", "Conversion was cancelled.");
}
