import assert from "node:assert/strict";

export function requiredFixture<T>(value: T): NonNullable<T> {
  assert.ok(value !== undefined && value !== null, "Expected fixture structure must exist");
  return value as NonNullable<T>;
}
