import type {
  CanonicalFileMediaSourceOpenRequest,
  CanonicalFileMediaSourceOpenResult,
  MediaSourceFingerprintRequest,
  MediaSourceFingerprintResult,
  MediaSourceOpenRequest,
  MediaSourceOpenResult,
  MediaSourceReleaseRequest,
  MediaSourceReleaseResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentMediaSourceProvider } from "../../../yichen-desktop-ui/src/components/component-standard-tool-media-source-provider.js";
import type { ComponentToolScope } from "./component-tools/dispatcher.js";

export type ComponentNativeMediaPort = Readonly<{
  open(request: MediaSourceOpenRequest): Promise<MediaSourceOpenResult>;
  release(request: MediaSourceReleaseRequest): Promise<MediaSourceReleaseResult>;
  fingerprint(request: MediaSourceFingerprintRequest): Promise<MediaSourceFingerprintResult>;
  openCanonicalFile?(request: CanonicalFileMediaSourceOpenRequest): Promise<CanonicalFileMediaSourceOpenResult>;
}>;

const identifier = (value: string) => /^[A-Za-z0-9._:-]{1,128}$/u.test(value);
const fingerprint = (value: string) => /^[0-9a-f]{64}$/u.test(value);
const error = (code: string) => Object.assign(new Error(code), { code });
const canonicalFields = ["component_id", "instance_id", "call_id", "directory_ref", "cursor",
  "entry_ref", "expected_revision", "kind"];
const sourceFields = ["source_id", "url", "content_fingerprint", "display_name", "mime_type",
  "size_bytes", "expires_at_unix_ms"];
const exactKeys = (value: object, keys: readonly string[]) =>
  Object.keys(value).length === keys.length && Object.keys(value).every(key => keys.includes(key));
const opaque = (value: string) => /^[0-9a-fA-F]{64}$/u.test(value);
const originalRevision = (value: string) => /^[\x00-\x7f]{1,128}$/u.test(value) && !/[\t\n\v\f\r ]/u.test(value);
const managedUrl = (sourceId: string, url: string) =>
  url === `http://yichen-media.localhost/${sourceId}` || url === `yichen-media://localhost/${sourceId}`;

/** All callbacks are fixed native methods on this original raw-Wry port, not Host file calls. */
export function createComponentNativeMediaProvider(
  captured: ComponentToolScope,
  port: ComponentNativeMediaPort,
  isCurrent: () => boolean,
): ComponentMediaSourceProvider {
  const scope = Object.freeze({ ...captured });
  const openCanonicalFile = port.openCanonicalFile?.bind(port);
  const check = (request: { component_id: string; instance_id: string }) => {
    if (!isCurrent()) throw error("component.tool_port_retired");
    if (request.component_id !== scope.componentId || request.instance_id !== scope.instanceId) {
      throw error("component.tool_scope_invalid");
    }
  };
  const sources = new Map<string, MediaSourceOpenResult>();
  const hashing = new Map<string, Promise<MediaSourceFingerprintResult>>();
  return Object.freeze({
    networkReferenceAvailable: false,
    ...(openCanonicalFile === undefined ? {} : {
      async openCanonicalFileReference(request: CanonicalFileMediaSourceOpenRequest) {
        if (typeof request !== "object" || request === null || !exactKeys(request, canonicalFields)) {
          throw error("media_source.request_invalid");
        }
        check(request);
        if (typeof request.call_id !== "string" || !/^[A-Za-z0-9_-]{1,96}$/u.test(request.call_id)
          || typeof request.directory_ref !== "string" || !opaque(request.directory_ref)
          || !(request.cursor === null || (typeof request.cursor === "string" && opaque(request.cursor)))
          || typeof request.entry_ref !== "string" || !opaque(request.entry_ref)
          || typeof request.expected_revision !== "string" || !originalRevision(request.expected_revision)
          || !["audio", "video"].includes(request.kind)) throw error("media_source.request_invalid");
        const input = Object.freeze({ ...request });
        const result = await openCanonicalFile(input);
        check(input);
        const source = result?.source;
        if (typeof result !== "object" || result === null || !exactKeys(result, ["source", "resources_draining"])
          || typeof result.resources_draining !== "boolean" || typeof source !== "object" || source === null
          || !exactKeys(source, sourceFields) || typeof source.source_id !== "string" || !identifier(source.source_id)
          || !managedUrl(source.source_id, source.url)
          || typeof source.display_name !== "string" || !source.display_name.trim()
          || [...source.display_name].length > 256 || source.display_name.includes("\0")
          || typeof source.mime_type !== "string" || !source.mime_type.startsWith(`${input.kind}/`)
          || source.mime_type.length <= input.kind.length + 1 || source.mime_type.length > 128
          || !/^[\x21-\x7e]+$/u.test(source.mime_type)
          || !Number.isSafeInteger(source.size_bytes) || source.size_bytes <= 0
          || !Number.isSafeInteger(source.expires_at_unix_ms) || source.expires_at_unix_ms <= Date.now()
          || typeof source.content_fingerprint !== "string" || !fingerprint(source.content_fingerprint)) {
          throw error("media_source.response_binding_invalid");
        }
        sources.set(source.source_id, Object.freeze({ ...source }));
        return result;
      },
    }),
    async openReference(request) {
      check(request);
      if (!identifier(request.reference_id) || !["audio", "video"].includes(request.kind)
        || !request.mime_type.startsWith(`${request.kind}/`) || !request.display_name.trim()) {
        throw error("media_source.request_invalid");
      }
      const source = await port.open(request);
      check(request);
      if (!identifier(source.source_id) || !managedUrl(source.source_id, source.url)
        || source.display_name !== request.display_name || source.mime_type !== request.mime_type
        || !Number.isSafeInteger(source.size_bytes) || source.size_bytes <= 0
        || !Number.isSafeInteger(source.expires_at_unix_ms) || source.expires_at_unix_ms <= Date.now()
        || (source.content_fingerprint !== null && !fingerprint(source.content_fingerprint))) {
        throw error("media_source.response_binding_invalid");
      }
      sources.set(source.source_id, Object.freeze({ ...source }));
      return source;
    },
    async releaseReference(request) {
      check(request);
      if (!identifier(request.source_id)) throw error("media_source.request_invalid");
      const result = await port.release(request);
      check(request);
      if (result.source_id !== request.source_id || typeof result.released !== "boolean") {
        throw error("media_source.response_binding_invalid");
      }
      sources.delete(request.source_id);
      hashing.delete(request.source_id);
      return result;
    },
    async openNetworkReference(request) {
      check(request);
      // A local managed URL is never evidence that Host or upstream media is available.
      throw error("remote.component_network_media_unsupported");
    },
    resolveFingerprint(request) {
      check(request);
      const source = sources.get(request.source_id);
      if (source === undefined) return Promise.reject(error("media_source.reference_invalid"));
      if (source.content_fingerprint !== null) {
        return Promise.resolve({ source_id: request.source_id, content_fingerprint: source.content_fingerprint });
      }
      const existing = hashing.get(request.source_id);
      if (existing !== undefined) return existing;
      const pending = port.fingerprint(request).then(result => {
        check(request);
        if (sources.get(request.source_id) !== source || result.source_id !== request.source_id
          || !fingerprint(result.content_fingerprint)) throw error("media_source.response_binding_invalid");
        sources.set(request.source_id, Object.freeze({ ...source, content_fingerprint: result.content_fingerprint }));
        return result;
      }).finally(() => { if (hashing.get(request.source_id) === pending) hashing.delete(request.source_id); });
      hashing.set(request.source_id, pending);
      return pending;
    },
  });
}
