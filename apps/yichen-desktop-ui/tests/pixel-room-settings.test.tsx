import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import {
  PIXEL_ROOM_MODULE_ID,
  PIXEL_ROOM_SETTINGS_VERSION,
  pixelRoomModuleDefinition,
} from "../src/modules/pixel-room/contracts.js";
import { PixelRoomSettingsPanel } from "../src/modules/pixel-room/pixel-room-settings.js";
import {
  defaultPixelRoomSettings,
  loadPixelRoomSettings,
  normalizePixelRoomSettings,
  pixelRoomSettingsKey,
  savePixelRoomSettings,
} from "../src/modules/pixel-room/settings.js";

function storageFixture() {
  const values = new Map<string, string>();
  const reads: string[] = [];
  return {
    values,
    reads,
    storage: {
      getItem(key: string) {
        reads.push(key);
        return values.get(key) ?? null;
      },
      setItem(key: string, value: string) {
        values.set(key, value);
      },
    },
  };
}

test("pixel room preferences expose only the four live controls and remain default-off", () => {
  assert.equal(PIXEL_ROOM_MODULE_ID, "system.pixel_room");
  assert.equal(PIXEL_ROOM_SETTINGS_VERSION, 3);
  assert.equal(pixelRoomModuleDefinition.settingsVersion, 3);
  assert.equal(pixelRoomModuleDefinition.defaultEnabled, false);
  assert.deepEqual(defaultPixelRoomSettings, {
    enabled: false,
    showStatusBubbles: true,
    showRemoteMembers: true,
    animateActors: true,
  });
  for (const value of [null, undefined, [], false, "enabled"])
    assert.deepEqual(
      normalizePixelRoomSettings(value),
      defaultPixelRoomSettings,
    );
  assert.deepEqual(
    normalizePixelRoomSettings({
      enabled: true,
      showStatusBubbles: false,
      showRemoteMembers: 0,
      animateActors: "false",
      theme: "twilight",
      userPosition: { x: 1, y: 2 },
      remotePresenceTtlMs: 10_000,
    }),
    {
      enabled: true,
      showStatusBubbles: false,
      showRemoteMembers: true,
      animateActors: true,
    },
  );
});

test("new preferences save a versioned envelope scoped to the current source", () => {
  const fixture = storageFixture();
  const settings = {
    enabled: true,
    showStatusBubbles: false,
    showRemoteMembers: false,
    animateActors: false,
  };
  assert.deepEqual(
    savePixelRoomSettings("  source:workspace  ", settings, fixture.storage),
    settings,
  );
  const key = pixelRoomSettingsKey("source:workspace");
  assert.deepEqual(JSON.parse(fixture.values.get(key) ?? "null"), {
    schema_version: 3,
    user_selected_enabled: true,
    settings,
  });
  assert.deepEqual(
    loadPixelRoomSettings("source:workspace", fixture.storage),
    settings,
  );
  assert.deepEqual(
    loadPixelRoomSettings("other:workspace", fixture.storage),
    defaultPixelRoomSettings,
  );
  assert.equal(pixelRoomSettingsKey(" source:workspace "), key);
  assert.match(key, /source%3Aworkspace$/);
  assert.equal(fixture.values.size, 1);
});

test("obsolete preferences are neither read nor migrated into the new room", () => {
  const fixture = storageFixture();
  for (const version of [1, 2])
    fixture.values.set(
      `yichen.pixel_room.settings.v${version}:source`,
      JSON.stringify({
        schema_version: version,
        user_selected_enabled: true,
        settings: { ...defaultPixelRoomSettings, enabled: true },
      }),
    );
  assert.deepEqual(
    loadPixelRoomSettings("source", fixture.storage),
    defaultPixelRoomSettings,
  );
  assert.deepEqual(fixture.reads, [pixelRoomSettingsKey("source")]);
  assert.equal(fixture.values.size, 2);
});

test("malformed, unconfirmed and unsupported envelopes cannot auto-enable the room", () => {
  const fixture = storageFixture(),
    key = pixelRoomSettingsKey("source");
  for (const stored of [
    "{",
    "null",
    JSON.stringify({ enabled: true }),
    JSON.stringify({
      schema_version: 2,
      user_selected_enabled: true,
      settings: { enabled: true },
    }),
    JSON.stringify({
      schema_version: 4,
      user_selected_enabled: true,
      settings: { enabled: true },
    }),
    JSON.stringify({
      schema_version: 3,
      user_selected_enabled: false,
      settings: { enabled: true },
    }),
  ]) {
    fixture.values.set(key, stored);
    assert.deepEqual(
      loadPixelRoomSettings("source", fixture.storage),
      defaultPixelRoomSettings,
    );
  }
});

test("invalid source identifiers and unavailable browser storage fail without cross-source writes", () => {
  const fixture = storageFixture();
  for (const personId of ["", " ", "source\nother", "a".repeat(257)]) {
    assert.throws(() => pixelRoomSettingsKey(personId), /invalid_person_scope/);
    assert.deepEqual(
      loadPixelRoomSettings(personId, fixture.storage),
      defaultPixelRoomSettings,
    );
    savePixelRoomSettings(personId, defaultPixelRoomSettings, fixture.storage);
  }
  assert.equal(fixture.values.size, 0);
  assert.equal(fixture.reads.length, 0);
  const unavailable = {
    getItem() {
      throw new Error("storage unavailable");
    },
    setItem() {
      throw new Error("storage unavailable");
    },
  };
  assert.deepEqual(
    loadPixelRoomSettings("source", unavailable),
    defaultPixelRoomSettings,
  );
  assert.deepEqual(
    savePixelRoomSettings("source", defaultPixelRoomSettings, unavailable),
    defaultPixelRoomSettings,
  );
  assert.deepEqual(
    loadPixelRoomSettings("source", null),
    defaultPixelRoomSettings,
  );
});

test("the settings surface renders exactly four usable controls without obsolete appearance options", () => {
  const html = renderToStaticMarkup(
    <PixelRoomSettingsPanel
      personId="source"
      compact
      value={{
        enabled: true,
        showStatusBubbles: false,
        showRemoteMembers: true,
        animateActors: false,
      }}
    />,
  );
  assert.equal((html.match(/type="checkbox"/g) ?? []).length, 4);
  assert.equal((html.match(/checked=""/g) ?? []).length, 2);
  for (const label of [
    "启用像素房间",
    "显示状态气泡",
    "显示在线成员",
    "播放动作帧",
  ])
    assert.ok(html.includes(label));
  assert.match(html, /pixel-room-settings--compact/);
  assert.doesNotMatch(
    html,
    /房间色调|晴日|花园|暮色|<select|pixel-room-toggle/,
  );
});
