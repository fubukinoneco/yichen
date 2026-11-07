import assert from "node:assert/strict";
import test from "node:test";

import type { ComponentLayoutRestoreResult } from "../src/components/component-layout-restoration.js";
import {
  consumeSharedComponentLayoutRestoration,
  createSharedComponentLayoutRestoration,
  retainSharedComponentLayoutRestoration,
} from "../src/components/shared-component-layout-restoration.js";

const emptyResult: ComponentLayoutRestoreResult = {
  restored: [],
  permanent: [],
  deferred: [],
};

test("StrictMode replacement adopts shared bindings without orphan compensation", async () => {
  let resolve: (result: ComponentLayoutRestoreResult) => void = () => {};
  const operation = createSharedComponentLayoutRestoration(
    new Promise<ComponentLayoutRestoreResult>((complete) => {
      resolve = complete;
    }),
  );
  let firstActive = true;
  let applied = 0;
  let compensated = 0;
  const releaseFirst = retainSharedComponentLayoutRestoration(operation);
  const first = consumeSharedComponentLayoutRestoration(
    operation,
    () => firstActive,
    () => {
      applied += 1;
    },
    () => {
      compensated += 1;
    },
  );
  firstActive = false;
  releaseFirst();
  const releaseSecond = retainSharedComponentLayoutRestoration(operation);
  const second = consumeSharedComponentLayoutRestoration(
    operation,
    () => true,
    () => {
      applied += 1;
    },
    () => {
      compensated += 1;
    },
  );

  resolve(emptyResult);
  assert.deepEqual(await Promise.all([first, second]), ["observed", "applied"]);
  assert.equal(applied, 1);
  assert.equal(compensated, 0);
  releaseSecond();
});

test("a genuinely abandoned restoration is compensated once", async () => {
  const operation = createSharedComponentLayoutRestoration(
    Promise.resolve(emptyResult),
  );
  let compensated = 0;
  const release = retainSharedComponentLayoutRestoration(operation);
  release();
  const consume = () =>
    consumeSharedComponentLayoutRestoration(
      operation,
      () => false,
      () => {},
      () => {
        compensated += 1;
      },
    );

  assert.deepEqual(await Promise.all([consume(), consume()]), [
    "compensated",
    "observed",
  ]);
  assert.equal(compensated, 1);
});
