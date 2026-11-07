import type { ScenePathfinder } from "./model.js";
import { definitionFor, findPath, walkable } from "./model.js";
import {
  connectedFurnitureCells,
  furniturePointGroundPosition,
  furniturePointWorldPosition,
  groundCells,
} from "./spatial.js";
import type {
  Actor,
  ActorActionId,
  ActorId,
  Direction,
  Furniture,
  FurnitureAction,
  FurnitureDefinition,
  FurnitureUsePoint,
  Point,
  RoomMap,
  SceneDocument,
} from "./types.js";
import { actionBindsUsePoint, actionUsePoints } from "./use-points.js";

export interface FurnitureUsePlan {
  route: Point[];
  position: Point;
  pose: NonNullable<Actor["pose"]>;
  seatId?: string | undefined;
  usePointId?: string | undefined;
  seatIndex?: number | undefined;
  direction?: Direction | undefined;
  characterAction?: ActorActionId | undefined;
  usingFurnitureId?: string | undefined;
  usingActionId?: string | undefined;
}

const distance = (a: Point, b: Point) =>
  Math.abs(a.x - b.x) + Math.abs(a.y - b.y);
const samePoint = (a: Point, b: Point) => a.x === b.x && a.y === b.y;
const usesFurniture = (actor: Actor, id: string) =>
  actor.usingFurnitureId === id || actor.seatId === id;
const isWork = (action: ActorActionId | undefined) =>
  action === "work" || action === "work-seated";
const characterPose = (action: ActorActionId) =>
  action === "lie"
    ? "lying"
    : action === "sit" || action === "work-seated"
      ? "sitting"
      : "standing";
const actionDirection = (
  action: FurnitureAction | undefined,
  automatic: Direction,
): Direction =>
  action?.characterDirection && action.characterDirection !== "auto"
    ? action.characterDirection
    : automatic;
const usesPointMechanism = (
  action: FurnitureAction,
  definition: FurnitureDefinition,
) =>
  actionBindsUsePoint(action) &&
  (action.characterAction !== "work-seated" ||
    action.usePointIds !== undefined ||
    Boolean(definition.usePoints?.length));
const safeSeatFloor = (map: RoomMap, point: Point) =>
  point.x >= 0 &&
  point.x < map.width &&
  point.y >= 0 &&
  point.y < map.height &&
  Boolean(map.tiles[point.y * map.width + point.x]) &&
  map.tiles[point.y * map.width + point.x] !== "wall" &&
  map.tiles[point.y * map.width + point.x] !== "water";

function facing(
  from: Point,
  to: Point,
  fallback: Direction = "down",
): Direction {
  if (samePoint(from, to)) return fallback;
  return Math.abs(to.x - from.x) > Math.abs(to.y - from.y)
    ? to.x > from.x
      ? "right"
      : "left"
    : to.y > from.y
      ? "down"
      : "up";
}

function neighboring(point: Point): Point[] {
  return [
    point,
    { x: point.x - 1, y: point.y },
    { x: point.x + 1, y: point.y },
    { x: point.x, y: point.y - 1 },
    { x: point.x, y: point.y + 1 },
  ];
}

function actorUsePointId(
  actor: Actor,
  furniture: Furniture,
  definition: FurnitureDefinition,
): string | undefined {
  if (actor.usePointId !== undefined) return actor.usePointId;
  if (actor.seatIndex !== undefined)
    return definition.usePoints?.[actor.seatIndex]?.id;
  return definition.usePoints?.find((point) => {
    const ground = furniturePointGroundPosition(
      furniture,
      definition,
      point.id,
    );
    return ground && samePoint(ground, actor.position);
  })?.id;
}

function availableUsePoint(
  map: RoomMap,
  others: Actor[],
  furniture: Furniture,
  definition: FurnitureDefinition,
  pointId: string,
  position: Point,
): boolean {
  return (
    (definition.layer === "wall" || safeSeatFloor(map, position)) &&
    !others.some((other) => {
      if (other.seatId === furniture.id) {
        const claimed = actorUsePointId(other, furniture, definition);
        if (claimed !== undefined) return claimed === pointId;
      }
      return samePoint(other.position, position);
    })
  );
}

function chairUsePoints(definition: FurnitureDefinition): FurnitureUsePoint[] {
  const ids = new Set(
    definition.actions
      .filter(
        (action) =>
          action.characterAction === "sit" ||
          action.characterAction === "work-seated",
      )
      .flatMap((action) =>
        actionUsePoints(definition, action).map((point) => point.id),
      ),
  );
  return (definition.usePoints ?? []).filter((point) => ids.has(point.id));
}

function approach(
  document: SceneDocument,
  map: RoomMap,
  actor: Actor,
  others: Actor[],
  cells: Point[],
  pathfinder?: ScenePathfinder,
): { route: Point[]; position: Point } | undefined {
  const candidates = new Map<string, Point>();
  for (const cell of cells)
    for (const point of neighboring(cell)) {
      if (
        walkable(document, map, point) &&
        !map.portals.some((portal) => samePoint(portal, point)) &&
        !others.some((other) => samePoint(other.position, point))
      )
        candidates.set(`${point.x},${point.y}`, point);
    }
  for (const point of [...candidates.values()].sort(
    (a, b) => distance(a, actor.position) - distance(b, actor.position),
  )) {
    const route = findPath(document, map, actor.position, point, pathfinder);
    if (route) return { route, position: point };
  }
}

function pointApproach(
  document: SceneDocument,
  map: RoomMap,
  actor: Actor,
  others: Actor[],
  furniture: Furniture,
  definition: FurnitureDefinition,
  pointId: string,
  anchor: Point,
  pathfinder?: ScenePathfinder,
): { route: Point[]; position: Point } | undefined {
  const occupants = others.filter(
    (other) =>
      other.seatId !== furniture.id ||
      actorUsePointId(other, furniture, definition) === undefined ||
      actorUsePointId(other, furniture, definition) === pointId,
  );
  // Wall attachments keep their picture target but use ordinary neighboring floor, never the wall base.
  const cells =
    definition.layer === "wall"
      ? [anchor]
      : connectedFurnitureCells(document, map, furniture, anchor);
  return approach(document, map, actor, occupants, cells, pathfinder);
}

export function planFurnitureUse(
  document: SceneDocument,
  map: RoomMap,
  actors: Actor[],
  viewerId: ActorId,
  furniture: Furniture,
  action: FurnitureAction,
  clickedCell?: Point,
  random: () => number = Math.random,
  preferred?: Pick<FurnitureUsePlan, "seatId" | "usePointId">,
  pathfinder?: ScenePathfinder,
): FurnitureUsePlan {
  const currentFurniture = map.furniture.find(
    (item) => item.id === furniture.id,
  );
  const definition =
    currentFurniture && definitionFor(document, currentFurniture);
  const currentAction = definition?.actions.find(
    (item) => item.id === action.id,
  );
  const actor = actors.find(
    (actor) => actor.id === viewerId && actor.mapId === map.id,
  );
  if (!definition || !actor || !currentFurniture || !currentAction)
    throw new Error("这个家具或动作已不存在");
  furniture = currentFurniture;
  action = currentAction;
  const others = actors.filter(
    (other) => other.id !== viewerId && other.mapId === map.id,
  );
  const users = others.filter((other) => usesFurniture(other, furniture.id));
  const bindsPoint = usesPointMechanism(action, definition);
  const claimsFurniture =
    action.kind !== "content" ||
    action.characterAction !== undefined ||
    bindsPoint;
  const binding = {
    usingFurnitureId: claimsFurniture ? furniture.id : undefined,
    usingActionId: claimsFurniture ? action.id : undefined,
  };
  const requestedAction = action.characterAction ?? "idle";
  const working = isWork(requestedAction);
  const pose = characterPose(requestedAction);
  if (claimsFurniture && users.length >= (definition.capacity ?? 1))
    throw new Error("这里没有空间了");
  const cells = groundCells(furniture, definition).filter(
    (cell) => cell.blocked || cell.interactive,
  );
  const workCells = cells.filter((cell) => cell.interactive);
  if (preferred?.usePointId !== undefined && !bindsPoint && !working)
    throw new Error("这里没有空间了");
  if (bindsPoint) {
    const points = actionUsePoints(definition, action);
    const all = points.flatMap((point) => {
      const slot = furniturePointGroundPosition(
        furniture,
        definition,
        point.id,
      );
      const visual = furniturePointWorldPosition(
        furniture,
        definition,
        point.id,
      );
      return slot && visual ? [{ point, slot, visual }] : [];
    });
    const choices = all.filter((choice) =>
      availableUsePoint(
        map,
        others,
        furniture,
        definition,
        choice.point.id,
        choice.slot,
      ),
    );
    const complete = (
      choice: (typeof choices)[number],
      route: { route: Point[]; position: Point },
    ): FurnitureUsePlan => ({
      ...route,
      ...binding,
      position: definition.layer === "wall" ? route.position : choice.slot,
      pose,
      seatId: furniture.id,
      usePointId: choice.point.id,
      seatIndex: definition.usePoints?.findIndex(
        (point) => point.id === choice.point.id,
      ),
      direction: actionDirection(
        action,
        definition.layer === "wall"
          ? facing(route.position, choice.slot, furniture.direction)
          : (furniture.direction ?? "down"),
      ),
      characterAction: requestedAction,
    });
    if (preferred?.usePointId !== undefined) {
      const choice = choices.find(
        (choice) =>
          choice.point.id === preferred.usePointId &&
          (!preferred.seatId || preferred.seatId === furniture.id),
      );
      if (!choice) throw new Error("这里没有空间了");
      const route = pointApproach(
        document,
        map,
        actor,
        others,
        furniture,
        definition,
        choice.point.id,
        choice.slot,
        pathfinder,
      );
      if (!route) throw new Error("暂时走不到这个家具旁边");
      return complete(choice, route);
    }
    if (!choices.length) throw new Error("这里没有空间了");
    const clicked =
      clickedCell &&
      [...all].sort(
        (a, b) =>
          distance(a.visual, clickedCell) - distance(b.visual, clickedCell),
      )[0];
    if (clicked && choices.includes(clicked)) {
      const route = pointApproach(
        document,
        map,
        actor,
        others,
        furniture,
        definition,
        clicked.point.id,
        clicked.slot,
        pathfinder,
      );
      if (route) return complete(clicked, route);
    }
    const reachable = choices
      .filter((choice) => choice !== clicked)
      .flatMap((choice) => {
        const route = pointApproach(
          document,
          map,
          actor,
          others,
          furniture,
          definition,
          choice.point.id,
          choice.slot,
          pathfinder,
        );
        return route ? [{ choice, route }] : [];
      });
    if (!reachable.length) throw new Error("暂时走不到这个家具旁边");
    const sample = random();
    const index = Number.isFinite(sample)
      ? Math.min(
          reachable.length - 1,
          Math.max(0, Math.floor(sample * reachable.length)),
        )
      : 0;
    const selectedRoute = reachable[index]!;
    return complete(selectedRoute.choice, selectedRoute.route);
  }
  if (working) {
    const choices: {
      seat: Furniture;
      definition: FurnitureDefinition;
      point: FurnitureUsePoint;
      slot: Point;
      target: Point;
    }[] = [];
    for (const seat of map.furniture) {
      if (seat.id === furniture.id) continue;
      const seatDefinition = definitionFor(document, seat);
      if (!seatDefinition || seatDefinition.layer === "wall") continue;
      if (
        others.filter((other) => usesFurniture(other, seat.id)).length >=
        (seatDefinition.capacity ?? 1)
      )
        continue;
      for (const point of chairUsePoints(seatDefinition)) {
        const slot = furniturePointGroundPosition(
          seat,
          seatDefinition,
          point.id,
        );
        if (!slot) continue;
        const target = workCells.find((cell) => distance(cell, slot) === 1);
        if (
          target &&
          availableUsePoint(map, others, seat, seatDefinition, point.id, slot)
        )
          choices.push({
            seat,
            definition: seatDefinition,
            point,
            slot,
            target,
          });
      }
    }
    choices.sort(
      (a, b) =>
        distance(a.slot, actor.position) - distance(b.slot, actor.position),
    );
    const selected =
      preferred?.usePointId === undefined
        ? choices
        : choices.filter(
            (choice) =>
              choice.point.id === preferred.usePointId &&
              choice.seat.id === preferred.seatId,
          );
    if (preferred?.usePointId !== undefined && !selected.length)
      throw new Error("这里没有空间了");
    for (const choice of selected) {
      const route = pointApproach(
        document,
        map,
        actor,
        others,
        choice.seat,
        choice.definition,
        choice.point.id,
        choice.slot,
        pathfinder,
      );
      if (route)
        return {
          ...route,
          ...binding,
          position: choice.slot,
          pose: "sitting",
          seatId: choice.seat.id,
          usePointId: choice.point.id,
          seatIndex: choice.definition.usePoints?.findIndex(
            (point) => point.id === choice.point.id,
          ),
          direction: actionDirection(
            action,
            facing(choice.slot, choice.target),
          ),
          characterAction: "work-seated",
        };
    }
    if (preferred?.usePointId !== undefined)
      throw new Error("暂时走不到这个家具旁边");
  }
  const route = approach(document, map, actor, others, cells, pathfinder);
  if (route) {
    const target = [...cells].sort(
      (a, b) => distance(a, route.position) - distance(b, route.position),
    )[0];
    return {
      ...route,
      ...binding,
      pose: "standing",
      direction: actionDirection(
        action,
        target
          ? facing(route.position, target, actor.direction)
          : actor.direction,
      ),
      characterAction: working ? "work" : requestedAction,
    };
  }
  throw new Error("暂时走不到这个家具旁边");
}

export function arrivalFor(
  document: SceneDocument,
  map: RoomMap,
  preferred?: Point,
): Point | null {
  const valid = (point: Point) =>
    walkable(document, map, point) &&
    !map.portals.some((portal) => portal.x === point.x && portal.y === point.y);
  if (preferred && valid(preferred)) return preferred;
  for (const source of document.maps)
    for (const portal of source.portals) {
      if (portal.targetMapId === map.id && valid(portal.arrival))
        return portal.arrival;
    }
  for (const portal of map.portals) {
    const candidates = [
      { x: portal.x, y: portal.y + 1 },
      { x: portal.x, y: portal.y - 1 },
      { x: portal.x - 1, y: portal.y },
      { x: portal.x + 1, y: portal.y },
    ];
    const point = candidates.find(valid);
    if (point) return point;
  }
  for (let y = 0; y < map.height; y++)
    for (let x = 0; x < map.width; x++) if (valid({ x, y })) return { x, y };
  return null;
}

export function reconcileActors(
  document: SceneDocument,
  actors: Actor[],
  pathfinder?: ScenePathfinder,
): Actor[] {
  if (!document.maps.length) return [];
  const claimedPositions = new Set<string>();
  const claimedUsePoints = new Set<string>();
  const uses = new Map<string, number>();
  return actors.map((actor) => {
    const map =
      document.maps.find((map) => map.id === actor.mapId) || document.maps[0]!;
    const seat = actor.seatId
      ? map.furniture.find((furniture) => furniture.id === actor.seatId)
      : undefined;
    const use = map.furniture.find(
      (item) => item.id === (actor.usingFurnitureId ?? actor.seatId),
    );
    const definition = use && definitionFor(document, use);
    const seatDefinition = seat && definitionFor(document, seat);
    const activeAction = actor.usingActionId
      ? definition?.actions.find((action) => action.id === actor.usingActionId)
      : undefined;
    const requestedAction = activeAction
      ? (activeAction.characterAction ?? "idle")
      : (actor.action ??
        (actor.pose === "lying"
          ? "lie"
          : actor.pose === "sitting"
            ? "sit"
            : "idle"));
    const useKey = `${map.id}:${use?.id}`;
    const count = uses.get(useKey) ?? 0;
    const claimsFurniture =
      activeAction?.kind !== "content" ||
      activeAction.characterAction !== undefined ||
      actionBindsUsePoint(activeAction);
    const validUse =
      use &&
      definition &&
      map.id === actor.mapId &&
      count < (definition.capacity ?? 1) &&
      (!actor.usingActionId || activeAction) &&
      claimsFurniture;
    const pointId =
      seatDefinition && seat
        ? actorUsePointId(actor, seat, seatDefinition)
        : undefined;
    const point = seatDefinition?.usePoints?.find(
      (point) => point.id === pointId,
    );
    const seatUseKey = `${map.id}:${seat?.id}`;
    const seatCount = uses.get(seatUseKey) ?? 0;
    const anchor =
      seat && seatDefinition && point
        ? furniturePointGroundPosition(seat, seatDefinition, point.id)
        : undefined;
    const wallApproach =
      seat && seatDefinition?.layer === "wall" && point && anchor
        ? pointApproach(
            document,
            map,
            actor,
            actors.filter(
              (other) => other.id !== actor.id && other.mapId === map.id,
            ),
            seat,
            seatDefinition,
            point.id,
            anchor,
            pathfinder,
          )
        : undefined;
    const positionOnSeat =
      seatDefinition?.layer === "wall" ? wallApproach?.position : anchor;
    const pointKey = `${map.id}:${seat?.id}:${point?.id}`;
    const target =
      use &&
      definition &&
      positionOnSeat &&
      groundCells(use, definition).find(
        (cell) => cell.interactive && distance(cell, positionOnSeat) === 1,
      );
    const linkedWork = seat && use && seat.id !== use.id;
    const pointAction = activeAction ?? {
      id: "legacy",
      label: "Legacy",
      kind: "status" as const,
      characterAction: requestedAction,
    };
    const allowedPoint =
      point &&
      seatDefinition &&
      (linkedWork
        ? chairUsePoints(seatDefinition)
        : actionUsePoints(seatDefinition, pointAction)
      ).some((item) => item.id === point.id);
    const standingOccupant =
      positionOnSeat &&
      actors.some(
        (other) =>
          other.id !== actor.id &&
          other.mapId === map.id &&
          !other.seatId &&
          samePoint(other.position, positionOnSeat),
      );
    const validGround =
      positionOnSeat &&
      seat &&
      (seatDefinition?.layer === "wall"
        ? walkable(document, map, positionOnSeat)
        : connectedFurnitureCells(document, map, seat, positionOnSeat).length >
          0);
    if (
      seat &&
      validUse &&
      seatDefinition &&
      point &&
      positionOnSeat &&
      safeSeatFloor(map, positionOnSeat) &&
      validGround &&
      !standingOccupant &&
      !claimedUsePoints.has(pointKey) &&
      allowedPoint &&
      seatCount < (seatDefinition.capacity ?? 1) &&
      (!linkedWork ||
        (isWork(requestedAction) && target && !activeAction?.usePointIds))
    ) {
      claimedUsePoints.add(pointKey);
      claimedPositions.add(`${map.id}:${positionOnSeat.x},${positionOnSeat.y}`);
      uses.set(useKey, count + 1);
      if (linkedWork) uses.set(seatUseKey, seatCount + 1);
      return {
        ...actor,
        position: positionOnSeat,
        usePointId: point.id,
        seatIndex: seatDefinition.usePoints?.findIndex(
          (item) => item.id === point.id,
        ),
        usingFurnitureId: use.id,
        direction: actionDirection(
          activeAction,
          linkedWork
            ? facing(positionOnSeat, target!)
            : seatDefinition.layer === "wall"
              ? facing(positionOnSeat, anchor!, seat.direction)
              : (seat.direction ?? "down"),
        ),
        pose: linkedWork ? "sitting" : characterPose(requestedAction),
        action: linkedWork ? "work-seated" : requestedAction,
      };
    }
    let position = arrivalFor(document, map, actor.position) || actor.position;
    if (claimedPositions.has(`${map.id}:${position.x},${position.y}`)) {
      const free = Array.from(
        { length: map.width * map.height },
        (_, index) => ({
          x: index % map.width,
          y: Math.floor(index / map.width),
        }),
      ).find(
        (point) =>
          walkable(document, map, point) &&
          !map.portals.some((portal) => samePoint(portal, point)) &&
          !claimedPositions.has(`${map.id}:${point.x},${point.y}`),
      );
      if (free) position = free;
    }
    claimedPositions.add(`${map.id}:${position.x},${position.y}`);
    if (
      validUse &&
      !actor.seatId &&
      !actor.usePointId &&
      position === actor.position &&
      !usesPointMechanism(pointAction, definition)
    ) {
      uses.set(useKey, count + 1);
      const target = groundCells(use, definition)
        .filter((cell) => cell.blocked || cell.interactive)
        .sort(
          (a, b) => distance(a, actor.position) - distance(b, actor.position),
        )[0];
      const direction = actionDirection(
        activeAction,
        target
          ? facing(actor.position, target, actor.direction)
          : actor.direction,
      );
      const action = isWork(requestedAction) ? "work" : requestedAction;
      return direction === actor.direction &&
        action === actor.action &&
        actor.pose === "standing"
        ? actor
        : { ...actor, direction, action, pose: "standing" };
    }
    if (
      map.id === actor.mapId &&
      position === actor.position &&
      !actor.seatId &&
      !actor.usePointId &&
      !actor.usingFurnitureId &&
      !actor.usingActionId
    )
      return actor;
    return {
      ...actor,
      mapId: map.id,
      position,
      seatId: undefined,
      usePointId: undefined,
      seatIndex: undefined,
      usingFurnitureId: undefined,
      usingActionId: undefined,
      pose: "standing",
      moving: false,
      walkStep: undefined,
      action: "idle",
      status: actor.seatId || actor.usingFurnitureId ? "在家" : actor.status,
    };
  });
}
