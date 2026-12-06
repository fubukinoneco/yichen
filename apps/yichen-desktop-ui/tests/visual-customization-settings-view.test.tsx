import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import { VisualCustomizationSettings } from "../src/components/settings/visual-customization-settings.js";
import { applyColorTheme, COLOR_THEMES } from "../src/design/color-themes.js";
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
  assert.match(
    html,
    /<option value="qionghua-white" selected="">琼花白（默认）<\/option>/,
  );
  assert.match(html, /<option value="cream-mint">奶油薄荷<\/option>/);
  assert.match(html, /<option value="night">黑夜<\/option>/);
  assert.match(html, /<option value="liuli">琉璃风<\/option>/);
  assert.match(html, /aria-label="新建配色方案" aria-haspopup="dialog"/);
  assert.match(html, /界面主题与配色[\s\S]*<legend>对话气泡<\/legend>[\s\S]*自定义AI 气泡[\s\S]*自定义用户气泡[\s\S]*桌面背景类型/);
});

test("liuli preferences select the liuli theme without changing surface controls", () => {
  const html = renderToStaticMarkup(
    <VisualCustomizationSettings
      personId={"b".repeat(64)}
      preferences={applyColorTheme(defaultVisualPreferences, "liuli")}
      onChange={() => {}}
    />,
  );
  assert.match(html, /<option value="qionghua-white">琼花白（默认）<\/option>/);
  assert.match(html, /<option value="liuli" selected="">琉璃风<\/option>/);
  const { assistant, user } = COLOR_THEMES[3].conversationBubbleColors;
  assert.match(html, new RegExp(`aria-label="自定义AI 气泡" value="${assistant}"`));
  assert.match(html, new RegExp(`aria-label="自定义用户气泡" value="${user}"`));
  assert.match(html, /桌面背景类型/);
});
