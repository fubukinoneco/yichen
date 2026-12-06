const COVER_REF_PATTERN = /^(netease|qq|kugou|bilibili):([0-9a-f]{64})$/u;

export function externalCoverAssetUrl(coverRef: string | null): string | null {
  if (coverRef === null) return null;
  const match = COVER_REF_PATTERN.exec(coverRef);
  if (match === null) return null;
  const provider = match[1];
  const digest = match[2];
  if (provider === undefined || digest === undefined) return null;
  const agent = globalThis.navigator?.userAgent ?? "Windows";
  return /Windows|Android/iu.test(agent)
    ? `http://yichen-cover.localhost/${provider}/${digest}`
    : `yichen-cover://localhost/${provider}/${digest}`;
}
