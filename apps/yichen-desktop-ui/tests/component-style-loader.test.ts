import assert from "node:assert/strict";
import test from "node:test";

import {
  COMPONENT_STYLE_MAX_BYTES,
  componentStyleSheetMetrics,
  installComponentStyleSheet,
} from "../src/components/component-style-loader.js";

test("component styles are reference counted and removed after the last projection", () => {
  withFakeDocument((head) => {
    const first = installComponentStyleSheet(
      "yichen.test.frontend.v1",
      ".test { color: red; }",
    );
    const second = installComponentStyleSheet(
      "yichen.test.frontend.v1",
      ".test { color: red; }",
    );
    assert.deepEqual(componentStyleSheetMetrics(), {
      installed: 1,
      references: 2,
    });
    assert.equal(head.styles.length, 1);

    first();
    first();
    assert.deepEqual(componentStyleSheetMetrics(), {
      installed: 1,
      references: 1,
    });
    assert.equal(head.styles.length, 1);

    second();
    assert.deepEqual(componentStyleSheetMetrics(), {
      installed: 0,
      references: 0,
    });
    assert.equal(head.styles.length, 0);
  });
});

test("component style ids, sizes, and same-id content are fail closed", () => {
  withFakeDocument(() => {
    assert.throws(
      () => installComponentStyleSheet("bad", ".test {}"),
      /component\.style\.invalid_id/u,
    );
    assert.throws(
      () => installComponentStyleSheet("yichen.test.frontend", ""),
      /component\.style\.invalid_size/u,
    );
    const release = installComponentStyleSheet(
      "yichen.test.frontend",
      ".test { color: red; }",
    );
    assert.throws(
      () =>
        installComponentStyleSheet(
          "yichen.test.frontend",
          ".test { color: blue; }",
        ),
      /component\.style\.content_mismatch/u,
    );
    release();
  });
});

test("component style installation shares the authoring byte boundary", () => {
  withFakeDocument(() => {
    const prefix = ".test { display: block; }\n/*";
    const suffix = "*/";
    const exact = `${prefix}${"x".repeat(
      COMPONENT_STYLE_MAX_BYTES -
        new TextEncoder().encode(prefix + suffix).byteLength,
    )}${suffix}`;

    const release = installComponentStyleSheet(
      "yichen.test.frontend.limit",
      exact,
    );
    assert.throws(
      () =>
        installComponentStyleSheet(
          "yichen.test.frontend.limit-overflow",
          `${exact}x`,
        ),
      /component\.style\.invalid_size/u,
    );
    release();
  });
});

type FakeStyle = {
  dataset: Record<string, string>;
  textContent: string | null;
  remove(): void;
};

function withFakeDocument(
  run: (head: Readonly<{ styles: FakeStyle[] }>) => void,
): void {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "document");
  const styles: FakeStyle[] = [];
  const head = {
    styles,
    querySelectorAll: () => styles,
    append: (style: FakeStyle) => styles.push(style),
  };
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: {
      head,
      createElement: () => {
        const style: FakeStyle = {
          dataset: {},
          textContent: null,
          remove: () => {
            const index = styles.indexOf(style);
            if (index >= 0) styles.splice(index, 1);
          },
        };
        return style;
      },
    },
  });
  try {
    run(head);
  } finally {
    if (descriptor === undefined) {
      Reflect.deleteProperty(globalThis, "document");
    } else {
      Object.defineProperty(globalThis, "document", descriptor);
    }
  }
}
