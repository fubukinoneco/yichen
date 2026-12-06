import type {
  BeichenGovernanceBridgeRequest,
  BeichenGovernanceBridgeResponse,
} from "../../../platform/beichen-governance-runtime.js";

type GovernanceDispatch = (
  request: BeichenGovernanceBridgeRequest,
) => Promise<BeichenGovernanceBridgeResponse>;

export function withPersonaAppearanceRefresh(
  dispatch: GovernanceDispatch,
  refresh: () => Promise<void> | void,
  isCurrent: () => boolean,
): GovernanceDispatch {
  const refreshed = new Set<string>();
  return async (request) => {
    const response = await dispatch(request);
    if (
      !isCurrent() ||
      !response.ok ||
      response.request_id !== request.request_id ||
      (request.action !== "credential_override_adopt" &&
        request.action !== "proposal_get")
    ) {
      return response;
    }
    const result = record(response.result);
    const proposal =
      request.action === "proposal_get" ? record(result?.proposal) : result;
    if (
      proposal?.kind === "persona_update" &&
      proposal.state === "applied" &&
      proposal.proposal_id === request.payload.proposal_id &&
      !refreshed.has(request.payload.proposal_id)
    ) {
      refreshed.add(request.payload.proposal_id);
      // A view refresh must never delay or replace the governance receipt.
      void Promise.resolve()
        .then(() => {
          if (isCurrent()) return refresh();
        })
        .catch(() => undefined);
    }
    return response;
  };
}

function record(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}
