import type { ModPendingInstallRecord } from "../../../../.tmp/yichen-contracts/index.js";
import { conversationSessionMutationId } from "./conversation-session-runtime.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type RepositoryPluginCandidate = Readonly<{
  candidateId: string;
  pendingId: string;
  zipSha256: string;
  packageDigest: string;
  displayName: string;
  version: string;
}>;

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export async function previewRepositoryConversationPlugin(record: ModPendingInstallRecord): Promise<RepositoryPluginCandidate> {
  if (record.package.package_kind !== "conversation_plugin") throw new DesktopRuntimeError("mod_store.plugin_delivery_wrong_kind", "");
  const requestId = conversationSessionMutationId();
  const response: unknown = await invokeDesktopCommand(
    "mod_store_runtime_preview_conversation_plugin", "mod_store.runtime.preview_conversation_plugin", {
      contract_version: 1,
      request_id: requestId,
      pending_id: record.pending_id,
      expected_zip_sha256: record.package.zip_sha256,
    },
  );
  if (!object(response) || response.status !== "review_required" || response.request_id !== requestId ||
    response.pending_id !== record.pending_id || response.zip_sha256 !== record.package.zip_sha256 ||
    typeof response.candidate_id !== "string" || !/^[a-f0-9]{32}$/u.test(response.candidate_id) ||
    !object(response.plugin) || response.plugin.enabled !== false || response.plugin.plugin_id !== record.package.package_id ||
    response.plugin.version !== record.package.version_label || typeof response.plugin.display_name !== "string" ||
    !response.plugin.display_name.trim() || response.plugin.display_name.length > 160 ||
    typeof response.plugin.package_digest !== "string" || !/^[a-f0-9]{64}$/u.test(response.plugin.package_digest)) {
    throw new DesktopRuntimeError("mod_store.plugin_delivery_preview_unconfirmed", "");
  }
  return {
    candidateId: response.candidate_id, pendingId: record.pending_id, zipSha256: record.package.zip_sha256,
    packageDigest: response.plugin.package_digest,
    displayName: response.plugin.display_name, version: record.package.version_label,
  };
}
