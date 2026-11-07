import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import { ServerConversationIdentity } from "../src/modules/conversation/server-conversation-identity.js";

test("current server identity displays the complete supplied account and an explicit AI registration prompt", () => {
  for (const businessAccountId of ["a".repeat(64), "b".repeat(32)]) {
    const html = renderToStaticMarkup(
      <ServerConversationIdentity businessAccountId={businessAccountId} />,
    );
    assert.match(html, new RegExp(`<code>${businessAccountId}</code>`));
    assert.match(html, /当前工作区虚拟 ID：/u);
    assert.match(html, /请将此 ID 告知你的 AI，由北辰判断并登记身份。/u);
    assert.match(html, /aria-label="复制当前工作区虚拟 ID"/u);
    assert.match(html, /title="复制当前工作区虚拟 ID"/u);
    assert.doesNotMatch(html, /member_id|personId|verified_native_owner/u);
  }
});

test("current identity is server-only, source-bound, clears on failed reads and shares the existing directory request", () => {
  const surface = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.tsx", "utf8",
  );
  const selection = surface.slice(
    surface.indexOf("const currentBusinessAccountId ="),
    surface.indexOf("useEffect(() => {", surface.indexOf("const currentBusinessAccountId =")),
  );
  assert.match(selection, /workspacePage.kind === "server"/u);
  assert.match(selection, /serverEnabled &&\s*!serverAccessInvalidated/u);
  assert.match(selection, /currentIdentity\?\.runtime === serverRuntime/u);
  assert.match(selection, /currentIdentity.workspaceId === workspaceId/u);
  assert.doesNotMatch(selection, /member_id|role|length/u);
  assert.match(surface, /listAllConversationDirectory\(workspaceId, serverRuntime\)/u);
  assert.doesNotMatch(surface, /listAllConversationMembers|serverRuntime\.directory\(/u);
  assert.match(surface, /request !== directoryLoadRef.current \|\|\s*serverRuntimeRef.current !== serverRuntime/u);
  assert.match(surface, /businessAccountId: directoryPage.current_business_account_id/u);
  assert.match(surface, /\.catch\(\(cause\) => \{\s*if \([\s\S]*?setCurrentIdentity\(null\);/u);
  assert.match(surface, /key=\{`\$\{props.serverRuntimes.runtimeScope\}:\$\{props.workspacePage.workspace_id\}:\$\{serverPage\?\.workspace_id/u);
  assert.match(surface, /key=\{`\$\{workspaceId\}:\$\{currentBusinessAccountId\}`\}/u);
});

test("identity copy reports failures without hiding the account and its layout permits full IDs to wrap", () => {
  const component = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/server-conversation-identity.tsx", "utf8",
  );
  const css = readFileSync(
    "apps/yichen-desktop-ui/src/modules/conversation/conversation-surface.css", "utf8",
  );
  assert.match(component, /clipboard.writeText\(businessAccountId\)/u);
  assert.match(component, /setCopyResult\("虚拟 ID 已复制"\)/u);
  assert.match(component, /setCopyResult\("无法复制虚拟 ID，请手动选择复制"\)/u);
  assert.match(component, /role="status"/u);
  assert.match(css, /\.conversation-module__current-identity \{[^}]*grid-template-columns: minmax\(0, 1fr\) 32px/u);
  assert.match(css, /\.conversation-module__current-identity > code \{[^}]*overflow-wrap: anywhere;[^}]*user-select: text;/u);
});
