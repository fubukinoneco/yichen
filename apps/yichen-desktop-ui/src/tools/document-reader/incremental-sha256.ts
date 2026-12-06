const BLOCK_BYTES = 64;
const LENGTH_BYTES = 8;
const WORDS_PER_BLOCK = 16;
const WORDS_PER_SCHEDULE = 64;

const ROUND_CONSTANTS = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
  0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
  0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
  0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
  0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
  0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

const INITIAL_STATE = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
  0x1f83d9ab, 0x5be0cd19,
]);

export const INCREMENTAL_SHA256_FINALIZED_ERROR =
  "document_reader.sha256_finalized";

/** Incremental SHA-256 with a fixed 64-byte retained input buffer. */
export class IncrementalSha256 {
  private readonly state = INITIAL_STATE.slice();
  private readonly buffer = new Uint8Array(BLOCK_BYTES);
  private readonly schedule = new Uint32Array(WORDS_PER_SCHEDULE);
  private bufferLength = 0;
  private byteLengthHigh = 0;
  private byteLengthLow = 0;
  private finalized = false;

  update(bytes: Uint8Array): this {
    this.assertOpen();
    this.addByteLength(bytes.byteLength);

    let offset = 0;
    if (this.bufferLength > 0) {
      const copied = Math.min(
        BLOCK_BYTES - this.bufferLength,
        bytes.byteLength,
      );
      this.buffer.set(bytes.subarray(0, copied), this.bufferLength);
      this.bufferLength += copied;
      offset = copied;
      if (this.bufferLength === BLOCK_BYTES) {
        this.compress(this.buffer, 0);
        this.bufferLength = 0;
      }
    }

    while (offset + BLOCK_BYTES <= bytes.byteLength) {
      this.compress(bytes, offset);
      offset += BLOCK_BYTES;
    }

    if (offset < bytes.byteLength) {
      const remainder = bytes.subarray(offset);
      this.buffer.set(remainder, 0);
      this.bufferLength = remainder.byteLength;
    }
    return this;
  }

  digestHex(): string {
    this.assertOpen();
    this.finalized = true;

    this.buffer[this.bufferLength] = 0x80;
    this.bufferLength += 1;
    if (this.bufferLength > BLOCK_BYTES - LENGTH_BYTES) {
      this.buffer.fill(0, this.bufferLength);
      this.compress(this.buffer, 0);
      this.bufferLength = 0;
    }
    this.buffer.fill(0, this.bufferLength, BLOCK_BYTES - LENGTH_BYTES);

    const bitLengthHigh =
      ((this.byteLengthHigh << 3) | (this.byteLengthLow >>> 29)) >>> 0;
    const bitLengthLow = (this.byteLengthLow << 3) >>> 0;
    writeUint32BigEndian(this.buffer, 56, bitLengthHigh);
    writeUint32BigEndian(this.buffer, 60, bitLengthLow);
    this.compress(this.buffer, 0);

    const digest = Array.from(this.state, (word) =>
      word.toString(16).padStart(8, "0"),
    ).join("");
    this.buffer.fill(0);
    this.schedule.fill(0);
    this.state.fill(0);
    this.bufferLength = 0;
    this.byteLengthHigh = 0;
    this.byteLengthLow = 0;
    return digest;
  }

  private addByteLength(byteLength: number): void {
    const lowIncrement = byteLength >>> 0;
    const previousLow = this.byteLengthLow;
    this.byteLengthLow = (previousLow + lowIncrement) >>> 0;
    this.byteLengthHigh =
      (this.byteLengthHigh +
        Math.floor(byteLength / 0x1_0000_0000) +
        (this.byteLengthLow < previousLow ? 1 : 0)) >>>
      0;
  }

  private assertOpen(): void {
    if (this.finalized) {
      throw new Error(INCREMENTAL_SHA256_FINALIZED_ERROR);
    }
  }

  private compress(source: Uint8Array, offset: number): void {
    const words = this.schedule;
    for (let index = 0; index < WORDS_PER_BLOCK; index += 1) {
      const wordOffset = offset + index * 4;
      words[index] =
        (((source[wordOffset] ?? 0) << 24) |
          ((source[wordOffset + 1] ?? 0) << 16) |
          ((source[wordOffset + 2] ?? 0) << 8) |
          (source[wordOffset + 3] ?? 0)) >>>
        0;
    }
    for (let index = WORDS_PER_BLOCK; index < words.length; index += 1) {
      const word15 = words[index - 15] ?? 0;
      const word2 = words[index - 2] ?? 0;
      const sigma0 =
        rotateRight(word15, 7) ^ rotateRight(word15, 18) ^ (word15 >>> 3);
      const sigma1 =
        rotateRight(word2, 17) ^ rotateRight(word2, 19) ^ (word2 >>> 10);
      words[index] =
        ((words[index - 16] ?? 0) +
          sigma0 +
          (words[index - 7] ?? 0) +
          sigma1) >>>
        0;
    }

    let a = this.state[0] ?? 0;
    let b = this.state[1] ?? 0;
    let c = this.state[2] ?? 0;
    let d = this.state[3] ?? 0;
    let e = this.state[4] ?? 0;
    let f = this.state[5] ?? 0;
    let g = this.state[6] ?? 0;
    let h = this.state[7] ?? 0;

    for (let index = 0; index < words.length; index += 1) {
      const sum1 = rotateRight(e, 6) ^ rotateRight(e, 11) ^ rotateRight(e, 25);
      const choice = (e & f) ^ (~e & g);
      const temporary1 =
        (h +
          sum1 +
          choice +
          (ROUND_CONSTANTS[index] ?? 0) +
          (words[index] ?? 0)) >>>
        0;
      const sum0 = rotateRight(a, 2) ^ rotateRight(a, 13) ^ rotateRight(a, 22);
      const majority = (a & b) ^ (a & c) ^ (b & c);
      const temporary2 = (sum0 + majority) >>> 0;
      h = g;
      g = f;
      f = e;
      e = (d + temporary1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temporary1 + temporary2) >>> 0;
    }

    this.state[0] = ((this.state[0] ?? 0) + a) >>> 0;
    this.state[1] = ((this.state[1] ?? 0) + b) >>> 0;
    this.state[2] = ((this.state[2] ?? 0) + c) >>> 0;
    this.state[3] = ((this.state[3] ?? 0) + d) >>> 0;
    this.state[4] = ((this.state[4] ?? 0) + e) >>> 0;
    this.state[5] = ((this.state[5] ?? 0) + f) >>> 0;
    this.state[6] = ((this.state[6] ?? 0) + g) >>> 0;
    this.state[7] = ((this.state[7] ?? 0) + h) >>> 0;
  }
}

export function createIncrementalSha256(): IncrementalSha256 {
  return new IncrementalSha256();
}

function rotateRight(value: number, shift: number): number {
  return (value >>> shift) | (value << (32 - shift));
}

function writeUint32BigEndian(
  target: Uint8Array,
  offset: number,
  value: number,
): void {
  target[offset] = value >>> 24;
  target[offset + 1] = value >>> 16;
  target[offset + 2] = value >>> 8;
  target[offset + 3] = value;
}
