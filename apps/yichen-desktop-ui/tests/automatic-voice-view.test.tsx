import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { AutomaticVoiceSettings, BeichenExtensionSettings } from "../src/speech/beichen-extension-settings.js";
import { initialAiFloatingState } from "../src/ai/ai-floating-state.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";

const PERSON_ID = "a".repeat(64);

test("Hub extensions preserve two explicit subpages and default-off exclusive voice modes with all requested cues", () => {
  const header = renderToStaticMarkup(<BeichenExtensionSettings personId={PERSON_ID} assistantName="当前北辰" />);
  assert.match(header, /aria-label="北辰中枢扩展"/);
  assert.match(header, /role="tab"[^>]*>AI 形象设置/);
  assert.match(header, /role="tab"[^>]*>自动语音唤醒/);
  const html = renderToStaticMarkup(<AutomaticVoiceSettings personId={PERSON_ID} assistantName="当前北辰" />);
  assert.equal((html.match(/type="radio"/g) ?? []).length, 2);
  assert.match(html, /type="radio"[^>]*checked=""[^>]*value="wake_word"/);
  const enabled = html.match(/<input type="checkbox"[^>]*>/)?.[0];
  assert.ok(enabled); assert.doesNotMatch(enabled, /checked/);
  assert.match(html, /placeholder="当前北辰"/);
  assert.match(html, /value="5"/);
  for (const cue of ["在的在的，你说", "嗯，请说", "叮", "自定义提示音"]) assert.ok(html.includes(cue));
});

test("manual conversation voice exposes click-start rather than press-and-hold copy", () => {
  const activityContext = { projection: { schema_version: 1 as const, surface: { kind: "full_page" as const, surface_id: "voice-fixture", title: "北辰对话" },
    workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] };
  const html = renderToStaticMarkup(<AiConversationSurface state={{ ...initialAiFloatingState, open: true, conversationView: "conversation" }}
    activityContext={activityContext} dispatch={() => undefined} onSend={async () => undefined} onVoiceCaptured={async () => undefined}
    onRespondInteraction={async () => undefined} onLoadOlderMessages={async () => undefined} onRefreshAppearance={() => undefined}
    onCancel={async () => undefined} onPickAttachments={async () => undefined} onDropPaths={async () => undefined}
    onRemoveAttachment={async () => undefined} onSaveAttachment={async () => undefined} />);
  assert.match(html, /aria-label="开始录音"/);
  assert.doesNotMatch(html, /按住.*录音|松开.*发送/);
});
