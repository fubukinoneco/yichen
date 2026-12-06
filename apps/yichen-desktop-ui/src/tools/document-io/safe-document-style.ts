const SAFE_DOCUMENT_STYLE_PROPERTIES = new Set([
  "background-color",
  "border-bottom-color",
  "border-bottom-style",
  "border-bottom-width",
  "border-left-color",
  "border-left-style",
  "border-left-width",
  "border-right-color",
  "border-right-style",
  "border-right-width",
  "border-top-color",
  "border-top-style",
  "border-top-width",
  "color",
  "font-family",
  "font-size",
  "font-style",
  "font-variant",
  "font-weight",
  "height",
  "letter-spacing",
  "line-height",
  "margin-bottom",
  "margin-left",
  "margin-right",
  "margin-top",
  "max-height",
  "max-width",
  "min-height",
  "min-width",
  "padding-bottom",
  "padding-left",
  "padding-right",
  "padding-top",
  "text-align",
  "text-decoration-color",
  "text-decoration-line",
  "text-decoration-style",
  "text-indent",
  "text-transform",
  "vertical-align",
  "white-space",
  "width",
  "word-spacing",
]);

const UNSAFE_STYLE_VALUE =
  /(?:url|expression|var|attr)\s*\(|@import|javascript:|behavior\s*:|-moz-binding|[{}]/iu;

function containsControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const codeUnit = value.charCodeAt(index);
    if (codeUnit <= 0x1f || codeUnit === 0x7f) return true;
  }
  return false;
}

export function safeDocumentStyleProperty(
  property: string,
  value: string,
): boolean {
  const normalizedProperty = property.trim().toLowerCase();
  const normalizedValue = value.trim();
  return (
    SAFE_DOCUMENT_STYLE_PROPERTIES.has(normalizedProperty) &&
    normalizedValue.length > 0 &&
    normalizedValue.length <= 256 &&
    !containsControlCharacter(normalizedValue) &&
    !UNSAFE_STYLE_VALUE.test(normalizedValue)
  );
}

export function sanitizeDocumentInlineStyle(
  document: Document,
  source: string,
): string | null {
  if (source.length === 0 || source.length > 4_096) return null;
  const probe = document.createElement("span");
  probe.style.cssText = source;
  const retained: string[] = [];
  for (let index = 0; index < probe.style.length; index += 1) {
    const property = probe.style.item(index);
    const value = probe.style.getPropertyValue(property);
    if (safeDocumentStyleProperty(property, value)) {
      retained.push(`${property}: ${value.trim()}`);
    }
  }
  return retained.length === 0 ? null : retained.join("; ");
}

export function sanitizeDocumentClassNames(source: string): string | null {
  const retained = source
    .split(/\s+/u)
    .filter((name) => /^yc-doc-[a-z0-9_-]{1,64}$/u.test(name));
  return retained.length === 0 ? null : [...new Set(retained)].join(" ");
}
