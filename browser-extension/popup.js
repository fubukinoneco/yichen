const BRIDGE_PORT = 17823;
const STORAGE_KEY = "yichen_pairing_code";

function detectBrowser() {
  const ua = navigator.userAgent;
  if (/Edg\//i.test(ua)) return "edge";
  if (/Firefox\//i.test(ua)) return "firefox";
  return "chrome";
}

async function sendCurrentPage() {
  const status = document.getElementById("status");
  const input = document.getElementById("code");
  const code = input.value.trim();
  if (code.length !== 6) {
    status.textContent = "请输入 6 位配对码";
    return;
  }
  status.textContent = "读取当前页…";
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab || !tab.url) {
    status.textContent = "无法读取当前标签页";
    return;
  }
  if (!/^https?:\/\//i.test(tab.url)) {
    status.textContent = "仅支持 http/https 页面";
    return;
  }
  try {
    const response = await fetch(`http://127.0.0.1:${BRIDGE_PORT}/v1/capture`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        token: code,
        url: tab.url,
        title: tab.title || "",
        browser: detectBrowser(),
      }),
    });
    const data = await response.json().catch(() => ({}));
    if (response.ok && data.ok) {
      await chrome.storage.local.set({ [STORAGE_KEY]: code });
      status.textContent = "已发送到易辰";
    } else {
      status.textContent = data.message || "发送失败，请确认易辰已打开";
    }
  } catch {
    status.textContent = "无法连接易辰，请确认易辰已打开";
  }
}

document.addEventListener("DOMContentLoaded", async () => {
  const input = document.getElementById("code");
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  if (typeof stored[STORAGE_KEY] === "string") {
    input.value = stored[STORAGE_KEY];
  }
  document.getElementById("send").addEventListener("click", () => {
    void sendCurrentPage();
  });
});
