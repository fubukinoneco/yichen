import test from "node:test";
import assert from "node:assert/strict";
import { assertDistinctLoopbackPair, WINWIN_CASE_SCOPE } from "./winwin-communication-cases.mjs";

const peer=(address,person,workspace) => ({endpoint:`https://${address}:29461`,identity:{person_id:person.repeat(64),personal_workspace_id:workspace.repeat(32)}});
test("local double-client proof never becomes physical two-PC proof or two ports on one address",() => {
  const a=peer("127.0.0.2","a","b"), b=peer("127.0.0.3","c","d");
  assert.doesNotThrow(() => assertDistinctLoopbackPair(a,b));
  assert.throws(() => assertDistinctLoopbackPair(a,{...b,endpoint:"https://127.0.0.2:29462"}));
  assert.throws(() => assertDistinctLoopbackPair(a,{...b,endpoint:"https://example.com:29462"}));
  assert.throws(() => assertDistinctLoopbackPair(a,{...b,identity:a.identity}));
  assert.match(WINWIN_CASE_SCOPE,/not physical/u);
});
