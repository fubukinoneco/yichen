(() => {
  if (window.parent === window || document.body?.dataset.embedded !== "true") return;

  const desktopOrigins = new Set(["http://tauri.localhost", "https://tauri.localhost", "tauri://localhost"]);
  const colorProperties = {
    content: "--appearance-content",
    contentText: "--appearance-content-text",
    toolbar: "--appearance-toolbar",
    toolbarText: "--appearance-toolbar-text",
    sidebar: "--appearance-sidebar",
    sidebarText: "--appearance-sidebar-text",
  };
  const colorKeys = Object.keys(colorProperties);
  const messageKeys = ["source", "version", "material", "scheme", "colors"];
  const hex = /^#[a-f0-9]{6}$/i;
  const exactKeys = (value, keys) => value !== null && typeof value === "object" &&
    !Array.isArray(value) && Object.keys(value).length === keys.length &&
    keys.every(key => Object.hasOwn(value, key));
  let applied = "";

  window.addEventListener("message", event => {
    if (!event.isTrusted || event.source !== window.parent || !desktopOrigins.has(event.origin)) return;
    const message = event.data;
    if (!exactKeys(message, messageKeys) || message.source !== "yichen.desktop.beichen_appearance" ||
        message.version !== 1 || (message.material !== "default" && message.material !== "liuli") ||
        (message.scheme !== "light" && message.scheme !== "dark") || !exactKeys(message.colors, colorKeys) ||
        colorKeys.some(key => typeof message.colors[key] !== "string" || !hex.test(message.colors[key]))) return;

    const colors = colorKeys.map(key => message.colors[key].toLowerCase());
    const next = [message.material, message.scheme, ...colors].join("|");
    if (next === applied) return;
    const root = document.documentElement;
    for (let index = 0; index < colorKeys.length; index++) {
      root.style.setProperty(colorProperties[colorKeys[index]], colors[index]);
    }
    root.dataset.yichenAppearanceMaterial = message.material;
    root.dataset.yichenAppearanceScheme = message.scheme;
    applied = next;
  });
})();
