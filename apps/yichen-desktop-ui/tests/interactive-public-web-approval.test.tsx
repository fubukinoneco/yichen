import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { InteractiveApprovalCard } from "../src/modules/conversation/interactive-approval-card.js";
import type { InteractiveApproval } from "../src/platform/interactive-conversation-runtime.js";

function render(ref: string, preview: InteractiveApproval["preview"], language: "zh" | "en" = "zh") {
  const approval: InteractiveApproval = {
    approval_id: "a".repeat(32), action_sha256: "b".repeat(64), permission_revision: "c".repeat(64),
    action: "tool", ref, mode: "user_approval", expires_at_unix_ms: Date.now() + 60_000, preview,
  };
  return renderToStaticMarkup(<InteractiveApprovalCard language={language} allowed
    row={{ kind: "approval", key: "public-web-approval", approval }} onDecision={() => {}} />);
}

test("a server-marked new card explains both operations, including the exact local lifetime and exclusions", () => {
  const workbench = render("workbench.common.web.search.v1",
    { operation: "public_search", query: "annual public report", public_web_consent: "conversation" });
  assert.match(workbench, /允许本对话联网搜索与读取公开网页/u);
  assert.match(workbench, /当前搜索词：.*annual public report/u);
  assert.match(workbench, /匿名读取.*本机当前账号的这次登录.*不含登录网页、下载或其他工具权限.*现有权限和站点限制仍生效/u);
  assert.match(workbench, /aria-describedby="[^"]*-web-scope"[^>]*>.*批准搜索与公开阅读/u);
  assert.doesNotMatch(workbench, /只允许这一次操作/u);

  const design = render("workbench.common.web.open.v1",
    { operation: "public_read", host: "research.example.test", public_web_consent: "design_project" }, "en");
  assert.match(design, /web search and public webpage reading in this design project/u);
  assert.match(design, /Current site: .*research\.example\.test/u);
  assert.match(design, /revocation require renewed approval/u);
});

test("unmarked old public web cards and browser controls remain one-action approvals", () => {
  const old = render("workbench.common.web.open.v1", { operation: "public_read", host: "research.example.test" });
  const browser = render("tool-package:fake", { operation: "browser_service.open", destination_host: "research.example.test",
    public_web_consent: "conversation" });
  for (const html of [old, browser]) {
    assert.match(html, /只允许这一次操作/u);
    assert.doesNotMatch(html, /批准搜索与公开阅读/u);
  }
});

test("public media discovery shares read consent, while import names one separate download and destination", () => {
  const ref = "workbench.common.public-media.v1";
  const discover = render(ref, { operation: "public_media_discover", host: "museum.example.edu", public_web_consent: "conversation" });
  assert.match(discover, /当前站点：.*museum\.example\.edu/u);
  assert.match(discover, /批准搜索与公开阅读/u);
  assert.doesNotMatch(discover, /允许下载这一个素材/u);

  const url = "https://static.example.edu/gallery/the-exact-clip.mp4";
  const download = render(ref, { operation: "public_media_download", url, destination: "conversation" });
  assert.match(download, /下载公开素材审批/u);
  assert.match(download, /下载地址：.*https:\/\/static\.example\.edu\/gallery\/the-exact-clip\.mp4/u);
  assert.match(download, /本对话的当前回复中.*不使用登录凭据，不授权其他下载/u);
  assert.match(download, /aria-describedby="[^"]*-target [^"]*-media-download"[^>]*>.*允许下载这一个素材/u);
  assert.doesNotMatch(download, /批准搜索与公开阅读/u);

  const design = render(ref, { operation: "public_media_download", url, destination: "design_project" }, "en");
  assert.match(design, /adds a copy to this design&#x27;s materials. It does not place it on a page/u);
  assert.match(design, /Allow this one download/u);
});
