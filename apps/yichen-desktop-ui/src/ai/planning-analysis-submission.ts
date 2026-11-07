export function planningAnalysisCanSend(input: Readonly<{
  personalReady: boolean; sameIdentity: boolean; conversationMode: string;
  submissionInFlight: boolean; activeRequestId: string | null;
  pendingRequestIds: ReadonlyArray<string>; pendingInteraction: unknown | null;
}>): boolean {
  return input.personalReady && input.sameIdentity && input.conversationMode === "normal" &&
    !input.submissionInFlight && input.activeRequestId === null && input.pendingRequestIds.length === 0 && input.pendingInteraction === null;
}
