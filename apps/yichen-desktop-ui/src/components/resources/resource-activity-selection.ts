import type { ActivityObjectRef } from "../../../../../.tmp/yichen-contracts/index.js";

export function resourceActivitySelection(
  itemIds: ReadonlyArray<string>,
): ActivityObjectRef | null {
  if (itemIds.length !== 1) return null;
  const objectId = itemIds[0];
  if (objectId === undefined || !/^resource-[1-9][0-9]*$/.test(objectId)) {
    return null;
  }
  return {
    object_type: "resource.record",
    object_id: objectId,
    committed_revision: null,
  };
}
