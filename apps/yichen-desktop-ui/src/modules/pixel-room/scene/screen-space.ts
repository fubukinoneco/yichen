export interface LayoutBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface SpriteGeometry {
  width: number;
  height: number;
  visibleBounds?: LayoutBox | undefined;
}

/** Match the renderer's bottom-centered contain fit without treating transparent padding as a body. */
export function projectSpriteBody(
  position: { x: number; y: number },
  size: number,
  sprite: SpriteGeometry,
): LayoutBox {
  const scale = Math.min(size / sprite.width, size / sprite.height);
  const visible = sprite.visibleBounds ?? {
    x: 0,
    y: 0,
    width: sprite.width,
    height: sprite.height,
  };
  return {
    x: position.x + (size - sprite.width * scale) / 2 + visible.x * scale,
    y: position.y + size - sprite.height * scale + visible.y * scale,
    width: visible.width * scale,
    height: visible.height * scale,
  };
}

/** Annotation dimensions are authored in screen pixels, then projected back onto the map. */
export function speechBoxSize(
  text: string | undefined,
  status: string,
  mapScale: number,
) {
  const scale = Number.isFinite(mapScale) && mapScale > 0 ? mapScale : 1;
  const screenWidth = Math.max(
    64,
    Math.min(160, (text?.length ?? status.length) * 12 + 16),
  );
  const lines = text
    ? Math.min(
        3,
        Math.ceil(
          text.length / Math.max(3, Math.floor((screenWidth - 16) / 12)),
        ),
      )
    : 0;
  const screenHeight =
    (status ? 20 : 0) + (text ? lines * 16 + 10 : 0) + (status && text ? 4 : 0);
  return { width: screenWidth / scale, height: screenHeight / scale };
}

export function layoutSpeechBubbles(
  actors: ReadonlyArray<{
    id: string;
    body: LayoutBox;
    text?: string | undefined;
    status: string;
  }>,
  mapWidth: number,
  mapHeight: number,
  mapScale: number,
): Map<string, LayoutBox> {
  const scale = Number.isFinite(mapScale) && mapScale > 0 ? mapScale : 1;
  const gap = 6 / scale;
  const layouts = new Map<string, LayoutBox>();
  const placed: LayoutBox[] = [];
  const overlap = (a: LayoutBox, b: LayoutBox) => {
    const width = Math.max(
      0,
      Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x),
    );
    const height = Math.max(
      0,
      Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y),
    );
    return (width * height) / Math.max(1, a.width * a.height);
  };
  for (const actor of actors) {
    if (!actor.status && !actor.text) continue;
    const { width, height } = speechBoxSize(actor.text, actor.status, scale);
    const center = actor.body.x + actor.body.width / 2;
    const above = actor.body.y - height - gap;
    const candidates = [
      { x: center - width / 2, y: above },
      { x: center - width * 0.8, y: above },
      { x: center - width * 0.2, y: above },
      { x: actor.body.x - width - gap, y: above },
      { x: actor.body.x + actor.body.width + gap, y: above },
    ].map((point) => ({
      x: Math.max(gap, Math.min(mapWidth - width - gap, point.x)),
      y: Math.max(gap, Math.min(mapHeight - height - gap, point.y)),
      width,
      height,
    }));
    let best = candidates[0]!;
    let score = Infinity;
    for (const candidate of candidates) {
      // Prefer an attributable nearby bubble over a distant, perfectly empty rectangle.
      const distance =
        (Math.abs(candidate.x + width / 2 - center) +
          Math.abs(candidate.y - above)) *
        scale;
      const penalty =
        distance / 8 +
        actors.reduce(
          (sum, other) => sum + overlap(candidate, other.body) * 12,
          0,
        ) +
        placed.reduce(
          (sum, bubble) => sum + overlap(candidate, bubble) * 100,
          0,
        );
      if (penalty < score) {
        score = penalty;
        best = candidate;
      }
    }
    layouts.set(actor.id, best);
    placed.push(best);
  }
  return layouts;
}
