import assert from "node:assert/strict";
import test from "node:test";

import { $getRoot, createEditor } from "lexical";

import {
  $createEditorMediaNode,
  EditorMediaNode,
} from "../src/tools/text-editor/media-node.js";

test("embedded media is a self-contained serializable editor node", () => {
  const editor = createEditor({
    namespace: "media-node-test",
    nodes: [EditorMediaNode],
    onError(error) {
      throw error;
    },
  });
  editor.update(
    () => {
      $getRoot().append(
        $createEditorMediaNode({
          altText: "cover",
          kind: "image",
          mimeType: "image/png",
          name: "cover.png",
          src: "data:image/png;base64,AA==",
        }),
      );
    },
    { discrete: true },
  );

  const serialized = editor.getEditorState().toJSON();
  const media = serialized.root.children[0] as Record<string, unknown>;
  assert.equal(media.type, "yichen-editor-media");
  assert.equal(media.kind, "image");
  assert.equal(media.mimeType, "image/png");
  assert.equal(media.name, "cover.png");

  const parsed = editor.parseEditorState(JSON.stringify(serialized));
  assert.deepEqual(parsed.toJSON(), serialized);
});
