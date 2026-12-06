export const DESKTOP_CONVERSATION_SESSION_ID = "desktop-conversation";

/**
 * Desktop chat history follows the authenticated person, while an active
 * personal workspace remains necessary before any native request can run.
 */
export function desktopConversationHistoryScope(
  personId: string | null,
  workspaceId: string | null,
): string | null {
  if (personId === null || workspaceId === null) return null;
  return personId;
}
