function secureMutationKey(): string {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
    if (bytes.some((byte) => byte !== 0)) {
      return Array.from(bytes, (byte) =>
        byte.toString(16).padStart(2, "0"),
      ).join("");
    }
  }
  throw new Error("Secure random source returned an invalid mutation key");
}

export class RemoteMutationKeyLease {
  readonly #createKey: () => string;
  #lease: Readonly<{ signature: string; key: string }> | null = null;

  constructor(createKey: () => string = secureMutationKey) {
    this.#createKey = createKey;
  }

  keyFor(signature: string): string {
    if (this.#lease?.signature === signature) return this.#lease.key;
    const key = this.#createKey();
    this.#lease = { signature, key };
    return key;
  }

  clear(expectedKey?: string): void {
    if (expectedKey === undefined || this.#lease?.key === expectedKey)
      this.#lease = null;
  }
}
