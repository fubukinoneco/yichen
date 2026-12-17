// These browser-like primitives exist entirely inside QuickJS. LinkeDOM needs
// atob while loading its entity tables; never pass a host Buffer into the realm.
const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

globalThis.atob = (value) => {
  let input = String(value).replace(/[\t\n\f\r ]/g, "");
  if (input.length % 4 === 0) input = input.replace(/={1,2}$/, "");
  if (input.length % 4 === 1) throw new TypeError("Invalid Base64");
  const bytes = new Uint8Array(Math.floor(input.length * 6 / 8));
  let bits = 0;
  let buffer = 0;
  let offset = 0;
  for (const char of input) {
    const code = alphabet.indexOf(char);
    if (code < 0) throw new TypeError("Invalid Base64");
    buffer = (buffer << 6) | code;
    bits += 6;
    if (bits >= 8) bytes[offset++] = (buffer >> (bits -= 8)) & 255;
  }
  let result = "";
  for (let i = 0; i < bytes.length; i += 4096) result += String.fromCharCode(...bytes.subarray(i, i + 4096));
  return result;
};

globalThis.btoa = (value) => {
  const input = String(value);
  const result = [];
  for (let i = 0; i < input.length; i += 3) {
    const a = input.charCodeAt(i);
    const b = input.charCodeAt(i + 1) || 0;
    const c = input.charCodeAt(i + 2) || 0;
    if ((a | b | c) > 255) throw new TypeError("Invalid binary string");
    result.push(alphabet[a >> 2] + alphabet[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < input.length ? alphabet[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < input.length ? alphabet[c & 63] : "="));
  }
  return result.join("");
};

const discard = () => {};
globalThis.console = { debug: discard, log: discard, info: discard, warn: discard, error: discard };

globalThis.DOMException ??= class DOMException extends Error {
  constructor(message = "", name = "Error") {
    super(message);
    this.name = name;
  }
};

// LinkeDOM's CSS serializer uses ungrouped en-US numbers, not locale data.
// The fixed QuickJS build has no Intl; keep the fallback to that CSS contract.
globalThis.Intl ??= {
  NumberFormat: class NumberFormat {
    constructor(locale, options) {
      if (locale !== "en-US" || options?.useGrouping !== false || options.minimumFractionDigits !== 0 ||
          options.maximumFractionDigits !== 6) throw new RangeError("Locale formatting is unavailable");
    }
    format(value) {
      const text = Number(value).toFixed(6);
      return text.includes(".") && !text.includes("e") ? text.replace(/\.?0+$/, "") : text;
    }
  },
};
