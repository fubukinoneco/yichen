import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const output = resolve(root, ".tmp/identity-gate-layout-browser");
await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, {
  production: true,
  splitting: false,
});
const result = await build({
  ...options,
  entryPoints: [
    resolve(
      root,
      "apps/yichen-desktop-ui/tests/fixtures/identity-gate-layout-browser.tsx",
    ),
  ],
  outdir: undefined,
  outfile: resolve(output, "fixture.js"),
  write: false,
});
const files = new Map(
  result.outputFiles.map((file) => [
    file.path.split(/[\\/]/).at(-1),
    file.contents,
  ]),
);
for (const name of ["celestial-shell-background.png", "celestial-mark.png"]) {
  files.set(
    `brand/${name}`,
    await readFile(resolve(root, "apps/yichen-desktop-ui/public/brand", name)),
  );
}
const server = createServer((request, response) => {
  const path = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
  const file = files.get(path.slice(1));
  if (file) {
    response.setHeader(
      "Content-Type",
      path.endsWith(".png")
        ? "image/png"
        : path.endsWith(".css")
          ? "text/css"
          : "text/javascript",
    );
    response.end(file);
    return;
  }
  if (path !== "/") {
    response.writeHead(404).end();
    return;
  }
  response.setHeader("Content-Type", "text/html; charset=utf-8");
  response.end(
    '<!doctype html><html lang="zh-CN"><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>',
  );
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
const measurements = [];
const failures = [];
const cases = [
  { name: "native-first-new", width: 960, height: 640, mode: "new" },
  {
    name: "native-first-new-mismatch",
    width: 960,
    height: 640,
    mode: "mismatch",
  },
  { name: "native-first-import", width: 960, height: 640, mode: "import" },
  {
    name: "native-first-import-error",
    width: 960,
    height: 640,
    mode: "import-error",
  },
  {
    name: "native-first-recovery-error",
    width: 960,
    height: 640,
    mode: "recovery",
  },
  { name: "compact-first-new", width: 560, height: 640, mode: "new" },
  {
    name: "compact-first-new-mismatch",
    width: 560,
    height: 640,
    mode: "mismatch",
  },
  { name: "compact-first-import", width: 560, height: 640, mode: "import" },
  {
    name: "compact-first-import-error",
    width: 560,
    height: 640,
    mode: "import-error",
  },
  { name: "reference-first-new", width: 590, height: 762, mode: "new" },
  { name: "reference-first-import", width: 590, height: 762, mode: "import" },
  {
    name: "existing-account-registration",
    width: 960,
    height: 640,
    mode: "register",
    first: false,
  },
  {
    name: "login-unchanged-width",
    width: 1180,
    height: 850,
    mode: "login",
    first: false,
  },
  {
    name: "short-height-fallback",
    width: 960,
    height: 480,
    mode: "mismatch",
    fallback: true,
  },
  {
    name: "narrow-fallback",
    width: 390,
    height: 640,
    mode: "mismatch",
    fallback: true,
  },
];

try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  const page = await browser.newPage();
  const errors = [];
  const unexpectedRequests = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const origin = `http://127.0.0.1:${server.address().port}`;
  await page.route("**/*", async (route) => {
    if (new URL(route.request().url()).origin !== origin) {
      unexpectedRequests.push(route.request().url());
      await route.abort();
    } else {
      await route.continue();
    }
  });

  for (const scenario of cases) {
    await page.setViewportSize({
      width: scenario.width,
      height: scenario.height,
    });
    const query = new URLSearchParams();
    if (scenario.first === false) query.set("first", "0");
    if (scenario.mode === "recovery") {
      query.set("failure", "component.identity_cleanup_failed");
    }
    await page.goto(`${origin}/?${query}`);
    await page.locator(".identity-panel").waitFor();
    await page.waitForFunction(() => {
      const image = document.querySelector(".identity-brand-mark img");
      return image?.complete && image.naturalWidth > 0;
    });
    if (scenario.mode === "register") {
      await page.getByRole("button", { name: "注册身份", exact: true }).click();
    }
    if (scenario.mode.startsWith("import")) {
      await page
        .getByRole("button", { name: "引用已有身份", exact: true })
        .click();
      await page
        .getByRole("button", { name: "选择导入源", exact: true })
        .click();
    }
    if (["mismatch", "recovery", "import-error"].includes(scenario.mode)) {
      await page
        .getByLabel("账号名", { exact: true })
        .fill("synthetic-layout-account");
      await page
        .getByLabel("个人密码", { exact: true })
        .fill("synthetic-only-password");
      if (scenario.mode !== "import-error") {
        await page
          .getByLabel("显示名", { exact: true })
          .fill("Synthetic Layout");
        await page
          .getByLabel("再次输入个人密码", { exact: true })
          .fill(
            scenario.mode === "mismatch"
              ? "different-synthetic-password"
              : "synthetic-only-password",
          );
      }
      await page.locator("form > .primary-action").click();
      await page.getByRole("alert").waitFor();
    }
    await page.locator(".identity-gate").evaluate((gate) => {
      gate.scrollTop = 0;
    });
    const geometry = await measureLayout(page);
    measurements.push({ name: scenario.name, ...geometry });
    await page.screenshot({ path: resolve(output, `${scenario.name}.png`) });
    const check = (condition, message) => {
      if (!condition) failures.push(`${scenario.name}: ${message}`);
    };
    check(
      geometry.documentFits,
      "document has horizontal or vertical overflow",
    );
    check(
      geometry.gateFitsHorizontally,
      "credential gate has horizontal overflow",
    );
    check(
      geometry.panelInnerScrollers.length === 0,
      "credential panel contains an inner scroller",
    );
    check(
      geometry.panelTop >= geometry.gateTop - 1,
      "top of credentials cannot be reached",
    );
    check(geometry.overlappingFields.length === 0, "form fields overlap");
    check(geometry.overflowingButtons.length === 0, "button labels overflow");
    check(
      !geometry.announcementOverlapsPanel,
      "announcement overlaps credentials",
    );
    check(geometry.brandLoaded, "production brand image did not load");
    if (scenario.mode === "login") {
      check(Math.abs(geometry.panelWidth - 400) <= 1, "login width changed");
    }
    if (!scenario.fallback) {
      check(
        geometry.gateScrollHeight <= geometry.gateClientHeight + 1,
        "ordinary window needs vertical credential scrolling",
      );
      check(
        geometry.controlsOutsideGate.length === 0,
        "ordinary window clips a credential control",
      );
    } else {
      check(
        geometry.gateScrollHeight > geometry.gateClientHeight,
        "small-window case did not exercise outer scrolling",
      );
      await page.locator(".identity-gate").evaluate((gate) => {
        gate.scrollTop = gate.scrollHeight;
      });
      const bottom = await measureLayout(page);
      check(
        bottom.submitTop >= bottom.gateTop &&
          bottom.submitBottom <= bottom.gateBottom + 1,
        "outer scroll cannot reach the submit button",
      );
      await page.locator("#identity-account-name").focus();
      const top = await measureLayout(page);
      check(
        top.accountTop >= top.gateTop - 1,
        "keyboard focus cannot return to the first field",
      );
    }
    const calls = await page.evaluate(() => window.identityLayoutFixture.calls);
    if (scenario.mode === "mismatch") {
      check(
        calls.create === 0 && calls.import === 0 && calls.login === 0,
        "password mismatch invoked an identity operation",
      );
    }
    if (scenario.mode === "import-error") {
      check(
        calls.import === 1 && calls.selectPackage === 1,
        "import error did not come from the isolated callback",
      );
    }
    if (scenario.mode === "recovery") {
      check(
        calls.create === 1 && calls.recover === 1,
        "recovery error did not exercise the isolated recovery callback",
      );
    }
  }
  assert.deepEqual(errors, [], "fixture has no browser exceptions");
  assert.deepEqual(
    unexpectedRequests,
    [],
    "fixture uses only local production assets and no external service",
  );
  await writeFile(
    resolve(output, "geometry.json"),
    `${JSON.stringify(measurements, null, 2)}\n`,
  );
  assert.deepEqual(failures, [], "identity layout contract batch");
  process.stdout.write(
    `Identity layout browser batch passed: ${cases.length} cases, real React auth controls/styles/artwork, no native or account writes; evidence in ${output}.\n`,
  );
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}

async function measureLayout(page) {
  return page.evaluate(() => {
    const gate = document.querySelector(".identity-gate");
    const panel = document.querySelector(".identity-panel");
    const rail = document.querySelector(".auth-announcement-rail");
    const form = panel.querySelector("form");
    const gateRect = gate.getBoundingClientRect();
    const panelRect = panel.getBoundingClientRect();
    const railRect = rail.getBoundingClientRect();
    const submitRect = form
      .querySelector(".primary-action")
      .getBoundingClientRect();
    const accountRect = document
      .querySelector("#identity-account-name")
      .getBoundingClientRect();
    const fields = [...form.children].map((element) => ({
      label: element.textContent.trim(),
      rect: element.getBoundingClientRect(),
    }));
    const overlaps = (left, right) =>
      Math.min(left.right, right.right) - Math.max(left.left, right.left) > 1 &&
      Math.min(left.bottom, right.bottom) - Math.max(left.top, right.top) > 1;
    const overlappingFields = fields.flatMap((left, index) =>
      fields
        .slice(index + 1)
        .filter((right) => overlaps(left.rect, right.rect))
        .map((right) => [left.label, right.label]),
    );
    return {
      documentFits:
        document.documentElement.scrollWidth <= innerWidth + 1 &&
        document.documentElement.scrollHeight <= innerHeight + 1,
      gateFitsHorizontally: gate.scrollWidth <= gate.clientWidth + 1,
      gateTop: gateRect.top,
      gateBottom: gateRect.bottom,
      gateClientHeight: gate.clientHeight,
      gateScrollHeight: gate.scrollHeight,
      panelTop: panelRect.top,
      panelBottom: panelRect.bottom,
      panelWidth: panelRect.width,
      panelHeight: panelRect.height,
      panelInnerScrollers: [panel, ...panel.querySelectorAll("*")]
        .filter(
          (element) =>
            ["auto", "scroll"].includes(getComputedStyle(element).overflowY) &&
            element.scrollHeight > element.clientHeight + 1,
        )
        .map((element) => element.className || element.tagName),
      controlsOutsideGate: [...form.querySelectorAll("input, select, button")]
        .filter((element) => {
          const rect = element.getBoundingClientRect();
          return (
            rect.top < gateRect.top - 1 ||
            rect.bottom > gateRect.bottom + 1 ||
            rect.left < gateRect.left - 1 ||
            rect.right > gateRect.right + 1
          );
        })
        .map(
          (element) => element.id || element.textContent.trim() || element.type,
        ),
      overlappingFields,
      overflowingButtons: [...gate.querySelectorAll("button")]
        .filter((button) => button.scrollWidth > button.clientWidth + 1)
        .map((button) => button.textContent.trim()),
      announcementOverlapsPanel: overlaps(railRect, panelRect),
      announcementWidth: railRect.width,
      brandLoaded:
        panel.querySelector(".identity-brand-mark img").naturalWidth > 0,
      submitTop: submitRect.top,
      submitBottom: submitRect.bottom,
      accountTop: accountRect.top,
    };
  });
}
