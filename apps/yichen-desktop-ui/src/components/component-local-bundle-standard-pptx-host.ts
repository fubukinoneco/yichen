import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import { assertComponentStandardToolFeature, requireComponentStandardToolAuthorization } from "./component-standard-tool-authority.js";
import { createBoundedRpcByteTransfers } from "../tools/component-user-data/bounded-rpc-transfer.js";
import {
  TEXT_EDITOR_FRONTEND_FEATURE_SLICES,
  TEXT_EDITOR_FRONTEND_PACKAGE_ID,
} from "../tools/standard-tools/text-editor-metadata.js";
import type { NativeDeckDocument, OfficeExportResult, OfficeLossConsent } from "../tools/office/contracts/index.js";
import { EXCHANGE_LIMITS, OfficeExchangeError } from "../tools/office/exchange/common.js";
import { exportPptx } from "../tools/office/exchange/pptx-export-client.js";

const methods = new Set(["pptxExportBegin", "pptxExportChunk", "pptxExportCommit", "pptxExportRelease",
  "pptxExportResultRead", "pptxExportResultRelease"]);
const fail = () => Object.assign(new Error("component.port_request_invalid"), { code: "component.port_request_invalid" });
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail();
}

/** Only the original fixed PPTX worker wrapper is reachable, under the captured runtime's exchange grant. */
export function createLocalComponentStandardPptxHost(ports: Readonly<{
  runtime: ComponentAuthorRuntimePort;
  isCurrent: () => boolean;
}>) {
  const transfers = createBoundedRpcByteTransfers({ isCurrent: ports.isCurrent });
  const authorize = () => assertComponentStandardToolFeature(requireComponentStandardToolAuthorization(ports.runtime,
    TEXT_EDITOR_FRONTEND_PACKAGE_ID, TEXT_EDITOR_FRONTEND_FEATURE_SLICES), "text.document.exchange");
  const publishMetadata = (value: unknown) => transfers.publishRead(new TextEncoder().encode(JSON.stringify(value)), EXCHANGE_LIMITS.maxInputBytes);
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      switch (method) {
        case "pptxExportBegin":
          exact(input, ["call_id", "size_bytes", "sha256"]);
          authorize();
          return transfers.beginWrite({ call_id: input.call_id as string, size_bytes: input.size_bytes as number, sha256: input.sha256 as string },
            EXCHANGE_LIMITS.maxInputBytes, "pptx", async body => {
              let request: unknown;
              try { request = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body)); }
              catch { throw fail(); }
              exact(request, ["document", "consent"]);
              if (!request.document || typeof request.document !== "object" || Array.isArray(request.document)
                || !("kind" in request.document) || request.document.kind !== "deck") throw fail();
              if (request.consent !== null) {
                exact(request.consent, ["acceptedLossCodes"]);
                if (!Array.isArray(request.consent.acceptedLossCodes)
                  || !request.consent.acceptedLossCodes.every(code => typeof code === "string")) throw fail();
              }
              authorize();
              let result: OfficeExportResult;
              try {
                result = await exportPptx(request.document as NativeDeckDocument,
                  request.consent === null ? {} : { consent: request.consent as OfficeLossConsent });
              } catch (cause) {
                if (!(cause instanceof OfficeExchangeError)) throw cause;
                return { metadata: await publishMetadata({ ok: false, code: cause.code, message: cause.message, losses: cause.losses }), bytes: null };
              }
              const { bytes, ...metadata } = result;
              const reference = await transfers.publishRead(bytes, EXCHANGE_LIMITS.maxInputBytes);
              try { return { metadata: await publishMetadata({ ok: true, result: metadata }), bytes: reference }; }
              catch (cause) { transfers.releaseRead(reference.result_ref); throw cause; }
            });
        case "pptxExportChunk":
          exact(input, ["stage_ref", "offset", "bytes"]);
          return transfers.appendWrite(input.stage_ref as string, input.offset as number, input.bytes as readonly number[]);
        case "pptxExportCommit":
          exact(input, ["stage_ref"]);
          return transfers.commitWrite(input.stage_ref as string);
        case "pptxExportRelease":
          exact(input, ["stage_ref"]);
          transfers.releaseWrite(input.stage_ref as string); return null;
        case "pptxExportResultRead":
          exact(input, ["result_ref", "offset"]);
          return transfers.read(input.result_ref as string, input.offset as number);
        case "pptxExportResultRelease":
          exact(input, ["result_ref"]);
          transfers.releaseRead(input.result_ref as string); return null;
        default: throw fail();
      }
    },
    retire: transfers.retire,
  });
}
