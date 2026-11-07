# Scene Boundary

`SceneDocument` is a transient rendering/editing view of the formal World. The host owns identity, permissions, path finding, message authorization, persistence, content and networking. The scene imports no test project, creates no simulated participants, sends no messages and starts no server or model request.

Wrap `Scene` and `RoomTools` in one `SceneAssetProvider`. Its `{ scope, open(ref, signal) }` port returns image leases `{ src, width, height, release }`; each provider has isolated caches and releases all leases on close. Persistent custom sources are `asset:<assetRef>`. Immutable approved resources live under `/pixel-room/v3/`.

`Scene` accepts host-owned actor/presence/speech state and reports pointer commands. `RoomTools` reports entity/settings/library changes through callbacks; publishing does not exit edit mode on its own. `onDirection` changes selected furniture or placement direction, not actor identity. `planFurnitureUse` uses an injected formal pathfinder whose routes exclude the starting point. The host revalidates and claims a use point at arrival.

`createRoomPreset(ownerId)` returns only approved house/courtyard/adjacent-room geometry, furniture and eight character appearances. It contains no avatars, conversation or simulated content. Apply it only on new-room creation or explicit user replacement, never overwrite an existing custom room automatically.

Static floor/material/window/light layers bake only when their geometry or appearance inputs change. Changing sprites share one deadline scheduler. Weather uses pre-baked six-frame low-frequency loops, while sunshine is static. Labels compensate for the map scale so zoom does not enlarge nicknames and speech. `RoomClock` is a read-only host clock injection; personal rooms default to `LOCAL_CLOCK`.

Server persistence exposes `saveTimeoutMs` through the room's existing port. Only a typed capability-quota rejection pauses a fragmented write, with one cancellable timeout and at most six 60.25-second waits per write. Part keys remain unchanged for idempotent replay; reads and other modules are not queued behind this wait. A local close confirmation cancels this room's request immediately instead of awaiting persistence in the host window-operation queue. Cancelled or superseded sessions cannot update the new session's saved revisions, and a successfully saved draft is never rolled back because publication was cancelled.
