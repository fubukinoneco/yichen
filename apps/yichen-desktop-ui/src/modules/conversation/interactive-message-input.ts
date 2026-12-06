// Mirrors the workbench's UTF-8 request limit; the editor itself is not bounded by it.
const maxBytes = 24 * 1024;
const encoder = new TextEncoder();

export function interactiveMessageTextError(text: string): string | null {
  if (text.length > maxBytes || (text.length * 3 > maxBytes && encoder.encode(text).byteLength > maxBytes)) {
    return `消息正文超过 ${maxBytes.toLocaleString("zh-CN")} 字节（UTF-8），请缩短后重试。`;
  }
  if (text.includes("\0")) return "消息正文包含无法发送的字符。";
  return null;
}
