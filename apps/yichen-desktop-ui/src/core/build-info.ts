export type FrontendBuildInfo = Readonly<{
  productName: "易辰";
  uiVersion: string;
  runtimeConnected: false;
}>;

export function createFrontendBuildInfo(uiVersion: string): FrontendBuildInfo {
  const normalizedVersion = uiVersion.trim();
  if (normalizedVersion.length === 0) {
    throw new Error("uiVersion must not be empty");
  }
  return {
    productName: "易辰",
    uiVersion: normalizedVersion,
    runtimeConnected: false,
  };
}
