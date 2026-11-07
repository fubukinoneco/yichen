export function formatReleaseVersion(version: string): string {
  // Non-triplet historical labels remain visible; display formatting never changes a contract value.
  return version
    .trim()
    .replace(
      /^([0-9]+)\.([0-9]+)\.([0-9]+)((?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)$/u,
      (
        _match,
        major: string,
        formal: string,
        internal: string,
        suffix: string,
      ) =>
        `${BigInt(major)}.${BigInt(formal).toString().padStart(2, "0")}.${BigInt(internal).toString().padStart(2, "0")}${suffix}`,
    );
}
