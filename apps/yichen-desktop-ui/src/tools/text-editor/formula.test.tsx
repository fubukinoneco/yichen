import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { TextFormula } from "./formula.js";

test("formula renders native MathML and does not trust embedded HTML or URLs", () => {
  const math = renderToStaticMarkup(<TextFormula source={"\\frac{a}{b}+x^2"} />);
  assert.match(math, /<math/);
  assert.match(math, /<mfrac>/);
  assert.match(math, /<msup>/);
  const untrusted = renderToStaticMarkup(<TextFormula source={"\\href{javascript:alert(1)}{click}"} />);
  assert.doesNotMatch(untrusted, /href=|<script/);
  assert.doesNotThrow(() => renderToStaticMarkup(<TextFormula source={"\\frac{"} />));
});
