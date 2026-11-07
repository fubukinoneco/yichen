// Input is the shared registered-schema/bridge readiness result, not a local catalog.
export type ComponentToolSupportProjection = Readonly<{
  supportedToolIds: ReadonlyArray<string>;
}>;

export function consumeComponentToolSupport(projection: ComponentToolSupportProjection) {
  const supported = new Set(projection.supportedToolIds);
  return Object.freeze({
    assertSupported(registeredToolId: string): void {
      if (!supported.has(registeredToolId)) throw new Error("component.tool_unsupported");
    },
    supports(registeredToolId: string): boolean {
      return supported.has(registeredToolId);
    },
  });
}
