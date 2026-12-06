import type { World } from "./world-model.js";

export function furnitureActionCommands(
  world: World,
  mapId: string,
  furnitureId: string,
  actionId: string,
): { content: boolean; shortcuts: string[] } {
  const furniture = world.maps
    .find((map) => map.id === mapId)
    ?.furniture.find((item) => item.id === furnitureId);
  const definition = world.furnitureDefinitions.find(
    (item) => item.id === furniture?.definitionId,
  );
  const action = (furniture?.actions ?? definition?.actions)?.find(
    (item) => item.id === actionId,
  );
  return {
    content: Boolean(
      action?.effects.some(
        (effect) =>
          effect.kind === "content_add" || effect.kind === "content_view",
      ),
    ),
    shortcuts: [
      ...new Set(
        action?.effects.flatMap((effect) =>
          effect.kind === "shortcut" ? [effect.bindingId] : [],
        ) ?? [],
      ),
    ],
  };
}
