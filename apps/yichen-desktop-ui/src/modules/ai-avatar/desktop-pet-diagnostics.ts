const MAX_REPORTS_PER_SCOPE = 8;
const reportCounts = new Map<string, number>();

function safeMessage(error: unknown): string {
  if (error instanceof Error && error.message !== "") {
    return error.message.slice(0, 512);
  }
  if (typeof error === "string" && error !== "") {
    return error.slice(0, 512);
  }
  return `desktop_pet.runtime_operation_failed:${String(error)}`;
}

export function reportDesktopPetError(scope: string, error: unknown): void {
  const normalizedScope = /^[a-z0-9_.-]{1,64}$/i.test(scope)
    ? scope
    : "unknown";
  const count = reportCounts.get(normalizedScope) ?? 0;
  if (count >= MAX_REPORTS_PER_SCOPE) return;
  reportCounts.set(normalizedScope, count + 1);
  console.error(
    `[YICHEN-DESKTOP-PET-${normalizedScope.toUpperCase()}]`,
    safeMessage(error),
  );
  if (count + 1 === MAX_REPORTS_PER_SCOPE) {
    console.error(
      `[YICHEN-DESKTOP-PET-${normalizedScope.toUpperCase()}-SUPPRESSED]`,
      "additional errors suppressed",
    );
  }
}
