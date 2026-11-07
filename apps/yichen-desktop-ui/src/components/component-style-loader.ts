import { COMPONENT_STYLE_MAX_BYTES } from "./component-authoring-limits.generated.js";

const STYLE_ATTRIBUTE = "data-yichen-component-style";

export { COMPONENT_STYLE_MAX_BYTES };

type InstalledStyle = {
  readonly cssText: string;
  readonly element: HTMLStyleElement;
  references: number;
};

const installedStyles = new Map<string, InstalledStyle>();

/** Acquires one package-owned stylesheet without coupling it to the app shell. */
export function installComponentStyleSheet(
  styleId: string,
  cssText: string,
): () => void {
  if (
    styleId.length < 3 ||
    styleId.length > 192 ||
    !/^[a-z0-9]+(?:[._-][a-z0-9]+)+$/u.test(styleId)
  ) {
    throw new Error("component.style.invalid_id");
  }
  if (
    cssText.length === 0 ||
    new TextEncoder().encode(cssText).byteLength > COMPONENT_STYLE_MAX_BYTES
  ) {
    throw new Error("component.style.invalid_size");
  }
  if (typeof document === "undefined") {
    return () => undefined;
  }
  let entry = installedStyles.get(styleId);
  if (entry === undefined) {
    const adopted = Array.from(
      document.head.querySelectorAll<HTMLStyleElement>(
        `style[${STYLE_ATTRIBUTE}]`,
      ),
    ).find((style) => style.dataset.yichenComponentStyle === styleId);
    const element = adopted ?? document.createElement("style");
    if (adopted !== undefined && adopted.textContent !== cssText) {
      throw new Error("component.style.content_mismatch");
    }
    if (adopted === undefined) {
      element.dataset.yichenComponentStyle = styleId;
      element.textContent = cssText;
      document.head.append(element);
    }
    entry = { cssText, element, references: 0 };
    installedStyles.set(styleId, entry);
  } else if (entry.cssText !== cssText) {
    throw new Error("component.style.content_mismatch");
  }
  entry.references += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const current = installedStyles.get(styleId);
    if (current !== entry) return;
    current.references -= 1;
    if (current.references > 0) return;
    installedStyles.delete(styleId);
    current.element.remove();
  };
}

export function componentStyleSheetMetrics(): Readonly<{
  installed: number;
  references: number;
}> {
  let references = 0;
  for (const entry of installedStyles.values()) {
    references += entry.references;
  }
  return Object.freeze({ installed: installedStyles.size, references });
}
