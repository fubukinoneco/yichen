import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";

export type GuestConversationActor = Readonly<{
  actor_id: string;
  owner_member_id: string;
  source_workspace_id: string;
  display_name: string;
  avatar_data_url: string | null;
  enabled: boolean;
}>;

const id = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[a-f0-9]{32}$/.test(value) &&
  value !== "0".repeat(32);

export function parseGuestActorPage(
  value: unknown,
  after: string | null,
): {
  actors: GuestConversationActor[];
  next_after_actor_id: string | null;
} {
  if (typeof value !== "object" || value === null || Array.isArray(value))
    throw new Error("Invalid guest AI directory");
  const page = value as Record<string, unknown>;
  if (
    !Array.isArray(page.actors) ||
    page.actors.length > 32 ||
    !(page.next_after_actor_id === null || id(page.next_after_actor_id))
  ) {
    throw new Error("Invalid guest AI directory");
  }
  let previous = after;
  const actors = page.actors.map((value): GuestConversationActor => {
    if (typeof value !== "object" || value === null)
      throw new Error("Invalid guest AI actor");
    const actor = value as Record<string, unknown>;
    if (
      !id(actor.actor_id) ||
      !id(actor.owner_member_id) ||
      !id(actor.source_workspace_id) ||
      actor.actor_id === actor.owner_member_id ||
      (previous !== null && actor.actor_id <= previous) ||
      typeof actor.display_name !== "string" ||
      !actor.display_name.trim() ||
      Array.from(actor.display_name).length > 128 ||
      typeof actor.enabled !== "boolean" ||
      !(
        actor.avatar_data_url === null ||
        (typeof actor.avatar_data_url === "string" &&
          actor.avatar_data_url.length <= 32768 &&
          /^data:image\/(?:png|jpeg|webp);base64,[a-zA-Z0-9+/]+=*$/.test(
            actor.avatar_data_url,
          ))
      )
    ) {
      throw new Error("Invalid guest AI actor");
    }
    previous = actor.actor_id;
    return actor as GuestConversationActor;
  });
  if (
    page.next_after_actor_id !== null &&
    page.next_after_actor_id !== actors.at(-1)?.actor_id
  )
    throw new Error("Invalid guest AI cursor");
  return {
    actors,
    next_after_actor_id: page.next_after_actor_id as string | null,
  };
}

export async function readGuestConversationActors(
  runtime: WorkspaceCapabilityRuntimePort,
  workspaceId: string,
): Promise<GuestConversationActor[]> {
  const actors: GuestConversationActor[] = [];
  let after: string | null = null;
  do {
    const result = await runtime.invoke({
      workspace_id: workspaceId,
      content_id: "server.conversation",
      action: "conversation.guest_ai_directory",
      effect: "read_only",
      arguments: { after_actor_id: after, limit: 32 },
    });
    const page = parseGuestActorPage(result.data, after);
    actors.push(...page.actors);
    after = page.next_after_actor_id;
    if (after !== null && actors.length >= 4096)
      throw new Error("Guest AI directory exceeds supported view size");
  } while (after !== null);
  return actors;
}
