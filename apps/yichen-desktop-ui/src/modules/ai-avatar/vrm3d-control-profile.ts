export type VerifiedVrm3dControlProfile = Readonly<{
  sessionOwner: string;
  modelId: string;
  fixedMouthExpression: "aa" | "a";
}>;

let verifiedProfile: VerifiedVrm3dControlProfile | null = null;

export function registerVerifiedVrm3dControlProfile(
  profile: VerifiedVrm3dControlProfile,
): void {
  verifiedProfile = Object.freeze({ ...profile });
}

export function clearVerifiedVrm3dControlProfile(sessionOwner?: string): void {
  if (
    sessionOwner === undefined ||
    verifiedProfile?.sessionOwner === sessionOwner
  ) {
    verifiedProfile = null;
  }
}

export function hasVerifiedVrm3dStandardProfile(modelId: string): boolean {
  return (
    verifiedProfile !== null &&
    verifiedProfile.modelId === modelId &&
    (verifiedProfile.fixedMouthExpression === "aa" ||
      verifiedProfile.fixedMouthExpression === "a")
  );
}
