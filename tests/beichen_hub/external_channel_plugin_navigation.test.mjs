import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { JSDOM } from "jsdom";

const navigation = readFileSync(new URL("../../core/beichen_hub/native_ui/navigation.js", import.meta.url), "utf8");
const origin = "http://tauri.localhost";
const nonce = "11111111-1111-4111-8111-111111111111";
const requestSource = "yichen.beichen.channel_plugin_presentation";
const responseSource = "yichen.desktop.channel_plugin_presentation";

test("the visible native directory can recover a missed channel ready through the formal desktop origin", async () => {
  const { window: parent } = new JSDOM("<iframe></iframe>", { url: origin, runScripts: "outside-only" });
  const child = parent.document.querySelector("iframe").contentWindow;
  const messages = [];
  parent.postMessage = (message, target) => messages.push({ ...message, target });
  child.document.body.innerHTML = `<main><details data-settings-directory-category="external" open>
    <div data-channel-plugin-navigation hidden></div></details><section id="app"></section></main>`;
  const send = (eventOrigin, message, source = parent) => child.dispatchEvent(new child.MessageEvent("message", {
    origin: eventOrigin, source, data: { source: responseSource, version: 1, ...message },
  }));
  try {
    child.eval(`const embedded = true; const app = document.querySelector('#app'); let path = '/settings';
      let xingshiFormalParentOrigin = null;
      window.fixtureFormalReady = origin => {
        window.dispatchEvent(new Event('xingshi-formal-display-scope'));
        xingshiFormalParentOrigin = origin;
      };
      ${navigation}
      installChannelPluginNavigation();`);
    assert.deepEqual(messages, []);

    // Formal ready announces its scope before saving the source origin.
    child.fixtureFormalReady(origin);
    await Promise.resolve();
    assert.deepEqual(messages, [{ source: requestSource, version: 1, kind: "hello", target: origin }]);

    send(origin, { kind: "ready", nonce }, child);
    assert.equal(messages.length, 1);
    send(origin, { kind: "ready", nonce });
    assert.deepEqual(messages.at(-1), { source: requestSource, version: 1, kind: "catalog", nonce, target: origin });
    const projection = child.document.querySelector("[data-channel-plugin-navigation]");
    const page = { plugin_id: "fixture.channel", package_digest: "a".repeat(64), page_id: "controls", label: "Channel fixture" };
    send(origin, { kind: "catalog", nonce, pages: [page] });
    assert.equal(projection.hidden, false);
    assert.equal(projection.querySelector("button")?.textContent, page.label);

    send(origin, { kind: "ready", nonce });
    assert.equal(messages.length, 2);
    assert.equal(projection.hidden, false);
    assert.equal(projection.querySelector("button")?.textContent, page.label);
    send(origin, { kind: "catalog", nonce: "wrong", pages: [] });
    assert.equal(projection.hidden, false);
  } finally {
    parent.close();
  }
});
