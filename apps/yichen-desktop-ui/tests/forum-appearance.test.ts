import assert from "node:assert/strict";
import test from "node:test";

import {
  forumAppearanceOwnerId,
  normalizeForumAppearance,
} from "../src/components/forum/forum-appearance.js";
import {
  activeVisualAssetId,
  slideshowNextBoundaryDelay,
} from "../src/design/visual-slideshow.js";

const FIRST = `visual-${"1".repeat(32)}`;
const SECOND = `visual-${"2".repeat(32)}`;

test("forum appearance normalizes mutually exclusive color image and slideshow modes", () => {
  const color = normalizeForumAppearance({
    background: {
      mode: "color",
      color: "#112233",
      textColor: "#f5f5f5",
      slideshow: { assetIds: [FIRST] },
    },
  });
  assert.equal(color.background.mode, "color");
  assert.deepEqual(color.background.slideshow.assetIds, []);

  const image = normalizeForumAppearance({
    background: {
      mode: "image",
      imageOpacity: 0.45,
      slideshow: { assetIds: [FIRST, SECOND], intervalSeconds: 30 },
    },
  });
  assert.equal(image.background.mode, "image");
  assert.equal(image.background.imageOpacity, 0.45);
  assert.deepEqual(image.background.slideshow.assetIds, [FIRST]);
  assert.equal(activeVisualAssetId(image.background, "forum", 0), FIRST);
  assert.equal(
    activeVisualAssetId(image.background, "forum", 9_999_999),
    FIRST,
  );
  assert.equal(slideshowNextBoundaryDelay([image.background], 12_500), null);

  const slideshow = normalizeForumAppearance({
    background: {
      mode: "slideshow",
      slideshow: {
        assetIds: [FIRST, SECOND],
        intervalSeconds: 45,
        order: "random",
      },
    },
  });
  assert.equal(slideshow.background.mode, "slideshow");
  assert.deepEqual(slideshow.background.slideshow.assetIds, [FIRST, SECOND]);
  assert.equal(slideshow.background.slideshow.intervalSeconds, 45);
  assert.equal(slideshow.background.slideshow.order, "random");
});

test("forum appearance cache ownership is isolated by person and workspace", () => {
  assert.notEqual(
    forumAppearanceOwnerId("person-a", "workspace-a"),
    forumAppearanceOwnerId("person-a", "workspace-b"),
  );
  assert.notEqual(
    forumAppearanceOwnerId("person-a", "workspace-a"),
    forumAppearanceOwnerId("person-b", "workspace-a"),
  );
});
