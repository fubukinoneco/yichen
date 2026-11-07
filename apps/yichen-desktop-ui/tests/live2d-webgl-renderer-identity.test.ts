import assert from "node:assert/strict";
import test from "node:test";
import {
  classifyLive2dWebGlRendererIdentity,
  requireLive2dHardwareWebGlRendererIdentity,
} from "../src/modules/live2d/webgl-renderer-identity.js";

test("Live2D accepts a specific hardware WebGL renderer identity", () => {
  assert.deepEqual(
    classifyLive2dWebGlRendererIdentity({
      unmaskedRenderer:
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 4060 Direct3D11 vs_5_0 ps_5_0, D3D11)",
      maskedRenderer: "WebKit WebGL",
    }),
    {
      accepted: true,
      identity:
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 4060 Direct3D11 vs_5_0 ps_5_0, D3D11)",
    },
  );
});

test("Live2D rejects known software WebGL renderer identities", () => {
  const softwareRenderers = [
    "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero)))",
    "ANGLE (Microsoft, Direct3D11 WARP)",
    "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11)",
    "llvmpipe (LLVM 18.1.8, 256 bits)",
    "Mesa X11 software rasterizer",
  ];

  for (const identity of softwareRenderers) {
    assert.deepEqual(
      classifyLive2dWebGlRendererIdentity({
        unmaskedRenderer: identity,
        maskedRenderer: "WebKit WebGL",
      }),
      {
        accepted: false,
        reason: "software_renderer",
        identity,
      },
    );
  }
});

test("Live2D fails closed when renderer identity is missing or generic", () => {
  for (const input of [
    { unmaskedRenderer: null, maskedRenderer: null },
    { unmaskedRenderer: "", maskedRenderer: "WebKit WebGL" },
    { unmaskedRenderer: "unknown", maskedRenderer: "ANGLE" },
  ]) {
    const decision = classifyLive2dWebGlRendererIdentity(input);
    assert.equal(decision.accepted, false);
    assert.equal(decision.reason, "identity_unavailable");
  }
});

test("Live2D never lets a masked hardware-looking value override software identity", () => {
  assert.deepEqual(
    classifyLive2dWebGlRendererIdentity({
      unmaskedRenderer: "Microsoft Basic Render Driver",
      maskedRenderer: "NVIDIA GeForce RTX 4090",
    }),
    {
      accepted: false,
      reason: "software_renderer",
      identity: "Microsoft Basic Render Driver",
    },
  );
});

test("Live2D runtime gate exposes stable fail-closed errors without fallback", () => {
  const debugRendererParameter = 37_446;
  const softwareGl = {
    RENDERER: 7937,
    getExtension: (name: string) =>
      name === "WEBGL_debug_renderer_info"
        ? { UNMASKED_RENDERER_WEBGL: debugRendererParameter }
        : null,
    getParameter: (parameter: number) =>
      parameter === debugRendererParameter
        ? "Google SwiftShader"
        : "WebKit WebGL",
  } as unknown as WebGLRenderingContext;
  assert.throws(
    () => requireLive2dHardwareWebGlRendererIdentity(softwareGl),
    /live2d\.software_webgl_renderer_rejected/,
  );

  const unidentifiedGl = {
    RENDERER: 7937,
    getExtension: () => null,
    getParameter: () => "WebKit WebGL",
  } as unknown as WebGLRenderingContext;
  assert.throws(
    () => requireLive2dHardwareWebGlRendererIdentity(unidentifiedGl),
    /live2d\.webgl_renderer_identity_unavailable/,
  );
  assert.throws(
    () => requireLive2dHardwareWebGlRendererIdentity(undefined),
    /live2d\.webgl_renderer_identity_unavailable/,
  );
});
