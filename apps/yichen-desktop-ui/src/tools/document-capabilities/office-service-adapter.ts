import type { DocumentDetection, DocumentFeature, DocumentFormat } from "./document-capabilities.js";
import { DocumentCapabilityError, OFFICE_DOCUMENT_FORMATS } from "./document-capabilities.js";

export type OfficeSessionDescriptor = Readonly<{
  sessionId: string;
  channelId: string;
  frameUrl: string;
  origin: string;
  mode: "read" | "edit";
  format: DocumentFormat;
  engineId: string;
  engineVersion: string;
  expiresAt: number;
  roundTripValidated: boolean;
  preservedFeatures: ReadonlyArray<DocumentFeature>;
  quickEditing: boolean;
  readonlyEnforced: boolean;
}>;

export type OfficeServiceConfiguration = Readonly<{
  serviceId: string;
  origin: string;
  allowedFormats: ReadonlyArray<DocumentFormat>;
  /** The host must supply an authenticated, scoped transport. No service is installed or started here. */
  protocolVersion: 1;
  maxExportBytes?: number;
}>;

export type OfficeOpenRequest = Readonly<{
  sourceSessionId: string;
  baselineId: string;
  displayName: string;
  detection: DocumentDetection;
  mode: "read" | "edit";
}>;

export type OfficeServiceCommand =
  | Readonly<{ operation: "open"; protocolVersion: 1; serviceId: string; sourceSessionId: string; baselineId: string; displayName: string; format: DocumentFormat; mode: "read" | "edit"; allowMacros: false; allowExternalNetwork: false; requireOriginalFormat: true; requireReadonlyEnforcement: boolean }>
  | Readonly<{ operation: "export_original"; protocolVersion: 1; serviceId: string; sessionId: string; baselineId: string }>
  | Readonly<{ operation: "export_copy"; protocolVersion: 1; serviceId: string; sessionId: string; baselineId: string }>
  | Readonly<{ operation: "acknowledge_saved"; protocolVersion: 1; serviceId: string; sessionId: string; previousBaselineId: string; baselineId: string }>
  | Readonly<{ operation: "set_mode"; protocolVersion: 1; serviceId: string; sessionId: string; mode: "read" | "edit"; requireReadonlyEnforcement: boolean }>
  | Readonly<{ operation: "close"; protocolVersion: 1; serviceId: string; sessionId: string }>;

export type OfficeServiceResponse =
  | Readonly<{ status: "opened"; protocolVersion: 1; session: OfficeSessionDescriptor; engineKind: "professional_office" }>
  | Readonly<{ status: "exported"; protocolVersion: 1; sessionId: string; baselineId: string; format: DocumentFormat; bytes: Uint8Array }>
  | Readonly<{ status: "acknowledged" | "closed"; protocolVersion: 1; sessionId: string }>
  | Readonly<{ status: "mode_updated"; protocolVersion: 1; session: OfficeSessionDescriptor }>
  | Readonly<{ status: "failed"; protocolVersion: 1; code: string }>;

export type OfficeServiceTransport = Readonly<{
  execute(command: OfficeServiceCommand, options?: Readonly<{ signal?: AbortSignal }>): Promise<OfficeServiceResponse>;
}>;

export type OfficeSessionHandle = Readonly<{
  descriptor: OfficeSessionDescriptor;
  exportOriginal(baselineId: string): Promise<Uint8Array>;
  exportDraftCopy(baselineId: string): Promise<Uint8Array>;
  acknowledgeSaved(previousBaselineId: string, baselineId: string): Promise<void>;
  setMode(mode: "read" | "edit"): Promise<OfficeSessionDescriptor>;
  close(): Promise<void>;
}>;

export type OfficeServiceAdapter = Readonly<{
  serviceId: string;
  supports(format: DocumentFormat): boolean;
  open(request: OfficeOpenRequest, signal?: AbortSignal): Promise<OfficeSessionHandle>;
}>;

export class OfficeServiceError extends Error {
  constructor(readonly code: "engine_unavailable" | "invalid_service_response" | "service_failed" | "session_closed" | "session_expired", options?: ErrorOptions) {
    super(`document.office.${code}`, options);
    this.name = "OfficeServiceError";
  }
}

export function createOfficeServiceAdapter(configuration: OfficeServiceConfiguration, transport: OfficeServiceTransport): OfficeServiceAdapter {
  const origin = configuredOrigin(configuration.origin);
  const maxExportBytes = configuration.maxExportBytes ?? 64 * 1024 * 1024;
  if (configuration.protocolVersion !== 1 || !configuration.serviceId.trim() || !Number.isSafeInteger(maxExportBytes) || maxExportBytes < 1 || maxExportBytes > 64 * 1024 * 1024) {
    throw new OfficeServiceError("engine_unavailable");
  }
  const formats = new Set(configuration.allowedFormats.filter((format) => OFFICE_DOCUMENT_FORMATS.includes(format)));
  const execute = async (command: OfficeServiceCommand, signal?: AbortSignal): Promise<OfficeServiceResponse> => {
    if (signal?.aborted) throw signal.reason ?? new Error("document.office.aborted");
    const response = await transport.execute(command, signal ? { signal } : {});
    if (response.protocolVersion !== 1) throw new OfficeServiceError("invalid_service_response");
    if (response.status === "failed") throw new OfficeServiceError("service_failed");
    return response;
  };
  return Object.freeze({
    serviceId: configuration.serviceId,
    supports: (format: DocumentFormat) => formats.has(format),
    open: async (request: OfficeOpenRequest, signal?: AbortSignal): Promise<OfficeSessionHandle> => {
      if (!formats.has(request.detection.format) || !request.detection.verified) throw new OfficeServiceError("engine_unavailable");
      const response = await execute({
        operation: "open", protocolVersion: 1, serviceId: configuration.serviceId,
        sourceSessionId: request.sourceSessionId, baselineId: request.baselineId, displayName: request.displayName,
        format: request.detection.format, mode: request.mode, allowMacros: false, allowExternalNetwork: false,
        requireOriginalFormat: true, requireReadonlyEnforcement: request.mode === "read",
      }, signal);
      if (response.status !== "opened") throw new OfficeServiceError("invalid_service_response");
      const candidate = response.session;
      let descriptor: OfficeSessionDescriptor;
      try {
        const frame = new URL(candidate.frameUrl);
        if (response.engineKind !== "professional_office" || frame.origin !== origin || candidate.origin !== origin || frame.username || frame.password ||
          candidate.format !== request.detection.format || candidate.mode !== request.mode ||
          !candidate.sessionId || !candidate.channelId || !candidate.engineId || !candidate.engineVersion ||
          !Number.isFinite(candidate.expiresAt) || candidate.expiresAt <= Date.now() ||
          (request.mode === "read" && candidate.readonlyEnforced !== true) ||
          (request.mode === "edit" && (candidate.roundTripValidated !== true || request.detection.features.some((feature) => !candidate.preservedFeatures.includes(feature))))) {
          throw new OfficeServiceError("invalid_service_response");
        }
        descriptor = Object.freeze({ ...candidate, preservedFeatures: Object.freeze([...candidate.preservedFeatures]) });
      } catch (cause) {
        if (candidate?.sessionId) {
          try { await execute({ operation: "close", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: candidate.sessionId }); } catch { /* Original validation failure stays primary. */ }
        }
        throw new OfficeServiceError("invalid_service_response", { cause });
      }
      let closed = false;
      let closePromise: Promise<void> | null = null;
      const assertOpen = () => {
        if (closed) throw new OfficeServiceError("session_closed");
        if (descriptor.expiresAt <= Date.now()) throw new OfficeServiceError("session_expired");
      };
      return Object.freeze({
        get descriptor() { return descriptor; },
        setMode: async (mode: "read" | "edit"): Promise<OfficeSessionDescriptor> => {
          assertOpen();
          if (descriptor.mode === mode) return descriptor;
          const update = await execute({ operation: "set_mode", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: descriptor.sessionId, mode, requireReadonlyEnforcement: mode === "read" });
          if (update.status !== "mode_updated") throw new OfficeServiceError("invalid_service_response");
          const candidate = update.session;
          let frame: URL;
          try { frame = new URL(candidate.frameUrl); } catch { throw new OfficeServiceError("invalid_service_response"); }
          if (candidate.sessionId !== descriptor.sessionId || candidate.channelId !== descriptor.channelId || candidate.format !== descriptor.format ||
            candidate.engineId !== descriptor.engineId || candidate.engineVersion !== descriptor.engineVersion || candidate.mode !== mode || candidate.origin !== origin || frame.origin !== origin || frame.username || frame.password ||
            candidate.expiresAt <= Date.now() || (mode === "read" && candidate.readonlyEnforced !== true) ||
            (mode === "edit" && (candidate.roundTripValidated !== true || request.detection.features.some((feature) => !candidate.preservedFeatures.includes(feature))))) throw new OfficeServiceError("invalid_service_response");
          descriptor = Object.freeze({ ...candidate, preservedFeatures: Object.freeze([...candidate.preservedFeatures]) });
          return descriptor;
        },
        exportOriginal: async (baselineId: string): Promise<Uint8Array> => {
          assertOpen();
          if (descriptor.mode !== "edit") throw new DocumentCapabilityError("readonly_projection", "save");
          const exported = await execute({ operation: "export_original", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: descriptor.sessionId, baselineId });
          if (exported.status !== "exported" || exported.sessionId !== descriptor.sessionId || exported.baselineId !== baselineId || exported.format !== descriptor.format ||
            !(exported.bytes instanceof Uint8Array) || exported.bytes.byteLength < 1 || exported.bytes.byteLength > maxExportBytes) throw new OfficeServiceError("invalid_service_response");
          assertOpen();
          return exported.bytes.slice();
        },
        exportDraftCopy: async (baselineId: string): Promise<Uint8Array> => {
          assertOpen();
          if (!descriptor.roundTripValidated || request.detection.features.some((feature) => !descriptor.preservedFeatures.includes(feature))) throw new DocumentCapabilityError("feature_not_roundtrippable", "save");
          const exported = await execute({ operation: "export_copy", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: descriptor.sessionId, baselineId });
          if (exported.status !== "exported" || exported.sessionId !== descriptor.sessionId || exported.baselineId !== baselineId || exported.format !== descriptor.format ||
            !(exported.bytes instanceof Uint8Array) || exported.bytes.byteLength < 1 || exported.bytes.byteLength > maxExportBytes) throw new OfficeServiceError("invalid_service_response");
          assertOpen();
          return exported.bytes.slice();
        },
        acknowledgeSaved: async (previousBaselineId: string, baselineId: string): Promise<void> => {
          assertOpen();
          const receipt = await execute({ operation: "acknowledge_saved", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: descriptor.sessionId, previousBaselineId, baselineId });
          if (receipt.status !== "acknowledged" || receipt.sessionId !== descriptor.sessionId) throw new OfficeServiceError("invalid_service_response");
        },
        close: () => {
          if (closePromise !== null) return closePromise;
          closed = true;
          closePromise = execute({ operation: "close", protocolVersion: 1, serviceId: configuration.serviceId, sessionId: descriptor.sessionId }).then((receipt) => {
            if (receipt.status !== "closed" || receipt.sessionId !== descriptor.sessionId) throw new OfficeServiceError("invalid_service_response");
          });
          return closePromise;
        },
      });
    },
  });
}

function configuredOrigin(value: string): string {
  let url: URL;
  try { url = new URL(value); } catch (cause) { throw new OfficeServiceError("engine_unavailable", { cause }); }
  const loopback = ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname);
  if ((url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) || url.username || url.password || url.pathname !== "/" || url.search || url.hash || (typeof location !== "undefined" && location.origin === url.origin)) {
    throw new OfficeServiceError("engine_unavailable");
  }
  return url.origin;
}

export type OfficeFrameEvent = Readonly<{ protocolVersion: 1; sessionId: string; channelId: string; operation: "save_requested" | "dirty_changed"; dirty?: boolean }>;

export function acceptOfficeFrameEvent(descriptor: OfficeSessionDescriptor, event: Readonly<{ origin: string; data: unknown }>): OfficeFrameEvent | null {
  if (event.origin !== descriptor.origin || descriptor.expiresAt <= Date.now() || event.data === null || typeof event.data !== "object") return null;
  const data = event.data as Partial<OfficeFrameEvent>;
  if (data.protocolVersion !== 1 || data.sessionId !== descriptor.sessionId || data.channelId !== descriptor.channelId ||
    (data.operation !== "save_requested" && data.operation !== "dirty_changed") || (data.operation === "dirty_changed" && typeof data.dirty !== "boolean")) return null;
  return data as OfficeFrameEvent;
}
