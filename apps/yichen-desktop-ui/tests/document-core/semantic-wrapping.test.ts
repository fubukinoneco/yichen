import assert from "node:assert/strict";
import test from "node:test";
import {
  compileSemanticConstruction,
  createSemanticNode,
  fitConstruction,
  ruleFromText,
  semanticNodeSvg,
  type SemanticConstruction,
} from "../../src/tools/document-core/semantic-construction.js";

const cases = [
  {
    name: "Latin field",
    text: "Unsaved semantic draft survived handoff",
    width: 240,
  },
  {
    name: "mixed field",
    text: "Hello你好 mixed text中英文続き repeated words",
    width: 90,
  },
  { name: "shape padding boundary", text: "abcdefghijklmnop", width: 48 },
  { name: "explicit empty rows", text: "A\n\nB\n", width: 80 },
];

for (const kind of ["text", "slot", "rect", "ellipse"] as const) {
  for (const fixture of cases) {
    test(`${kind} wrapping keeps all ${fixture.name} content within its grown height`, () => {
      const input: SemanticConstruction = {
        version: 1,
        width: 320,
        height: 100,
        nodes: [
          {
            ...createSemanticNode(kind),
            id: "field",
            x: 12,
            y: 12,
            width: fixture.width,
            height: 24,
            text: fixture.text,
            style: { fontSize: 16 },
          },
        ],
        rule: ruleFromText("{{field}}"),
      };
      const before = JSON.stringify(input);
      const fitted = fitConstruction(input);
      const node = fitted.nodes[0];
      assert.ok(node);
      const lines = [
        ...semanticNodeSvg(node).matchAll(/<tspan\b[^>]*>([^<]*)<\/tspan>/gu),
      ].map((match) => match[1]);
      assert.equal(lines.join(""), fixture.text.replaceAll("\n", ""));
      if (fixture.text.includes("\n\n"))
        assert.deepEqual(lines, ["A", "", "B", ""]);
      const bottomPadding = kind === "rect" || kind === "ellipse" ? 6 : 3;
      assert.ok(lines.length * 24 <= node.height - bottomPadding);
        assert.equal(
          compileSemanticConstruction(fitted).output,
          kind === "text" || kind === "slot" ? fixture.text : "",
        );
      assert.equal(JSON.stringify(input), before);
    });
  }
}
