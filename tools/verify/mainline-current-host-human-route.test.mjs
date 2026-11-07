import assert from "node:assert/strict";
import test from "node:test";
import { validateCurrentHostSyntheticHumanRoute } from "./mainline-existing-host-two-client.mjs";

const fixture = () => ({ catalog: { channels: [
  ...Array.from({ length: 18 }, (_, index) => ({ channel_id: `disabled_${index}`, enabled: false })),
  { channel_id: "synthetic_unified_05b9814e41e76b2a", provider_id: "synthetic_pdi", adapter: "openai", channel_role: "chat",
    auth_kind: "bearer", enabled: true, base_url: "http://127.0.0.1:12345/v1", models: [{ model_id: "synthetic-pdi-transport", operations: ["chat"] }] },
] }, settings: { revision: 1, join_connected_servers: true, group_require_trigger: true, group_regex_triggers: [] } });

test("only the exact existing loopback synthetic route and untriggered human group policy are admitted", () => {
  const { catalog, settings } = fixture();
  const proof = validateCurrentHostSyntheticHumanRoute(catalog, settings);
  assert.equal(proof.runner_model_tasks, 0); assert.equal(proof.other_channels_disabled, 18);
  assert.equal(proof.join_connected_servers, true);
  assert.equal(JSON.stringify(proof).includes("12345"), false);
});

test("other enabled channels, real endpoints, substituted models or group trigger changes are refused", () => {
  for (const change of [
    (c, s) => { c.channels[0].enabled = true; }, (c, s) => { c.channels[0].enabled = undefined; },
    (c, s) => { c.channels.pop(); }, (c, s) => { c.channels.at(-1).provider_id = "openai"; },
    (c, s) => { c.channels.at(-1).channel_id = "other"; },
    (c, s) => { c.channels.at(-1).base_url = "https://api.example.com/v1"; },
    (c, s) => { c.channels.at(-1).base_url = "http://userinfo@127.0.0.1:12345/v1"; },
    (c, s) => { c.channels.at(-1).models[0].model_id = "other-model"; },
    (c, s) => { c.channels.at(-1).models[0].operations.push("image_generation"); },
    (c, s) => { s.group_require_trigger = false; }, (c, s) => { s.group_regex_triggers.push(".*"); },
    (c, s) => { s.revision = 2; },
  ]) { const { catalog, settings } = fixture(); change(catalog, settings); assert.throws(() => validateCurrentHostSyntheticHumanRoute(catalog, settings)); }
});
