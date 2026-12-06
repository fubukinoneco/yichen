import assert from "node:assert/strict";
import test from "node:test";
import { createElement, useState } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { useRoomSession } from "../src/modules/pixel-room/use-room-session.js";
import { createDefaultWorld } from "../src/modules/pixel-room/world-model.js";
import type {
  WorldRoomHostPorts,
  WorldRoomMode,
} from "../src/modules/pixel-room/world-ports.js";

const owner = "a".repeat(64);
const original = {
  ...createDefaultWorld(owner),
  name: "Original",
  revision: 7,
};
const changed = { ...original, name: "Changed", revision: 8 };
const fallback = async () => null;

function editLoadedRoom(
  mode: WorldRoomMode,
  readOnly: boolean,
  persist: boolean,
): string {
  function Probe() {
    const [stage, setStage] = useState(0);
    const host: WorldRoomHostPorts = {
      mode,
      ownerId: owner,
      member: { memberId: owner, role: "owner" },
      readOnlyLayout: stage > 0 && readOnly,
    };
    const state = useRoomSession(owner, host, undefined, fallback);
    // Seed this real hook before switching to its published-only projection contract.
    if (stage === 0) {
      state.edit(original);
      setStage(1);
    } else if (stage === 1) {
      state.edit(changed, persist);
      setStage(2);
    }
    return createElement(
      "output",
      null,
      [
        state.world?.name,
        state.world?.revision,
        state.current.current?.revision,
        state.world === original,
        state.current.current === original,
      ].join("|"),
    );
  }
  return renderToStaticMarkup(createElement(Probe));
}

test("readonly edits preserve the loaded world, revision and authoritative current reference", () => {
  for (const mode of ["personal", "trusted_device", "server"] as const) {
    for (const persist of [false, true]) {
      assert.equal(
        editLoadedRoom(mode, true, persist),
        "<output>Original|7|7|true|true</output>",
      );
    }
  }
});

test("the normal owner's editable hook still accepts local changes", () => {
  for (const persist of [false, true]) {
    assert.equal(
      editLoadedRoom("personal", false, persist),
      "<output>Changed|8|8|false|false</output>",
    );
  }
});
