export type ServerMemberRoomScope = Readonly<{
  publishedWorkspaceId: string;
  memberId: string;
}>;

export type MapOwnerIdentity = Readonly<{ kind: "native_person"; personId: string }>
  | Readonly<{ kind: "server_member"; scope: ServerMemberRoomScope }>;

const SHORT_ID = /^[a-f0-9]{32}$/;

export function serverMemberRoomOwnerKey(scope: ServerMemberRoomScope): string {
  if (!SHORT_ID.test(scope.publishedWorkspaceId) || !SHORT_ID.test(scope.memberId))
    throw new Error("pixel_room.owner_mismatch");
  return `member:${scope.publishedWorkspaceId}:${scope.memberId}`;
}

export function parseMapOwnerKey(key: string): MapOwnerIdentity | null {
  if (/^[a-f0-9]{64}$/.test(key)) return { kind: "native_person", personId: key };
  const match = /^member:([a-f0-9]{32}):([a-f0-9]{32})$/.exec(key);
  return match ? { kind: "server_member", scope: { publishedWorkspaceId: match[1]!, memberId: match[2]! } } : null;
}
