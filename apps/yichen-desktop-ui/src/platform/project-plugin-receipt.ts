export type ProjectPrivateMaterialCleanup = Readonly<{ removed: number; absent: number; retained: number }>;

export type ProjectPluginCommittedReceipt = Readonly<{
  status: "committed";
  privateMaterialCleanup?: ProjectPrivateMaterialCleanup;
}>;

const count = (value: unknown): value is number => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;

// Cleanup evidence is optional and cannot negate a separately verified logical commit.
export function projectPluginCommittedReceipt(cleanup: unknown): ProjectPluginCommittedReceipt {
  if (cleanup === null || typeof cleanup !== "object" || Array.isArray(cleanup) || Object.keys(cleanup).length !== 3) {
    return { status: "committed" };
  }
  const { removed, absent, retained } = cleanup as Record<string, unknown>;
  if (!count(removed) || !count(absent) || !count(retained) || removed + absent + retained < 1 || removed + absent + retained > 17) {
    return { status: "committed" };
  }
  return { status: "committed", privateMaterialCleanup: { removed, absent, retained } };
}
