import { invoke } from "@tauri-apps/api/core";

export type DatabaseWorkspaceCommand =
  | "database_status"
  | "database_reconnect"
  | "database_bind"
  | "database_enqueue"
  | "database_cancel"
  | "database_reconcile"
  | "database_slices"
  | "database_slice_content"
  | "database_slice_image"
  | "database_collections"
  | "database_collection_create"
  | "database_collection_detail"
  | "database_collection_members"
  | "database_collection_search_page"
  | "database_settings_load"
  | "database_settings_save"
  | "database_settings_framework";

type KnowledgeWorkspaceCommand =
  | "knowledge_workspace_load"
  | "knowledge_entries"
  | "knowledge_learning_start"
  | "knowledge_internalize_start"
  | "knowledge_settings_load"
  | "knowledge_settings_save"
  | "knowledge_settings_framework";

export type IndexWorkspaceCommand =
  | DatabaseWorkspaceCommand
  | KnowledgeWorkspaceCommand;

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export class IndexWorkspaceError extends Error {
  constructor(readonly code: string) {
    super(code);
  }
}

export const invalidWorkspaceResponse =
  "resource.index_workspace.invalid_response";
export const unconfirmedWorkspaceResponse =
  "resource.index_workspace.response_unconfirmed";

export function failureCode(value: unknown): string {
  return value instanceof IndexWorkspaceError
    ? value.code
    : unconfirmedWorkspaceResponse;
}

export function publicCode(value: unknown): string | null {
  return typeof value === "string" &&
    /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/.test(value)
    ? value
    : null;
}

export function isWorkspaceRejection(code: string): boolean {
  return (
    /(?:^|\.)(?:invalid_request|invalid_arguments|command_unavailable|owner_scope_unavailable|local_owner_surface_required|settings_invalid|settings_unavailable)$/.test(
      code,
    ) ||
    code === "resource_manager.database_settings_invalid" ||
    code.startsWith("identity.")
  );
}

export async function requestIndexWorkspace(
  command: IndexWorkspaceCommand,
  args: Record<string, unknown> = {},
): Promise<unknown> {
  try {
    return await invoke("resource_manager_index_command", {
      request: { command, args },
    });
  } catch (error) {
    const code = publicCode(error);
    throw new IndexWorkspaceError(
      code?.includes(".") ? code : unconfirmedWorkspaceResponse,
    );
  }
}
