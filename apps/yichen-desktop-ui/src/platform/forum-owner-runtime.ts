import type {
  ServerForumControlCreateBoardRequest,
  ServerForumControlCreateTagRequest,
  ServerForumControlMergeBoardRequest,
  ServerForumControlSetBoardRolesRequest,
  ServerForumControlSnapshot as ServerForumControlSnapshotContract,
  ServerForumControlSnapshotRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const SNAPSHOT_COMMAND = "server.control.forum_snapshot";
const CREATE_BOARD_COMMAND = "server.control.forum_board_create";
const CREATE_TAG_COMMAND = "server.control.forum_tag_create";
const MERGE_BOARD_COMMAND = "server.control.forum_board_merge";
const SET_BOARD_ROLES_COMMAND = "server.control.forum_board_roles_set";

export type ForumOwnerSnapshot = Readonly<ServerForumControlSnapshotContract>;

export interface ForumOwnerRuntimePort {
  snapshot(): Promise<ForumOwnerSnapshot>;
  createBoard(
    displayName: string,
    description: string,
    sortOrder: number,
  ): Promise<ForumOwnerSnapshot>;
  createTag(label: string): Promise<ForumOwnerSnapshot>;
  mergeBoard(
    sourceBoardId: string,
    targetBoardId: string,
  ): Promise<ForumOwnerSnapshot>;
  setBoardRoles(
    boardId: string,
    allowedRoleIds: ReadonlyArray<string>,
  ): Promise<ForumOwnerSnapshot>;
}

export type ForumOwnerCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createForumOwnerRuntime(
  invokeCommand: ForumOwnerCommandInvoker = invokeDesktopCommand,
): ForumOwnerRuntimePort {
  let snapshotInFlight: Promise<ForumOwnerSnapshot> | null = null;
  return {
    snapshot() {
      if (snapshotInFlight !== null) return snapshotInFlight;
      const request = invokeCommand<
        ServerForumControlSnapshotRequest,
        ForumOwnerSnapshot
      >("server_control_forum_snapshot", SNAPSHOT_COMMAND, {});
      const tracked = request.finally(() => {
        if (snapshotInFlight === tracked) snapshotInFlight = null;
      });
      snapshotInFlight = tracked;
      return tracked;
    },

    createBoard(displayName, description, sortOrder) {
      return invokeCommand<
        ServerForumControlCreateBoardRequest,
        ForumOwnerSnapshot
      >("server_control_create_forum_board", CREATE_BOARD_COMMAND, {
        display_name: displayName,
        description,
        sort_order: sortOrder,
      });
    },

    createTag(label) {
      return invokeCommand<
        ServerForumControlCreateTagRequest,
        ForumOwnerSnapshot
      >("server_control_create_forum_tag", CREATE_TAG_COMMAND, { label });
    },

    mergeBoard(sourceBoardId, targetBoardId) {
      return invokeCommand<
        ServerForumControlMergeBoardRequest,
        ForumOwnerSnapshot
      >("server_control_merge_forum_board", MERGE_BOARD_COMMAND, {
        source_board_id: sourceBoardId,
        target_board_id: targetBoardId,
      });
    },

    setBoardRoles(boardId, allowedRoleIds) {
      return invokeCommand<
        ServerForumControlSetBoardRolesRequest,
        ForumOwnerSnapshot
      >("server_control_set_forum_board_roles", SET_BOARD_ROLES_COMMAND, {
        board_id: boardId,
        allowed_role_ids: [...allowedRoleIds].sort(),
      });
    },
  };
}

export const forumOwnerRuntime = createForumOwnerRuntime();
