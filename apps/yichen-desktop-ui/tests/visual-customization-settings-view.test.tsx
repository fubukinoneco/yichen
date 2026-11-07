import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import { VisualCustomizationSettings } from "../src/components/settings/visual-customization-settings.js";
import { defaultVisualPreferences } from "../src/design/visual-preferences.js";

test("desktop appearance exposes single image and direct-child folder import", () => {
  const html = renderToStaticMarkup(
    <VisualCustomizationSettings
      personId={"a".repeat(64)}
      preferences={defaultVisualPreferences}
      onChange={() => {}}
    />,
  );

  assert.match(html, /单图/);
  assert.match(html, /导入图片文件夹/);
  assert.match(html, /只读取所选文件夹的直接子级/);
  assert.match(html, /不递归读取子文件夹/);
  assert.match(html, /图片透明度/);
  assert.doesNotMatch(html, /disabled=""[^>]*>单图/);
  assert.doesNotMatch(html, /disabled=""[^>]*>幻灯片/);
  assert.match(html, /界面主题/);
  assert.match(html, /aria-pressed="true"[^>]*>默认主题/);
  assert.match(html, /aria-pressed="false"[^>]*>琉璃风/);
});

test("liuli preferences select the liuli theme without changing surface controls", () => {
  const html = renderToStaticMarkup(
    <VisualCustomizationSettings
      personId={"b".repeat(64)}
      preferences={{ ...defaultVisualPreferences, theme: "liuli" }}
      onChange={() => {}}
    />,
  );
  assert.match(html, /aria-pressed="false"[^>]*>默认主题/);
  assert.match(html, /aria-pressed="true"[^>]*>琉璃风/);
  assert.match(html, /桌面背景类型/);
});
