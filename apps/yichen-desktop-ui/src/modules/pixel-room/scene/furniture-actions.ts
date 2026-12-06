import type { Furniture, FurnitureDefinition } from "./types.js";

/** Null inherits the template; an explicit empty override disables its actions. */
export function effectiveFurnitureDefinition(
  furniture: Pick<Furniture, "actions">,
  definition: FurnitureDefinition,
): FurnitureDefinition {
  return furniture.actions == null || furniture.actions === definition.actions
    ? definition
    : { ...definition, actions: furniture.actions };
}
