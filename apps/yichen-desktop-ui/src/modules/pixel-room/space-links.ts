import {
  canEditMap,
  isWalkable,
  nearestSafePoint,
  type Portal,
  type RoomMap,
  type World,
  type WorldMember,
} from "./world-model.js";
import { serverMemberRoomOwnerKey, type ServerMemberRoomScope } from "./map-owner-key.js";

export function personalSpace(
  world: World,
  memberId: string,
  roomScope?: ServerMemberRoomScope,
): RoomMap | undefined {
  let ownerKey = memberId;
  if (roomScope !== undefined) {
    if (roomScope.memberId !== memberId) return undefined;
    try { ownerKey = serverMemberRoomOwnerKey(roomScope); } catch { return undefined; }
  }
  const owned = world.maps.filter(
    (map) =>
      map.ownership.kind === "personal" && map.ownership.ownerId === ownerKey,
  );
  return owned.find((map) => map.id === "owner-room") ?? owned[0];
}

export function connectSpacePortal(
  world: World,
  mapId: string,
  portal: Portal,
  member: WorldMember,
  targetPortalId?: string,
): World {
  const source = world.maps.find((map) => map.id === mapId);
  const target = world.maps.find((map) => map.id === portal.targetMapId);
  if (!source || !canEditMap(source, member))
    throw new Error("不能编辑这个空间的入口");
  if (!target || !isWalkable(world, source.id, portal.position))
    throw new Error("入口必须位于可站立的格子");
  const destination = targetPortalId
    ? target.portals.find((item) => item.id === targetPortalId)
    : undefined;
  if (targetPortalId && (!destination || !canEditMap(target, member)))
    throw new Error("双向配对需要两端空间的编辑权");
  if (destination && target.id === source.id && destination.id === portal.id)
    throw new Error("入口不能与自身配对");
  const withSource = {
    ...world,
    maps: world.maps.map((map) =>
      map.id === source.id
        ? {
            ...map,
            portals: [
              ...map.portals.filter((item) => item.id !== portal.id),
              portal,
            ],
          }
        : map,
    ),
  };
  const arrival = destination
    ? nearestSafePoint(withSource, target.id, destination.position, true, true)
    : nearestSafePoint(
        withSource,
        target.id,
        portal.targetPosition,
        true,
        true,
      );
  const returnPosition = destination
    ? nearestSafePoint(withSource, source.id, portal.position, true, true)
    : null;
  if (!arrival || (destination && !returnPosition))
    throw new Error("入口附近没有安全站立点");
  const { pairedPortalId: _pair, ...independent } = portal;
  const nextPortal: Portal = {
    ...independent,
    targetPosition: arrival,
    ...(destination ? { pairedPortalId: destination.id } : {}),
  };
  const maps = world.maps.map((map) => {
    let portals = map.portals.map((item) => {
      const sourcePartner =
        item.pairedPortalId === portal.id && item.targetMapId === source.id;
      const targetPartner =
        destination &&
        item.pairedPortalId === destination.id &&
        item.targetMapId === target.id;
      if (canEditMap(map, member) && (sourcePartner || targetPartner)) {
        const { pairedPortalId: _old, ...unlinked } = item;
        return unlinked;
      }
      return item;
    });
    if (map.id === source.id)
      portals = [
        ...portals.filter((item) => item.id !== portal.id),
        nextPortal,
      ];
    if (destination && returnPosition && map.id === target.id)
      portals = portals.map((item) =>
        item.id === destination.id
          ? {
              ...item,
              targetMapId: source.id,
              targetPosition: returnPosition,
              label: source.name,
              pairedPortalId: portal.id,
            }
          : item,
      );
    return portals.some((item, index) => item !== map.portals[index]) ||
      portals.length !== map.portals.length
      ? { ...map, portals }
      : map;
  });
  return { ...world, maps };
}

export function unlinkRemovedPortals(
  before: World,
  after: World,
  mapId: string,
  member: WorldMember,
): World {
  const oldMap = before.maps.find((map) => map.id === mapId);
  const newMap = after.maps.find((map) => map.id === mapId);
  if (!oldMap || !newMap) return after;
  const removed = new Set(
    oldMap.portals
      .filter((portal) => !newMap.portals.some((item) => item.id === portal.id))
      .map((portal) => portal.id),
  );
  if (!removed.size) return after;
  return {
    ...after,
    maps: after.maps.map((map) =>
      !canEditMap(map, member)
        ? map
        : {
            ...map,
            portals: map.portals.map((portal) => {
              if (
                portal.targetMapId !== mapId ||
                !portal.pairedPortalId ||
                !removed.has(portal.pairedPortalId)
              )
                return portal;
              const { pairedPortalId: _old, ...independent } = portal;
              return independent;
            }),
          },
    ),
  };
}
