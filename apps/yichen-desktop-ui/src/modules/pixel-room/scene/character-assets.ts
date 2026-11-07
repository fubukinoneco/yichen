import type {
  ActorActionId,
  AnimationClip,
  CharacterDefinition,
  Direction,
} from "./types.js";

/** Map repeated PNG references once while preserving frame order, padding and contact metadata. */
export async function mapCharacterImages(
  character: CharacterDefinition,
  transform: (source: string) => Promise<string>,
): Promise<CharacterDefinition> {
  const images = new Map<string, string>();
  async function image(source: string): Promise<string> {
    const existing = images.get(source);
    if (existing !== undefined) return existing;
    const value = await transform(source);
    images.set(source, value);
    return value;
  }
  async function directions<T>(
    entries: Partial<Record<Direction, T>>,
    convert: (value: T) => Promise<T>,
  ): Promise<Partial<Record<Direction, T>>> {
    const result: Partial<Record<Direction, T>> = {};
    for (const [direction, value] of Object.entries(entries) as [
      Direction,
      T,
    ][])
      result[direction] = await convert(value);
    return result;
  }
  async function frames(sources: string[]): Promise<string[]> {
    const result: string[] = [];
    for (const source of sources) result.push(await image(source));
    return result;
  }
  const result: CharacterDefinition = {
    ...character,
    image: await image(character.image),
  };
  if (character.directionImages)
    result.directionImages = await directions(character.directionImages, image);
  if (character.animations) {
    result.animations = {};
    for (const [action, clip] of Object.entries(character.animations) as [
      ActorActionId,
      AnimationClip,
    ][]) {
      result.animations[action] = {
        ...clip,
        frames: await frames(clip.frames),
        ...(clip.directions
          ? { directions: await directions(clip.directions, frames) }
          : {}),
      };
    }
  }
  return result;
}
