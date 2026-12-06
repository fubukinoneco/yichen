import assert from "node:assert/strict";
import test from "node:test";
import {
  parseGuestActorPage,
  readGuestConversationActors,
} from "../src/platform/guest-conversation-actors.js";
import type { WorkspaceCapabilityRuntimePort } from "../src/platform/remote-capability-runtime.js";

const actor = {
  actor_id: "a".repeat(32),
  owner_member_id: "b".repeat(32),
  source_workspace_id: "c".repeat(32),
  display_name: "Visitor Beichen",
  avatar_data_url: null,
  enabled: true,
};

test("guest AI keeps its own identity, source and avatar rather than the host's profile", () => {
  assert.deepEqual(
    parseGuestActorPage({ actors: [actor], next_after_actor_id: null }, null)
      .actors,
    [actor],
  );
  assert.throws(() =>
    parseGuestActorPage(
      {
        actors: [{ ...actor, actor_id: actor.owner_member_id }],
        next_after_actor_id: null,
      },
      null,
    ),
  );
  assert.throws(() =>
    parseGuestActorPage(
      {
        actors: [
          { ...actor, avatar_data_url: "https://tracking.invalid/avatar" },
        ],
        next_after_actor_id: null,
      },
      null,
    ),
  );
});

test("guest metadata follows monotonic bounded pagination on the same authenticated runtime", async () => {
  const requests: unknown[] = [];
  const runtime: WorkspaceCapabilityRuntimePort = {
    invoke: async (request) => {
      requests.push(request);
      return {
        content_id: request.content_id,
        action: request.action,
        data:
          request.arguments.after_actor_id === null
            ? { actors: [actor], next_after_actor_id: actor.actor_id }
            : {
                actors: [{ ...actor, actor_id: "d".repeat(32) }],
                next_after_actor_id: null,
              },
      };
    },
  };
  const actors = await readGuestConversationActors(runtime, "e".repeat(32));
  assert.equal(actors.length, 2);
  assert.equal(requests.length, 2);
  assert.throws(() =>
    parseGuestActorPage(
      { actors: [actor], next_after_actor_id: actor.actor_id },
      actor.actor_id,
    ),
  );
});
