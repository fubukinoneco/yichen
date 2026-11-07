export type Live2dWebGlRendererIdentityInput = Readonly<{
  unmaskedRenderer: unknown;
  maskedRenderer: unknown;
}>;

export type Live2dWebGlRendererIdentityDecision =
  | Readonly<{
      accepted: true;
      identity: string;
    }>
  | Readonly<{
      accepted: false;
      reason: "identity_unavailable" | "software_renderer";
      identity: string | null;
    }>;

const SOFTWARE_RENDERER_PATTERNS: readonly RegExp[] = [
  /swiftshader/i,
  /\bwarp\b/i,
  /microsoft basic(?: render driver| display adapter)?/i,
  /llvmpipe/i,
  /softpipe/i,
  /lavapipe/i,
  /\bswrast\b/i,
  /software/i,
  /gdi generic/i,
];

const GENERIC_RENDERER_PATTERNS: readonly RegExp[] = [
  /^(?:webkit\s+)?webgl(?:\s+\d+(?:\.\d+)*)?$/i,
  /^angle$/i,
  /^renderer$/i,
  /^graphics$/i,
  /^gpu$/i,
  /^default$/i,
  /^unknown$/i,
  /^(?:not\s+)?available$/i,
  /^unavailable$/i,
];

function rendererCandidate(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const candidate = value.trim().replace(/\s+/g, " ");
  return candidate.length === 0 ? null : candidate;
}

export function classifyLive2dWebGlRendererIdentity(
  input: Live2dWebGlRendererIdentityInput,
): Live2dWebGlRendererIdentityDecision {
  const candidates = [
    rendererCandidate(input.unmaskedRenderer),
    rendererCandidate(input.maskedRenderer),
  ].filter((candidate): candidate is string => candidate !== null);
  const uniqueCandidates = [...new Set(candidates)];

  const softwareIdentity = uniqueCandidates.find((candidate) =>
    SOFTWARE_RENDERER_PATTERNS.some((pattern) => pattern.test(candidate)),
  );
  if (softwareIdentity !== undefined) {
    return {
      accepted: false,
      reason: "software_renderer",
      identity: softwareIdentity,
    };
  }

  const hardwareIdentity = uniqueCandidates.find(
    (candidate) =>
      !GENERIC_RENDERER_PATTERNS.some((pattern) => pattern.test(candidate)),
  );
  if (hardwareIdentity === undefined) {
    return {
      accepted: false,
      reason: "identity_unavailable",
      identity: uniqueCandidates[0] ?? null,
    };
  }

  return { accepted: true, identity: hardwareIdentity };
}

type WebGlDebugRendererInfo = Readonly<{
  UNMASKED_RENDERER_WEBGL: number;
}>;

function readRendererParameter(
  gl: WebGLRenderingContext | WebGL2RenderingContext,
  parameter: number,
): unknown {
  try {
    return gl.getParameter(parameter);
  } catch {
    return null;
  }
}

export function requireLive2dHardwareWebGlRendererIdentity(
  gl: WebGLRenderingContext | WebGL2RenderingContext | null | undefined,
): string {
  if (gl === null || gl === undefined) {
    throw new Error("live2d.webgl_renderer_identity_unavailable");
  }

  let debugInfo: WebGlDebugRendererInfo | null = null;
  try {
    debugInfo = gl.getExtension(
      "WEBGL_debug_renderer_info",
    ) as WebGlDebugRendererInfo | null;
  } catch {
    debugInfo = null;
  }

  const decision = classifyLive2dWebGlRendererIdentity({
    unmaskedRenderer:
      debugInfo === null
        ? null
        : readRendererParameter(gl, debugInfo.UNMASKED_RENDERER_WEBGL),
    maskedRenderer: readRendererParameter(gl, gl.RENDERER),
  });
  if (!decision.accepted) {
    throw new Error(
      decision.reason === "software_renderer"
        ? "live2d.software_webgl_renderer_rejected"
        : "live2d.webgl_renderer_identity_unavailable",
    );
  }
  return decision.identity;
}
