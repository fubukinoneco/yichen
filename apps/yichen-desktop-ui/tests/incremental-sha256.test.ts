import assert from "node:assert/strict";
import test from "node:test";

import {
  createIncrementalSha256,
  INCREMENTAL_SHA256_FINALIZED_ERROR,
} from "../src/tools/document-reader/incremental-sha256.js";

const encoder = new TextEncoder();

test("incremental SHA-256 matches NIST message vectors", () => {
  const vectors = [
    {
      message: "",
      digest:
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    },
    {
      message: "abc",
      digest:
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    },
    {
      message: "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
      digest:
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
    },
  ] as const;

  for (const vector of vectors) {
    const bytes = encoder.encode(vector.message);
    const digest = createIncrementalSha256()
      .update(bytes.subarray(0, 1))
      .update(new Uint8Array())
      .update(bytes.subarray(1))
      .digestHex();
    assert.equal(digest, vector.digest, JSON.stringify(vector.message));
  }
});

test("incremental SHA-256 matches boundaries around its 64-byte block", () => {
  const vectors = new Map<number, string>([
    [0, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"],
    [1, "e7cf46a078fed4fafd0b5e3aff144802b853f8ae459a4f0c14add3314b7cc3a6"],
    [55, "2900465fcb533e05a158fd2b3be0e5e3b03740d83060aa3580e0d98a96bf2384"],
    [56, "31454ff48ef36af2f08fd511bdc37d9d5855ac23e992e5ff5445cb6b7674a674"],
    [63, "5f6401b96532c36de4e65beec0409b69b1d181864c8009b7a04f43e5d56350d1"],
    [64, "94eb5de4943613fd048dc93393ab06877405faa39c11f53e9386083339833e7e"],
    [65, "fc518669b6eb4b4dd91827ecacef86689c725bd5bab888fd3b26dbb196eec954"],
    [127, "0fe729ff19257bd6fec853acc2ea355f6b34b58e6c0f684c3e188fcdfcd9baae"],
    [128, "0aedd4856f8eba0963627336ad5144a9a7dbe12498e6066f0165fc97d8ddee4c"],
    [129, "4f1757ae4bffbae86d775b831765b75af154d52f7deaa46dd378051a2d3ad57f"],
    [1_000, "57799de80e3dd6e2ac4d40c41a150d1662f7f87d0d994776a2fdc37c39b0ea4e"],
  ]);

  for (const [length, expected] of vectors) {
    const bytes = patternedBytes(length);
    const hash = createIncrementalSha256();
    let offset = 0;
    let chunkIndex = 0;
    const chunkSizes = [1, 63, 2, 64, 7, 65, 3] as const;
    while (offset < bytes.byteLength) {
      const size = chunkSizes[chunkIndex % chunkSizes.length] ?? 1;
      const end = Math.min(offset + size, bytes.byteLength);
      hash.update(bytes.subarray(offset, end));
      hash.update(new Uint8Array());
      offset = end;
      chunkIndex += 1;
    }
    assert.equal(hash.digestHex(), expected, `length ${length}`);
  }
});

test("incremental SHA-256 handles the NIST million-a vector in chunks", () => {
  const hash = createIncrementalSha256();
  const chunk = new Uint8Array(1_000).fill("a".charCodeAt(0));
  for (let index = 0; index < 1_000; index += 1) hash.update(chunk);
  assert.equal(
    hash.digestHex(),
    "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
  );
});

test("incremental SHA-256 consumes a chunk without retaining its backing bytes", () => {
  const bytes = patternedBytes(65);
  const hash = createIncrementalSha256().update(bytes);
  bytes.fill(0);
  assert.equal(
    hash.digestHex(),
    "fc518669b6eb4b4dd91827ecacef86689c725bd5bab888fd3b26dbb196eec954",
  );
});

test("incremental SHA-256 permits exactly one finalization", () => {
  const hash = createIncrementalSha256();
  assert.equal(hash.update(encoder.encode("abc")), hash);
  assert.equal(
    hash.digestHex(),
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
  );
  assert.throws(
    () => hash.digestHex(),
    new RegExp(INCREMENTAL_SHA256_FINALIZED_ERROR.replaceAll(".", "\\."), "u"),
  );
  assert.throws(
    () => hash.update(new Uint8Array()),
    new RegExp(INCREMENTAL_SHA256_FINALIZED_ERROR.replaceAll(".", "\\."), "u"),
  );
});

function patternedBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = (index * 37 + 11) & 0xff;
  }
  return bytes;
}
