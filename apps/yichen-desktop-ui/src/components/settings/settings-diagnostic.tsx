export function settingsDiagnosticCode(cause: unknown): string | null {
  const candidate =
    typeof cause === "object" && cause !== null && "code" in cause
      ? String(cause.code)
      : cause instanceof Error
        ? cause.message
        : typeof cause === "string"
          ? cause
          : "";
  return candidate.length <= 160 &&
    /^(?:llm|ipc|maintenance|installer|capability_registry|yichen|beichen|ocr|model|visual|native_file|desktop|version_maintenance|conversation\.framework)\.[a-z0-9_.]+$/u.test(
      candidate,
    )
    ? candidate
    : null;
}

export function SettingsDiagnostic({
  code,
}: Readonly<{ code: string | null | undefined }>) {
  const safeCode = settingsDiagnosticCode(code);
  return safeCode === null ? null : (
    <details className="settings-diagnostic">
      <summary>诊断代码</summary>
      <code>{safeCode}</code>
    </details>
  );
}
