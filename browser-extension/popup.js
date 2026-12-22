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
  if (!/^[0-9]{6}$/.test(code)) {
    status.textContent = "请输入 6 位配对码";
    return;
  }
  status.textContent = "读取当前页…";
  let tab;
  try {
    [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  } catch {
    status.textContent = "无法读取当前标签页";
    return;
  }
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
      redirect: "error",
      credentials: "omit",
      signal: AbortSignal.timeout(10000),
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        token: code,
        url: tab.url,
        title: tab.title || "",
        browser: detectBrowser(),
      }),
    });
    const data = await response.json();
    if (data?.ok === false) {
      status.textContent = data.message || "易辰未接收当前页";
      return;
    }
    if (!response.ok || data?.ok !== true) throw new Error("capture_unconfirmed");
  } catch {
    status.textContent = "未确认易辰是否接收，请先在易辰中核对";
    return;
  }
  // The bridge acknowledges staging only, not an import or a preference write.
  status.textContent = "易辰已接收网页信息";
  try {
    await chrome.storage.local.set({ [STORAGE_KEY]: code });
  } catch {
    status.textContent = "易辰已接收网页信息，但未记住配对码";
  }
}

document.addEventListener("DOMContentLoaded", async () => {
  const input = document.getElementById("code");
  const send = document.getElementById("send");
  let edited = false;
  input.addEventListener("input", () => { edited = true; });
  send.addEventListener("click", async () => {
    if (send.disabled) return;
    edited = true;
    send.disabled = true;
    try {
      await sendCurrentPage();
    } finally {
      send.disabled = false;
    }
  });
  try {
    const stored = await chrome.storage.local.get(STORAGE_KEY);
    const code = stored[STORAGE_KEY];
    if (!edited && !input.value && typeof code === "string" && /^[0-9]{6}$/.test(code)) input.value = code;
  } catch {
    if (!edited) document.getElementById("status").textContent = "未能读取配对码，请手动输入";
  }
});
