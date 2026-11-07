import type { World } from "./world-model.js";
import type { WorldMapSaveProgress, WorldRoomPersistence } from "./world-ports.js";

/** Draft and live revisions are separate counters, never interchangeable. */
export async function saveRoomWorld(
  persistence: WorldRoomPersistence,
  world: World,
  options: Readonly<{
    editing: boolean;
    publish: boolean;
    revision: number;
    publishedRevision: number;
  }>,
  signal: AbortSignal,
  onDraftSaved: (world: World) => void,
  onMapCommitted?: (progress: WorldMapSaveProgress) => void,
): Promise<{ world: World; publishedRevision: number }> {
  signal.throwIfAborted();
  if (!options.editing && !options.publish) {
    if (!persistence.saveShared) throw new Error("共享内容保存接口尚未连接");
    const saved = await persistence.saveShared(
      world,
      options.publishedRevision,
      signal,
      onMapCommitted,
    );
    signal.throwIfAborted();
    return { world: saved, publishedRevision: saved.revision };
  }
  if (options.publish && !persistence.publish)
    throw new Error("房间发布接口尚未连接");
  const draft = await persistence.save(world, options.revision, signal, onMapCommitted);
  signal.throwIfAborted();
  onDraftSaved(draft);
  signal.throwIfAborted();
  const live =
    options.publish && persistence.publish
      ? await persistence.publish(draft, options.publishedRevision, signal)
      : null;
  signal.throwIfAborted();
  return {
    world: draft,
    publishedRevision: live?.revision ?? (persistence.saveIsPublished ? draft.revision : options.publishedRevision),
  };
}
